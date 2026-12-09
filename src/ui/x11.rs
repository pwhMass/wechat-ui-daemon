// SPDX-License-Identifier: MIT

use super::{Target, UiConfig};
use crate::{error::ReadError, model::Rect, telemetry};
use nix::{
    errno::Errno,
    poll::{PollFd, PollFlags, poll},
};
use std::{
    fs,
    io::{self, IoSlice},
    os::{fd::AsFd, unix::net::UnixStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use x11rb::{
    connection::Connection,
    protocol::{xproto::*, xtest::ConnectionExt as _},
    rust_connection::{DefaultStream, PollMode, RustConnection, Stream},
    utils::RawFdContainer,
};

mod intro;
pub(super) use intro::close_intro;

type XConnection = RustConnection<DeadlineStream>;

mod clipboard;
pub(super) use clipboard::ClipboardPaste;

#[cfg(test)]
mod watch_tests;

// 截止时间属于整条连接，握手、读写和多轮 poll 共用预算，不能每次等待读写时重置。
struct DeadlineStream {
    inner: DefaultStream,
    deadline: Mutex<Instant>,
}
impl DeadlineStream {
    fn remaining(&self) -> io::Result<Duration> {
        self.deadline
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "X11 operation timed out"))
    }
}
impl Stream for DeadlineStream {
    fn poll(&self, mode: PollMode) -> io::Result<()> {
        let mut flags = PollFlags::empty();
        if mode.readable() {
            flags |= PollFlags::POLLIN;
        }
        if mode.writable() {
            flags |= PollFlags::POLLOUT;
        }
        loop {
            let millis = self.remaining()?.as_millis().clamp(1, 8000) as u16;
            let mut descriptors = [PollFd::new(self.inner.as_fd(), flags)];
            match poll(&mut descriptors, millis) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "X11 operation timed out",
                    ));
                }
                Ok(_) => return Ok(()),
                // 信号打断 poll 后重算剩余预算，而不是从头再等完整的超时时长。
                Err(Errno::EINTR) => continue,
                Err(error) => return Err(io::Error::from_raw_os_error(error as i32)),
            }
        }
    }
    fn read(&self, bytes: &mut [u8], fds: &mut Vec<RawFdContainer>) -> io::Result<usize> {
        self.remaining()?;
        self.inner.read(bytes, fds)
    }
    fn write(&self, bytes: &[u8], fds: &mut Vec<RawFdContainer>) -> io::Result<usize> {
        self.remaining()?;
        self.inner.write(bytes, fds)
    }
    fn write_vectored(
        &self,
        bytes: &[IoSlice<'_>],
        fds: &mut Vec<RawFdContainer>,
    ) -> io::Result<usize> {
        self.remaining()?;
        self.inner.write_vectored(bytes, fds)
    }
}

fn unavailable<T>(_: T) -> ReadError {
    ReadError::X11Unavailable
}
fn changed<T>(_: T) -> ReadError {
    ReadError::WindowChanged
}

fn auth_cookie(bytes: &[u8], display: &str, hostname: &[u8]) -> Option<Vec<u8>> {
    // Xauthority 是二进制记录：大端 family，后接多个“大端 u16 长度 + 字节串”字段。
    fn field<'a>(bytes: &mut &'a [u8]) -> Option<&'a [u8]> {
        let count = u16::from_be_bytes(bytes.get(..2)?.try_into().ok()?) as usize;
        *bytes = bytes.get(2..)?;
        let value = bytes.get(..count)?;
        *bytes = bytes.get(count..)?;
        Some(value)
    }
    let mut remaining = bytes;
    let mut cookie = None;
    while !remaining.is_empty() {
        let family = u16::from_be_bytes(remaining.get(..2)?.try_into().ok()?);
        remaining = remaining.get(2..)?;
        let address = field(&mut remaining)?;
        let number = field(&mut remaining)?;
        let name = field(&mut remaining)?;
        let data = field(&mut remaining)?;
        // 只接受本地主机或通配 family，并匹配当前显示号，避免取到同文件中别的桌面凭据。
        if (family == 65535 || (family == 256 && address == hostname))
            && (number.is_empty() || number == display.as_bytes())
            && name == b"MIT-MAGIC-COOKIE-1"
            && data.len() == 16
        {
            // 多条匹配记录的 cookie 冲突时不任选其一，连接身份不明确就拒绝。
            if cookie.as_deref().is_some_and(|old| old != data) {
                return None;
            }
            cookie = Some(data.to_vec());
        }
    }
    cookie
}

struct Desktop {
    connection: XConnection,
    screen: usize,
    root: Window,
    window: Window,
    physical: Rect,
    top: Window,
}
impl Desktop {
    fn connect(config: &UiConfig, target: &Target) -> Result<Self, ReadError> {
        telemetry::measure_sync("x11_connect_validate", || {
            let pid = config.find_process()?;
            // 使用绑定微信自己的 DISPLAY/XAUTHORITY，而不是 SSH 或 daemon 进程的桌面环境。
            let environment = crate::linux_process::read_environment(pid).map_err(unavailable)?;
            let display = crate::linux_process::env_value(&environment, b"DISPLAY")
                .ok_or(ReadError::X11Unavailable)?;
            let display = std::str::from_utf8(display).map_err(unavailable)?;
            let display = display.strip_prefix(':').ok_or(ReadError::X11Unavailable)?;
            let (number, screen) = display.split_once('.').unwrap_or((display, "0"));
            let number: u16 = number.parse().map_err(unavailable)?;
            let screen: usize = screen.parse().map_err(unavailable)?;
            let authority = crate::linux_process::env_value(&environment, b"XAUTHORITY")
                .ok_or(ReadError::X11Unavailable)?;
            use std::os::unix::ffi::OsStrExt;
            let authority =
                fs::read(std::ffi::OsStr::from_bytes(authority)).map_err(unavailable)?;
            if authority.len() > 65_536 {
                return Err(ReadError::X11Unavailable);
            }
            let hostname = fs::read_to_string("/proc/sys/kernel/hostname").map_err(unavailable)?;
            let cookie = auth_cookie(&authority, &number.to_string(), hostname.trim().as_bytes())
                .ok_or(ReadError::X11Unavailable)?;
            let stream =
                UnixStream::connect(format!("/tmp/.X11-unix/X{number}")).map_err(unavailable)?;
            let (inner, _) = DefaultStream::from_unix_stream(stream).map_err(unavailable)?;
            let stream = DeadlineStream {
                inner,
                deadline: Mutex::new(Instant::now() + Duration::from_secs(8)),
            };
            let connection = RustConnection::connect_to_stream_with_auth_info(
                stream,
                screen,
                b"MIT-MAGIC-COOKIE-1".to_vec(),
                cookie,
            )
            .map_err(unavailable)?;
            let root = connection
                .setup()
                .roots
                .get(screen)
                .ok_or(ReadError::X11Unavailable)?
                .root;
            let mut desktop = Self {
                connection,
                screen,
                root,
                window: 0,
                physical: Rect {
                    x: 0,
                    y: 0,
                    width: 0,
                    height: 0,
                },
                top: 0,
            };
            // AT-SPI frame 和 X11 window 没有直接共享的引用，结合 PID、标题及几何匹配。
            // 仅按标题搜索可能命中另一个微信窗口；匹配结果必须唯一。
            let windows = desktop.property32(root, "_NET_CLIENT_LIST")?;
            let mut matched = Vec::new();
            for window in windows.into_iter().take(128) {
                if desktop.property32(window, "_NET_WM_PID").ok().as_deref() != Some(&[pid]) {
                    continue;
                }
                let name = desktop
                    .property(window, "_NET_WM_NAME")
                    .or_else(|_| desktop.property(window, "WM_NAME"))?;
                if name != target.frame_name.as_bytes() {
                    continue;
                }
                let attributes = desktop
                    .connection
                    .get_window_attributes(window)
                    .map_err(changed)?
                    .reply()
                    .map_err(changed)?;
                if attributes.map_state != MapState::VIEWABLE {
                    continue;
                }
                let geometry = desktop.geometry(window)?;
                if map_bounds(target.frame, target.bounds, geometry).is_err() {
                    continue;
                }
                matched.push((window, geometry));
            }
            let [(window, physical)] = matched.as_slice() else {
                return Err(ReadError::WindowChanged);
            };
            desktop.window = *window;
            desktop.physical = *physical;
            // Openbox 会在客户端窗口外再包一层装饰窗口；根窗口的堆叠顺序使用这层祖先，
            // 但截图、几何和 PID 核对仍使用真正的客户端窗口。
            desktop.top = desktop.root_child(desktop.window)?;
            Ok(desktop)
        })
    }
    fn atom(&self, name: &str) -> Result<Atom, ReadError> {
        Ok(self
            .connection
            .intern_atom(false, name.as_bytes())
            .map_err(unavailable)?
            .reply()
            .map_err(unavailable)?
            .atom)
    }
    fn property(&self, window: Window, name: &str) -> Result<Vec<u8>, ReadError> {
        Ok(self
            .connection
            .get_property(false, window, self.atom(name)?, AtomEnum::ANY, 0, 4096)
            .map_err(changed)?
            .reply()
            .map_err(changed)?
            .value)
    }
    fn property32(&self, window: Window, name: &str) -> Result<Vec<u32>, ReadError> {
        let reply = self
            .connection
            .get_property(false, window, self.atom(name)?, AtomEnum::ANY, 0, 4096)
            .map_err(changed)?
            .reply()
            .map_err(changed)?;
        Ok(reply.value32().ok_or(ReadError::WindowChanged)?.collect())
    }
    fn geometry(&self, window: Window) -> Result<Rect, ReadError> {
        let size = self
            .connection
            .get_geometry(window)
            .map_err(changed)?
            .reply()
            .map_err(changed)?;
        let origin = self
            .connection
            .translate_coordinates(window, self.root, 0, 0)
            .map_err(changed)?
            .reply()
            .map_err(changed)?;
        Ok(Rect {
            x: origin.dst_x.into(),
            y: origin.dst_y.into(),
            width: size.width.into(),
            height: size.height.into(),
        })
    }
    fn root_child(&self, mut window: Window) -> Result<Window, ReadError> {
        for _ in 0..16 {
            let tree = self
                .connection
                .query_tree(window)
                .map_err(changed)?
                .reply()
                .map_err(changed)?;
            if tree.parent == self.root {
                return Ok(window);
            }
            if tree.parent == 0 {
                break;
            }
            window = tree.parent;
        }
        Err(ReadError::WindowChanged)
    }

    /// Locate one same-process Qt transient belonging to the verified anchor.
    /// Callers must separately recognize its UI content; sends never use this.
    fn transient_popup(&self, pid: u32, expected: Rect) -> Result<Window, ReadError> {
        let mut matches = Vec::new();
        for window in self
            .property32(self.root, "_NET_CLIENT_LIST")?
            .into_iter()
            .take(128)
        {
            if window == self.window
                || self.property32(window, "_NET_WM_PID").ok().as_deref() != Some(&[pid])
                || self.property32(window, "WM_TRANSIENT_FOR").ok().as_deref()
                    != Some(&[self.window])
            {
                continue;
            }
            let attributes = self
                .connection
                .get_window_attributes(window)
                .map_err(changed)?
                .reply()
                .map_err(changed)?;
            if attributes.map_state != MapState::VIEWABLE {
                continue;
            }
            let actual = self.geometry(window)?;
            // Qt and the WM round scaled rectangle edges independently.
            if !same_popup_geometry(expected, actual) {
                continue;
            }
            matches.push(window);
        }
        match matches.as_slice() {
            [window] => Ok(*window),
            _ => Err(ReadError::WindowChanged),
        }
    }

    fn unobscured(&self, area: Rect, allowed_popup: Option<Window>) -> Result<(), ReadError> {
        let screen = &self.connection.setup().roots[self.screen];
        let screen_bounds = Rect {
            x: 0,
            y: 0,
            width: screen.width_in_pixels.into(),
            height: screen.height_in_pixels.into(),
        };
        if !screen_bounds.contains(area) {
            return Err(ReadError::WindowChanged);
        }
        let tree = self
            .connection
            .query_tree(self.root)
            .map_err(changed)?
            .reply()
            .map_err(changed)?;
        let index = tree
            .children
            .iter()
            .position(|w| *w == self.top)
            .ok_or(ReadError::WindowChanged)?;
        if allowed_popup.is_some_and(|popup| !tree.children[index + 1..].contains(&popup)) {
            return Err(ReadError::WindowChanged);
        }
        // QueryTree 的子窗口从底到顶排列，只检查位于目标上方且可见的 InputOutput 窗口。
        // 这是保守的矩形遮挡检查，不尝试推断透明区域或复杂窗口形状。
        for window in &tree.children[index + 1..] {
            if Some(*window) == allowed_popup {
                continue;
            }
            let attributes = self
                .connection
                .get_window_attributes(*window)
                .map_err(changed)?
                .reply()
                .map_err(changed)?;
            if attributes.map_state == MapState::VIEWABLE
                && attributes.class == WindowClass::INPUT_OUTPUT
                && self.geometry(*window)?.intersects(area)
            {
                return Err(ReadError::WindowChanged);
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct FocusedWindow {
    id: Window,
    geometry: Rect,
}

pub(super) fn focus(config: &UiConfig, target: &Target) -> Result<FocusedWindow, ReadError> {
    let desktop = Desktop::connect(config, target)?;
    focus_desktop(&desktop)
}

fn focus_desktop(desktop: &Desktop) -> Result<FocusedWindow, ReadError> {
    // 通过窗口管理器请求激活，随后观察活动窗口属性；请求成功不等于焦点已切换完成。
    let event = ClientMessageEvent::new(
        32,
        desktop.window,
        desktop.atom("_NET_ACTIVE_WINDOW")?,
        [2, 0, 0, 0, 0],
    );
    desktop
        .connection
        .send_event(
            false,
            desktop.root,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            event,
        )
        .map_err(changed)?
        .check()
        .map_err(changed)?;
    desktop.connection.flush().map_err(changed)?;
    for _ in 0..20 {
        if desktop
            .property32(desktop.root, "_NET_ACTIVE_WINDOW")?
            .first()
            == Some(&desktop.window)
        {
            return Ok(FocusedWindow {
                id: desktop.window,
                geometry: desktop.physical,
            });
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Err(ReadError::WindowChanged)
}

pub(super) fn click(
    config: &UiConfig,
    target: &Target,
    release_delay_ms: u32,
    focused: Option<FocusedWindow>,
    before_press: impl FnOnce() -> Result<(), ReadError>,
) -> Result<(), ReadError> {
    click_with_popup(
        config,
        target,
        release_delay_ms,
        focused,
        None,
        before_press,
    )
}

pub(super) fn click_search(
    config: &UiConfig,
    target: &Target,
    popup: Rect,
) -> Result<(), ReadError> {
    click_with_popup(config, target, 20, None, Some(popup), || Ok(()))
}

fn click_with_popup(
    config: &UiConfig,
    target: &Target,
    release_delay_ms: u32,
    focused: Option<FocusedWindow>,
    popup: Option<Rect>,
    before_press: impl FnOnce() -> Result<(), ReadError>,
) -> Result<(), ReadError> {
    let desktop = Desktop::connect(config, target)?;
    let popup = popup
        .map(|popup| {
            let expected = map_bounds(target.frame, popup, desktop.physical)?;
            desktop.root_child(desktop.transient_popup(config.find_process()?, expected)?)
        })
        .transpose()?;
    click_desktop(
        &desktop,
        target,
        release_delay_ms,
        focused,
        popup,
        before_press,
    )
}

fn click_desktop(
    desktop: &Desktop,
    target: &Target,
    release_delay_ms: u32,
    focused: Option<FocusedWindow>,
    popup: Option<Window>,
    before_press: impl FnOnce() -> Result<(), ReadError>,
) -> Result<(), ReadError> {
    if focused
        .is_some_and(|window| window.id != desktop.window || window.geometry != desktop.physical)
    {
        return Err(ReadError::WindowChanged);
    }
    let area = map_bounds(target.frame, target.bounds, desktop.physical)?;
    desktop.unobscured(area, popup)?;
    if desktop
        .property32(desktop.root, "_NET_ACTIVE_WINDOW")?
        .first()
        != Some(&desktop.window)
    {
        return Err(ReadError::WindowChanged);
    }
    let pointer = desktop
        .connection
        .query_pointer(desktop.root)
        .map_err(changed)?
        .reply()
        .map_err(changed)?;
    // 不在已有按键/鼠标修饰状态下注入点击，避免意外变成组合键点击或拖动。
    if u16::from(pointer.mask) != 0 {
        return Err(ReadError::WindowChanged);
    }
    let x = i16::try_from(area.x + area.width / 2).map_err(changed)?;
    let y = i16::try_from(area.y + area.height / 2).map_err(changed)?;
    desktop
        .connection
        .xtest_get_version(2, 2)
        .map_err(unavailable)?
        .reply()
        .map_err(unavailable)?;
    desktop
        .connection
        .xtest_fake_input(MOTION_NOTIFY_EVENT, 0, 0, desktop.root, x, y, 0)
        .map_err(changed)?
        .check()
        .map_err(changed)?;
    // 成对提交按下和释放，由 XTEST 在服务器安排释放时机，再等待两条请求的确认。
    before_press()?;
    let press =
        desktop
            .connection
            .xtest_fake_input(BUTTON_PRESS_EVENT, 1, 0, desktop.root, 0, 0, 0);
    let release = desktop.connection.xtest_fake_input(
        BUTTON_RELEASE_EVENT,
        1,
        release_delay_ms,
        desktop.root,
        0,
        0,
        0,
    );
    let flushed = desktop.connection.flush();
    let outcome = press
        .map_err(|_| ReadError::ActionOutcomeUnknown)
        .and_then(|cookie| cookie.check().map_err(|_| ReadError::ActionOutcomeUnknown));
    let release = release
        .map_err(|_| ReadError::ActionOutcomeUnknown)
        .and_then(|cookie| cookie.check().map_err(|_| ReadError::ActionOutcomeUnknown));
    // 点击后留在目标位置，不立即回移鼠标。旧的“零延迟释放 + 回移”组合在实测中
    // 曾弹出独立聊天窗口；不能据此断定微信内部究竟识别成双击还是拖动。
    if flushed.is_err() || outcome.is_err() || release.is_err() {
        return Err(ReadError::ActionOutcomeUnknown);
    }
    Ok(())
}

/// Only login::notice's exact modal matcher supplies this path. The modal may
/// extend beyond the login frame; PID, transient owner and geometry must all
/// identify one visible X11 window before it receives focus or a click.
pub(super) fn login_notice(
    config: &UiConfig,
    target: &Target,
    anchor: &Target,
    focus: bool,
) -> Result<(), ReadError> {
    let mut desktop = Desktop::connect(config, anchor)?;
    let expected = map_coordinates(anchor.frame, target.frame, desktop.physical)?;
    let window = desktop.transient_popup(config.find_process()?, expected)?;
    desktop.physical = desktop.geometry(window)?;
    desktop.window = window;
    desktop.top = desktop.root_child(window)?;
    if focus {
        focus_desktop(&desktop).map(|_| ())
    } else {
        click_desktop(&desktop, target, 20, None, None, || Ok(()))
    }
}

pub(super) fn qr_png(config: &UiConfig, target: &Target) -> Result<Vec<u8>, ReadError> {
    let pixels = capture_pixels(config, target, 64, ReadError::QrUnavailable)?;
    let mut png = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png, pixels.width as u32, pixels.height as u32);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().map_err(unavailable)?;
        writer.write_image_data(&pixels.rgb).map_err(unavailable)?;
    }
    Ok(png)
}

struct Pixels {
    rgb: Vec<u8>,
    width: usize,
    height: usize,
}

fn capture_pixels(
    config: &UiConfig,
    target: &Target,
    minimum: i32,
    invalid: ReadError,
) -> Result<Pixels, ReadError> {
    let desktop = Desktop::connect(config, target)?;
    let area = map_bounds(target.frame, target.bounds, desktop.physical)?;
    if !(minimum..=1024).contains(&area.width) || !(minimum..=1024).contains(&area.height) {
        return Err(invalid);
    }
    desktop.unobscured(area, None)?;
    // GetImage 的位置是客户端窗口内坐标；area 则是根窗口上的像素坐标，需先减去原点。
    let mut image_stage = telemetry::Stage::new("x11_get_image");
    let reply = desktop
        .connection
        .get_image(
            ImageFormat::Z_PIXMAP,
            desktop.window,
            (area.x - desktop.physical.x).try_into().map_err(changed)?,
            (area.y - desktop.physical.y).try_into().map_err(changed)?,
            area.width.try_into().map_err(changed)?,
            area.height.try_into().map_err(changed)?,
            u32::MAX,
        )
        .map_err(changed)?
        .reply()
        .map_err(changed)?;
    image_stage.ok();
    drop(image_stage);
    let setup = desktop.connection.setup();
    let format = setup
        .pixmap_formats
        .iter()
        .find(|f| f.depth == reply.depth)
        .ok_or(ReadError::X11Unavailable)?;
    let visual = setup.roots[desktop.screen]
        .allowed_depths
        .iter()
        .flat_map(|depth| &depth.visuals)
        .find(|v| v.visual_id == reply.visual && v.class == VisualClass::TRUE_COLOR)
        .ok_or(ReadError::X11Unavailable)?;
    let rgb = telemetry::measure_sync("pixel_decode", || {
        rgb_pixels(
            &reply.data,
            area.width as usize,
            area.height as usize,
            format.bits_per_pixel,
            format.scanline_pad,
            setup.image_byte_order == ImageOrder::LSB_FIRST,
            [visual.red_mask, visual.green_mask, visual.blue_mask],
        )
    })?;
    Ok(Pixels {
        rgb,
        width: area.width as usize,
        height: area.height as usize,
    })
}

fn same_popup_geometry(expected: Rect, actual: Rect) -> bool {
    actual.has_area()
        && [
            (expected.x, actual.x),
            (expected.y, actual.y),
            (expected.width, actual.width),
            (expected.height, actual.height),
        ]
        .into_iter()
        .all(|(a, b)| (i64::from(a) - i64::from(b)).abs() <= 2)
}

fn map_bounds(frame: Rect, inner: Rect, physical: Rect) -> Result<Rect, ReadError> {
    if !frame.contains(inner) {
        return Err(ReadError::WindowChanged);
    }
    let area = map_coordinates(frame, inner, physical)?;
    if !physical.contains(area) {
        return Err(ReadError::WindowChanged);
    }
    Ok(area)
}

fn map_coordinates(frame: Rect, inner: Rect, physical: Rect) -> Result<Rect, ReadError> {
    if !frame.has_area() || !inner.has_area() || !physical.has_area() {
        return Err(ReadError::WindowChanged);
    }
    // AT-SPI 给出的坐标可能经过 DPI 缩放，不能直接当作 X11 像素点击。
    // 以当前客户端矩形反推缩放；异常比例或横纵比例明显不一致时拒绝换算。
    let sx = f64::from(physical.width) / f64::from(frame.width);
    let sy = f64::from(physical.height) / f64::from(frame.height);
    if !(0.5..=4.0).contains(&sx) || !(0.5..=4.0).contains(&sy) || (sx / sy - 1.0).abs() > 0.03 {
        return Err(ReadError::WindowChanged);
    }
    let edge = |origin: i32, offset: i64, scale: f64| {
        let value = f64::from(origin) + (offset as f64 * scale).round();
        if value < f64::from(i32::MIN) || value > f64::from(i32::MAX) {
            return Err(ReadError::WindowChanged);
        }
        Ok(value as i32)
    };
    let x = edge(physical.x, i64::from(inner.x) - i64::from(frame.x), sx)?;
    let y = edge(physical.y, i64::from(inner.y) - i64::from(frame.y), sy)?;
    // 分别换算左右、上下边界，再求宽高，避免位置与尺寸独立取整时越过窗口边缘。
    let right = edge(
        physical.x,
        i64::from(inner.x) + i64::from(inner.width) - i64::from(frame.x),
        sx,
    )?;
    let bottom = edge(
        physical.y,
        i64::from(inner.y) + i64::from(inner.height) - i64::from(frame.y),
        sy,
    )?;
    let area = Rect {
        x,
        y,
        width: right.checked_sub(x).ok_or(ReadError::WindowChanged)?,
        height: bottom.checked_sub(y).ok_or(ReadError::WindowChanged)?,
    };
    if !area.has_area() {
        return Err(ReadError::WindowChanged);
    }
    Ok(area)
}

fn rgb_pixels(
    data: &[u8],
    width: usize,
    height: usize,
    bpp: u8,
    pad: u8,
    little: bool,
    masks: [u32; 3],
) -> Result<Vec<u8>, ReadError> {
    if ![24, 32].contains(&bpp)
        || ![8, 16, 32].contains(&pad)
        || width > 1024
        || height > 1024
        || width == 0
        || height == 0
        || masks.contains(&0)
    {
        return Err(ReadError::X11Unavailable);
    }
    // X11 图像每行按 scanline_pad 位对齐；行尾填充不是像素，不能编码进 PNG。
    let stride = (width * usize::from(bpp)).div_ceil(usize::from(pad)) * usize::from(pad) / 8;
    if data.len() < stride * height {
        return Err(ReadError::X11Unavailable);
    }
    let bytes = usize::from(bpp) / 8;
    let mut rgb = Vec::with_capacity(width * height * 3);
    for row in data.chunks(stride).take(height) {
        for pixel in row[..width * bytes].chunks(bytes) {
            let value = if little {
                pixel
                    .iter()
                    .enumerate()
                    .fold(0u32, |v, (i, b)| v | (u32::from(*b) << (i * 8)))
            } else {
                pixel.iter().fold(0u32, |v, b| (v << 8) | u32::from(*b))
            };
            // TrueColor 不保证字节顺序就是 RGB，也不保证每通道正好 8 位；
            // 先按服务器字节序还原像素值，再用 visual 的掩码提取并缩放各通道。
            for mask in masks {
                let shift = mask.trailing_zeros();
                let maximum = mask >> shift;
                let channel = (value & mask) >> shift;
                rgb.push(
                    ((u64::from(channel) * 255 + u64::from(maximum) / 2) / u64::from(maximum))
                        as u8,
                );
            }
        }
    }
    Ok(rgb)
}

// 事件连接与执行连接分开。只有接收线程会重置自己的 I/O 截止时间；点击连接仍共用
// 从建立起算的 8 秒截止时间，不能因后台监听而取消执行操作的时间限制。
pub(super) struct GeometryWatch {
    stop: Arc<AtomicBool>,
    last_window: Arc<Mutex<FocusedWindow>>,
}
impl GeometryWatch {
    pub(super) async fn start(
        config: UiConfig,
        target: Target,
        state: Arc<super::invalidation::Invalidation>,
    ) -> Result<Self, ReadError> {
        let context = crate::telemetry::Context::current();
        let desktop = tokio::task::spawn_blocking(move || {
            context.sync_scope(|| {
                let mut desktop = Desktop::connect(&config, &target)?;
                desktop
                    .connection
                    .change_window_attributes(
                        desktop.window,
                        &ChangeWindowAttributesAux::new()
                            .event_mask(EventMask::STRUCTURE_NOTIFY | EventMask::PROPERTY_CHANGE),
                    )
                    .map_err(unavailable)?
                    .check()
                    .map_err(unavailable)?;
                desktop
                    .connection
                    .change_window_attributes(
                        desktop.root,
                        &ChangeWindowAttributesAux::new().event_mask(
                            EventMask::SUBSTRUCTURE_NOTIFY | EventMask::PROPERTY_CHANGE,
                        ),
                    )
                    .map_err(unavailable)?
                    .check()
                    .map_err(unavailable)?;
                desktop.connection.flush().map_err(unavailable)?;
                // 订阅建立后才记录供发送复用的矩形，期间的后续移动也会进入事件队列。
                desktop.physical = desktop.geometry(desktop.window)?;
                Ok::<_, ReadError>(desktop)
            })
        })
        .await
        .map_err(|_| ReadError::X11Unavailable)??;
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let last_window = Arc::new(Mutex::new(FocusedWindow {
            id: desktop.window,
            geometry: desktop.physical,
        }));
        let observed_window = last_window.clone();
        state.window_watch_started(desktop.window, desktop.top);
        state.geometry_healthy.store(true, Ordering::Release);
        std::thread::spawn(move || {
            while !stopping.load(Ordering::Acquire) {
                *desktop
                    .connection
                    .stream()
                    .deadline
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Instant::now() + Duration::from_secs(8);
                match desktop.connection.poll_for_event() {
                    Ok(Some(event)) => {
                        use x11rb::protocol::Event;
                        if matches!(&event,Event::DestroyNotify(e) if e.window==desktop.window) {
                            state.login_hint();
                            break;
                        }
                        if matches!(&event, Event::UnmapNotify(e) if e.window == desktop.window) {
                            state.login_hint();
                        }
                        let change = match &event {
                            Event::ConfigureNotify(e) => Some(("x11.configure", e.window)),
                            // X11 新窗口初始均未映射。Qt 首次粘贴会创建一个隐藏的辅助
                            // 窗口；创建本身不会改变布局或遮挡点击。真正显示时还会收到
                            // MapNotify，届时再使发送校验失效。
                            Event::MapNotify(e) => Some(("x11.map", e.window)),
                            Event::UnmapNotify(e) => Some(("x11.unmap", e.window)),
                            Event::DestroyNotify(e) => Some(("x11.destroy", e.window)),
                            Event::ReparentNotify(e) => Some(("x11.reparent", e.window)),
                            _ => None,
                        };
                        if let Some((cause, window)) = change {
                            tracing::debug!(?event, "X11 window structure changed");
                            state.window_changed_because(cause, Some(window));
                            if matches!(&event,
                                Event::ConfigureNotify(e)
                                    if e.window == desktop.window || e.window == desktop.top
                            ) {
                                let Ok(geometry) = desktop.geometry(desktop.window) else {
                                    break;
                                };
                                let mut previous =
                                    observed_window.lock().unwrap_or_else(|e| e.into_inner());
                                if previous.geometry != geometry {
                                    state.login_hint();
                                }
                                previous.geometry = geometry;
                            }
                        } else if let Event::PropertyNotify(e) = event {
                            state.changed_by(super::invalidation::Change {
                                source: "x11",
                                signal: "PropertyNotify",
                                detail: if e.state == Property::NEW_VALUE {
                                    "new_value"
                                } else {
                                    "deleted"
                                },
                                region: if e.window == desktop.root {
                                    "root_window"
                                } else if e.window == desktop.window {
                                    "client_window"
                                } else {
                                    "other_window"
                                },
                                window: Some(e.window),
                                atom: Some(e.atom),
                                ..Default::default()
                            });
                        }
                    }
                    Ok(None) => std::thread::sleep(Duration::from_millis(10)),
                    Err(_) => break,
                }
            }
            state.geometry_lost();
        });
        Ok(Self { stop, last_window })
    }

    pub(super) fn last_window(&self) -> FocusedWindow {
        *self.last_window.lock().unwrap_or_else(|e| e.into_inner())
    }
}
impl Drop for GeometryWatch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn maps_detached_notice_edges_without_relaxing_regular_click_bounds() {
        let frame = Rect {
            x: 473,
            y: 193,
            width: 280,
            height: 380,
        };
        let popup = Rect {
            x: 472,
            y: 296,
            width: 282,
            height: 174,
        };
        let physical = Rect {
            x: 100,
            y: 100,
            width: 560,
            height: 760,
        };
        assert_eq!(
            map_coordinates(frame, popup, physical).unwrap(),
            Rect {
                x: 98,
                y: 306,
                width: 564,
                height: 348
            }
        );
        assert_eq!(
            map_bounds(frame, popup, physical),
            Err(ReadError::WindowChanged)
        );
        assert!(
            map_coordinates(
                frame,
                popup,
                Rect {
                    width: 1000,
                    ..physical
                }
            )
            .is_err()
        );
        assert!(
            map_coordinates(
                frame,
                Rect {
                    x: i32::MAX,
                    ..popup
                },
                physical
            )
            .is_err()
        );
        assert!(
            map_coordinates(
                frame,
                popup,
                Rect {
                    x: i32::MIN,
                    ..physical
                }
            )
            .is_err()
        );
    }
    #[test]
    fn popup_geometry_allows_dpi_rounding_but_rejects_a_different_surface() {
        let expected = Rect {
            x: 257,
            y: 142,
            width: 334,
            height: 369,
        };
        assert!(same_popup_geometry(
            expected,
            Rect {
                width: 333,
                ..expected
            }
        ));
        assert!(!same_popup_geometry(expected, Rect { x: 270, ..expected }));
        assert!(!same_popup_geometry(
            expected,
            Rect {
                height: 600,
                ..expected
            }
        ));
        assert!(!same_popup_geometry(
            expected,
            Rect {
                width: 0,
                ..expected
            }
        ));
    }
    #[test]
    fn maps_widget_relative_to_actual_client_geometry_at_different_dpi() {
        let frame = Rect {
            x: 474,
            y: 194,
            width: 280,
            height: 380,
        };
        let button = Rect {
            x: 530,
            y: 471,
            width: 168,
            height: 36,
        };
        let actual = Rect {
            x: 494,
            y: 202,
            width: 292,
            height: 396,
        };
        let area = map_bounds(frame, button, actual).unwrap();
        assert_eq!(
            area,
            Rect {
                x: 552,
                y: 491,
                width: 176,
                height: 37
            }
        );
        assert!(
            map_bounds(
                frame,
                Rect {
                    x: 0,
                    y: 0,
                    width: 100,
                    height: 100
                },
                actual
            )
            .is_err()
        );
        assert!(
            map_bounds(
                frame,
                button,
                Rect {
                    x: 0,
                    y: 0,
                    width: 880,
                    height: 380
                }
            )
            .is_err()
        );
    }
    #[test]
    fn converts_endianness_and_scanline_padding_without_returning_padding_pixels() {
        let masks = [0xff0000, 0xff00, 0xff];
        let little = rgb_pixels(&[3, 2, 1, 0, 6, 5, 4, 0], 1, 2, 32, 32, true, masks).unwrap();
        assert_eq!(little, vec![1, 2, 3, 4, 5, 6]);
        let big = rgb_pixels(&[1, 2, 3, 99, 4, 5, 6, 88], 1, 2, 24, 32, false, masks).unwrap();
        assert_eq!(big, vec![1, 2, 3, 4, 5, 6]);
        assert!(rgb_pixels(&[0], 1, 1, 32, 32, true, masks).is_err());
        assert!(rgb_pixels(&[0; 4], 1, 1, 8, 8, true, masks).is_err());
    }
    #[test]
    fn auth_selects_exact_display_and_refuses_conflicting_or_malformed_entries() {
        fn entry(display: &[u8], cookie: u8) -> Vec<u8> {
            let mut data = 256u16.to_be_bytes().to_vec();
            for item in [
                b"host".as_slice(),
                display,
                b"MIT-MAGIC-COOKIE-1",
                &[cookie; 16],
            ] {
                data.extend_from_slice(&(item.len() as u16).to_be_bytes());
                data.extend_from_slice(item);
            }
            data
        }
        let mut data = entry(b"0", 1);
        data.extend(entry(b"99", 2));
        assert_eq!(auth_cookie(&data, "99", b"host"), Some(vec![2; 16]));
        assert!(auth_cookie(&data, "99", b"other").is_none());
        data.extend(entry(b"99", 3));
        assert!(auth_cookie(&data, "99", b"host").is_none());
        assert!(auth_cookie(&[0], "0", b"host").is_none());
    }
    #[test]
    fn silent_x_server_poll_is_bounded_by_connection_deadline() {
        let (stream, _peer) = UnixStream::pair().unwrap();
        let (inner, _) = DefaultStream::from_unix_stream(stream).unwrap();
        let stream = DeadlineStream {
            inner,
            deadline: Mutex::new(Instant::now() + Duration::from_millis(30)),
        };
        assert_eq!(
            stream.poll(PollMode::Readable).unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
    }
}

// SPDX-License-Identifier: MIT

use super::*;
use axum::body::Bytes;
use std::{sync::atomic::AtomicBool, thread::JoinHandle};
use tokio::sync::oneshot;
use x11rb::{
    COPY_DEPTH_FROM_PARENT, COPY_FROM_PARENT, CURRENT_TIME, NONE, wrapper::ConnectionExt as _,
};

const CHUNK_BYTES: usize = 64 * 1024;
const PASTE_TIMEOUT: Duration = Duration::from_secs(35);

/// 持有剪贴板直到本次附件被消费。退出时等待线程结束，避免下一条队列命令与旧线程交错。
pub(in crate::ui) struct ClipboardPaste {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    transfer: oneshot::Receiver<Result<(), ReadError>>,
    pub(in crate::ui) pasted_at: Instant,
}

impl ClipboardPaste {
    pub(in crate::ui) async fn paste(
        config: UiConfig,
        target: Target,
        mime: &'static str,
        bytes: Bytes,
    ) -> Result<Self, ReadError> {
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let (ready_tx, ready) = oneshot::channel();
        let (done_tx, transfer) = oneshot::channel();
        let context = telemetry::Context::current();
        let operation = super::super::auth::Operation::current();
        let thread = std::thread::Builder::new()
            .name("wechat-media-clipboard".into())
            .spawn(move || {
                context.sync_scope(|| {
                    let mut done = Some(done_tx);
                    let result = serve(
                        config,
                        target,
                        (mime, bytes),
                        &stopping,
                        ready_tx,
                        &mut done,
                        operation,
                    );
                    if let Some(done) = done {
                        let _ = done.send(result);
                    }
                })
            })
            .map_err(|_| ReadError::X11Unavailable)?;
        let mut lease = Self {
            stop,
            thread: Some(thread),
            transfer,
            pasted_at: Instant::now(),
        };
        lease.pasted_at = ready
            .await
            .map_err(|_| ReadError::AttachmentPrepareUnknown)??;
        Ok(lease)
    }

    pub(in crate::ui) async fn consumed(&mut self) -> Result<(), ReadError> {
        tokio::time::timeout(PASTE_TIMEOUT, &mut self.transfer)
            .await
            .map_err(|_| ReadError::AttachmentPrepareUnknown)?
            .map_err(|_| ReadError::AttachmentPrepareUnknown)?
    }
}

impl Drop for ClipboardPaste {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Transfer {
    window: Window,
    property: Atom,
    offset: usize,
    terminal: bool,
}

fn serve(
    config: UiConfig,
    target: Target,
    payload: (&'static str, Bytes),
    stop: &AtomicBool,
    ready: oneshot::Sender<Result<Instant, ReadError>>,
    done: &mut Option<oneshot::Sender<Result<(), ReadError>>>,
    operation: Option<super::super::auth::Operation>,
) -> Result<(), ReadError> {
    let (mime, bytes) = payload;
    let desktop = match Desktop::connect(&config, &target) {
        Ok(desktop) => desktop,
        Err(error) => {
            let _ = ready.send(Err(error));
            return Err(error);
        }
    };
    let connection = &desktop.connection;
    *connection
        .stream()
        .deadline
        .lock()
        .unwrap_or_else(|e| e.into_inner()) =
        Instant::now() + PASTE_TIMEOUT + Duration::from_secs(5);
    let owner = connection.generate_id().map_err(unavailable)?;
    // 作为微信窗口的未映射子窗口持有 selection。若直接挂在 root 下，创建和销毁
    // 都会触发 root 的 SUBSTRUCTURE_NOTIFY，使本次发送自己的窗口版本失效。
    connection
        .create_window(
            COPY_DEPTH_FROM_PARENT,
            owner,
            desktop.window,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            COPY_FROM_PARENT,
            &CreateWindowAux::new(),
        )
        .map_err(unavailable)?
        .check()
        .map_err(unavailable)?;
    // 无论所有权是否已被其他程序取得，销毁自己的隐藏窗口均不会清空其他程序的剪贴板。
    let result = own_and_paste(
        &desktop,
        owner,
        (mime, &bytes),
        stop,
        ready,
        done,
        operation,
    );
    let _ = connection.destroy_window(owner);
    let _ = connection.flush();
    result
}

fn own_and_paste(
    desktop: &Desktop,
    owner: Window,
    payload: (&str, &[u8]),
    stop: &AtomicBool,
    ready: oneshot::Sender<Result<Instant, ReadError>>,
    done: &mut Option<oneshot::Sender<Result<(), ReadError>>>,
    operation: Option<super::super::auth::Operation>,
) -> Result<(), ReadError> {
    let (mime, bytes) = payload;
    let connection = &desktop.connection;
    let clipboard = desktop.atom("CLIPBOARD")?;
    let targets = desktop.atom("TARGETS")?;
    let format = desktop.atom(mime)?;
    let incr = desktop.atom("INCR")?;
    connection
        .set_selection_owner(owner, clipboard, CURRENT_TIME)
        .map_err(unavailable)?
        .check()
        .map_err(unavailable)?;
    if connection
        .get_selection_owner(clipboard)
        .map_err(unavailable)?
        .reply()
        .map_err(unavailable)?
        .owner
        != owner
    {
        return Err(ReadError::X11Unavailable);
    }
    let pasted = paste_shortcut(desktop, stop, operation.as_ref());
    let _ = ready.send(pasted);
    pasted?;
    let started = Instant::now();
    let mut transfers = Vec::<Transfer>::new();
    while !stop.load(Ordering::Acquire) && started.elapsed() < PASTE_TIMEOUT {
        let Some(event) = connection
            .poll_for_event()
            .map_err(|_| ReadError::AttachmentPrepareUnknown)?
        else {
            std::thread::sleep(Duration::from_millis(2));
            continue;
        };
        match event {
            x11rb::protocol::Event::SelectionRequest(request) if request.selection == clipboard => {
                let mut property = if request.property == NONE {
                    request.target
                } else {
                    request.property
                };
                if request.target == targets {
                    connection
                        .change_property32(
                            PropMode::REPLACE,
                            request.requestor,
                            property,
                            AtomEnum::ATOM,
                            &[targets, format],
                        )
                        .map_err(unavailable)?
                        .check()
                        .map_err(unavailable)?;
                } else if request.target == format && transfers.len() < 8 {
                    connection
                        .change_window_attributes(
                            request.requestor,
                            &ChangeWindowAttributesAux::new()
                                .event_mask(EventMask::PROPERTY_CHANGE),
                        )
                        .map_err(unavailable)?
                        .check()
                        .map_err(unavailable)?;
                    let incremental = bytes.len() > CHUNK_BYTES;
                    if incremental {
                        connection
                            .change_property32(
                                PropMode::REPLACE,
                                request.requestor,
                                property,
                                incr,
                                &[bytes.len() as u32],
                            )
                            .map_err(unavailable)?
                            .check()
                            .map_err(unavailable)?;
                    } else {
                        connection
                            .change_property8(
                                PropMode::REPLACE,
                                request.requestor,
                                property,
                                format,
                                bytes,
                            )
                            .map_err(unavailable)?
                            .check()
                            .map_err(unavailable)?;
                    }
                    transfers.push(Transfer {
                        window: request.requestor,
                        property,
                        offset: if incremental { 0 } else { bytes.len() },
                        terminal: !incremental,
                    });
                } else {
                    property = NONE;
                }
                let event = SelectionNotifyEvent {
                    response_type: SELECTION_NOTIFY_EVENT,
                    sequence: 0,
                    time: request.time,
                    requestor: request.requestor,
                    selection: request.selection,
                    target: request.target,
                    property,
                };
                connection
                    .send_event(false, request.requestor, EventMask::NO_EVENT, event)
                    .map_err(unavailable)?
                    .check()
                    .map_err(unavailable)?;
            }
            x11rb::protocol::Event::PropertyNotify(event) if event.state == Property::DELETE => {
                if let Some(index) = transfers
                    .iter()
                    .position(|t| t.window == event.window && t.property == event.atom)
                {
                    let transfer = &mut transfers[index];
                    if transfer.terminal {
                        transfers.swap_remove(index);
                        if let Some(done) = done.take() {
                            let _ = done.send(Ok(()));
                        }
                    } else {
                        let end = (transfer.offset + CHUNK_BYTES).min(bytes.len());
                        connection
                            .change_property8(
                                PropMode::REPLACE,
                                transfer.window,
                                transfer.property,
                                format,
                                &bytes[transfer.offset..end],
                            )
                            .map_err(unavailable)?
                            .check()
                            .map_err(unavailable)?;
                        transfer.terminal = transfer.offset == end;
                        transfer.offset = end;
                    }
                }
            }
            x11rb::protocol::Event::SelectionClear(_) => {
                return Err(ReadError::AttachmentPrepareUnknown);
            }
            _ => {}
        }
        connection.flush().map_err(unavailable)?;
    }
    Err(ReadError::AttachmentPrepareUnknown)
}

fn paste_shortcut(
    desktop: &Desktop,
    stop: &AtomicBool,
    operation: Option<&super::super::auth::Operation>,
) -> Result<Instant, ReadError> {
    let connection = &desktop.connection;
    let active = desktop.property32(desktop.root, "_NET_ACTIVE_WINDOW")?;
    let mask = u16::from(
        connection
            .query_pointer(desktop.root)
            .map_err(changed)?
            .reply()
            .map_err(changed)?
            .mask,
    );
    if stop.load(Ordering::Acquire) || active.first() != Some(&desktop.window) || mask != 0 {
        telemetry::Context::current().x11_guard_rejected(
            "media_paste",
            active.first().copied(),
            desktop.window,
            mask,
            stop.load(Ordering::Acquire),
        );
        return Err(ReadError::WindowChanged);
    }
    let setup = connection.setup();
    let mapping = connection
        .get_keyboard_mapping(setup.min_keycode, setup.max_keycode - setup.min_keycode + 1)
        .map_err(unavailable)?
        .reply()
        .map_err(unavailable)?;
    if mapping.keysyms_per_keycode == 0 {
        return Err(ReadError::X11Unavailable);
    }
    let keycode = |symbol| {
        mapping
            .keysyms
            .chunks(mapping.keysyms_per_keycode as usize)
            .position(|symbols| symbols.first() == Some(&symbol))
            .and_then(|index| u8::try_from(index).ok()?.checked_add(setup.min_keycode))
            .ok_or(ReadError::X11Unavailable)
    };
    let control = keycode(0xffe3)?;
    let v = keycode(0x76)?;
    if stop.load(Ordering::Acquire) {
        return Err(ReadError::WindowChanged);
    }
    if let Some(operation) = operation {
        operation.before(super::super::auth::Effect::Paste)?;
    }
    let at = Instant::now();
    // 始终成对排入按下和释放，即使其中一条返回错误也消费剩余确认，避免修饰键残留。
    let requests = [
        (KEY_PRESS_EVENT, control),
        (KEY_PRESS_EVENT, v),
        (KEY_RELEASE_EVENT, v),
        (KEY_RELEASE_EVENT, control),
    ]
    .map(|(kind, code)| connection.xtest_fake_input(kind, code, 0, desktop.root, 0, 0, 0));
    let mut failed = connection.flush().is_err();
    for request in requests {
        failed |= request
            .map_err(|_| ())
            .and_then(|cookie| cookie.check().map_err(|_| ()))
            .is_err();
    }
    if failed {
        Err(ReadError::AttachmentPrepareUnknown)
    } else {
        Ok(at)
    }
}

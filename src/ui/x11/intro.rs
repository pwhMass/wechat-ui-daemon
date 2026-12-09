// SPDX-License-Identifier: MIT
use super::*;

/// 关闭请求不依赖焦点或点击位置。订阅先于请求，只有目标窗口自己的隐藏/销毁事件
/// 才确认完成；不会把别的窗口事件当成成功，也不通过 D-Bus 轮询等待。
pub(in crate::ui) fn close_intro(
    config: &UiConfig,
    target: &Target,
    before_close: impl FnOnce() -> Result<(), ReadError>,
) -> Result<(), ReadError> {
    let desktop = Desktop::connect(config, target)?;
    desktop
        .connection
        .change_window_attributes(
            desktop.window,
            &ChangeWindowAttributesAux::new().event_mask(EventMask::STRUCTURE_NOTIFY),
        )
        .map_err(changed)?
        .check()
        .map_err(changed)?;
    let event = ClientMessageEvent::new(
        32,
        desktop.window,
        desktop.atom("_NET_CLOSE_WINDOW")?,
        [0, 2, 0, 0, 0],
    );
    before_close()?;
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
    let end = Instant::now() + Duration::from_secs(2);
    while Instant::now() < end {
        match desktop
            .connection
            .poll_for_event()
            .map_err(|_| ReadError::ActionOutcomeUnknown)?
        {
            Some(x11rb::protocol::Event::DestroyNotify(e)) if e.window == desktop.window => {
                return Ok(());
            }
            Some(x11rb::protocol::Event::UnmapNotify(e)) if e.window == desktop.window => {
                return Ok(());
            }
            Some(_) => {}
            None => std::thread::sleep(Duration::from_millis(5)),
        }
    }
    Err(ReadError::ActionOutcomeUnknown)
}

#[cfg(test)]
mod tests {
    use super::*;
    /// 手动原生 X11 验收：创建测试窗口并仅关闭该窗口，不关闭微信、不发送消息。
    #[tokio::test]
    #[ignore = "manual same-user X11 close-event acceptance; creates only a synthetic window"]
    async fn live_close_waits_for_the_owned_synthetic_window() {
        use x11rb::{COPY_DEPTH_FROM_PARENT, COPY_FROM_PARENT, wrapper::ConnectionExt as _};
        let config = UiConfig::from_env().unwrap();
        let mut session = crate::ui::accessibility::Session::new(config.clone());
        let snapshot = session.full().await.unwrap();
        let frame = snapshot
            .nodes
            .iter()
            .find(|n| {
                crate::login::intro::is_wechat_frame(n)
                    && crate::login::intro::has_main_controls(&snapshot, n.id)
            })
            .unwrap();
        let area = frame.bounds.unwrap();
        let main = Target {
            frame: area,
            bounds: area,
            frame_name: frame.name.clone(),
            name: frame.name.clone(),
        };
        let desktop = Desktop::connect(&config, &main).unwrap();
        let connection = &desktop.connection;
        let window = connection.generate_id().unwrap();
        connection
            .create_window(
                COPY_DEPTH_FROM_PARENT,
                window,
                desktop.root,
                100,
                100,
                560,
                440,
                0,
                WindowClass::INPUT_OUTPUT,
                COPY_FROM_PARENT,
                &CreateWindowAux::new().event_mask(EventMask::STRUCTURE_NOTIFY),
            )
            .unwrap()
            .check()
            .unwrap();
        connection
            .change_property32(
                PropMode::REPLACE,
                window,
                desktop.atom("_NET_WM_PID").unwrap(),
                AtomEnum::CARDINAL,
                &[snapshot.pid],
            )
            .unwrap()
            .check()
            .unwrap();
        connection
            .change_property8(
                PropMode::REPLACE,
                window,
                desktop.atom("_NET_WM_NAME").unwrap(),
                desktop.atom("UTF8_STRING").unwrap(),
                "微信".as_bytes(),
            )
            .unwrap()
            .check()
            .unwrap();
        let protocols = desktop.atom("WM_PROTOCOLS").unwrap();
        let delete = desktop.atom("WM_DELETE_WINDOW").unwrap();
        connection
            .change_property32(
                PropMode::REPLACE,
                window,
                protocols,
                AtomEnum::ATOM,
                &[delete],
            )
            .unwrap()
            .check()
            .unwrap();
        connection.map_window(window).unwrap().check().unwrap();
        connection.flush().unwrap();
        let end = Instant::now() + Duration::from_secs(2);
        while !desktop
            .property32(desktop.root, "_NET_CLIENT_LIST")
            .unwrap()
            .contains(&window)
        {
            assert!(Instant::now() < end, "test window was not managed");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let area = Rect {
            x: 100,
            y: 100,
            width: 560,
            height: 440,
        };
        let target = Target {
            frame: area,
            bounds: area,
            frame_name: "微信".into(),
            name: "synthetic intro close acceptance".into(),
        };
        let closing = tokio::task::spawn_blocking(move || close_intro(&config, &target, || Ok(())));
        let mut handled = false;
        let end = Instant::now() + Duration::from_secs(3);
        while !closing.is_finished() && Instant::now() < end {
            while let Some(event) = connection.poll_for_event().unwrap() {
                if let x11rb::protocol::Event::ClientMessage(event) = event
                    && event.window == window
                    && event.type_ == protocols
                    && event.data.as_data32()[0] == delete
                {
                    handled = true;
                    connection.unmap_window(window).unwrap().check().unwrap();
                    connection.flush().unwrap();
                }
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let outcome = closing.await.unwrap();
        connection.destroy_window(window).unwrap().check().unwrap();
        connection.flush().unwrap();
        session.shutdown().await;
        assert!(
            handled,
            "the close request must target our synthetic window"
        );
        assert_eq!(outcome, Ok(()));
    }
}

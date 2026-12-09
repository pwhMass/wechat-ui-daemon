// SPDX-License-Identifier: MIT
use super::*;
use crate::ui::invalidation::Invalidation;

/// 使用真实 X server 验证事件语义，只创建测试自己的窗口，不操作微信控件。
#[tokio::test]
#[ignore = "manual same-user X11 window-watch acceptance; no messages or clipboard"]
async fn hidden_window_preserves_revision_until_it_is_mapped() {
    let config = UiConfig::from_env().unwrap();
    let mut session = crate::ui::accessibility::Session::new(config.clone());
    let snapshot = session.full().await.unwrap();
    let frames: Vec<_> = snapshot
        .nodes
        .iter()
        .filter(|n| n.role == "frame")
        .collect();
    let [frame] = frames.as_slice() else {
        panic!("one WeChat frame required")
    };
    let area = frame.bounds.unwrap();
    let target = Target {
        frame: area,
        bounds: area,
        frame_name: frame.name.clone(),
        name: String::new(),
    };
    let state = Arc::new(Invalidation::default());
    state.events_healthy.store(true, Ordering::Release);
    let watch = GeometryWatch::start(config.clone(), target.clone(), state.clone())
        .await
        .unwrap();
    let desktop = Desktop::connect(&config, &target).unwrap();
    let connection = &desktop.connection;
    let window = connection.generate_id().unwrap();
    let revision = state.window_revision();
    let before = state.version();
    connection
        .create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            window,
            desktop.root,
            0,
            0,
            3,
            3,
            0,
            WindowClass::INPUT_OUTPUT,
            x11rb::COPY_FROM_PARENT,
            &CreateWindowAux::new().override_redirect(1),
        )
        .unwrap()
        .check()
        .unwrap();
    // 根属性通知排在创建通知之后，让监听线程确实经过那条创建事件再断言。
    // 测试只写自己的临时属性，结束时移除。
    let barrier = desktop
        .atom("_WECHAT_UI_DAEMON_TEST_WATCH_BARRIER")
        .unwrap();
    x11rb::wrapper::ConnectionExt::change_property8(
        connection,
        PropMode::REPLACE,
        desktop.root,
        barrier,
        AtomEnum::STRING,
        b"ready",
    )
    .unwrap()
    .check()
    .unwrap();
    let end = Instant::now() + Duration::from_secs(2);
    while state.version() == before && Instant::now() < end {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let observed_creation = state.version() != before;
    let stayed_current = revision.is_current();
    connection.map_window(window).unwrap().check().unwrap();
    let end = Instant::now() + Duration::from_secs(2);
    while revision.is_current() && Instant::now() < end {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let mapped_invalidated = !revision.is_current();
    connection.destroy_window(window).unwrap().check().unwrap();
    connection
        .delete_property(desktop.root, barrier)
        .unwrap()
        .check()
        .unwrap();
    connection.flush().unwrap();
    drop(watch);
    session.shutdown().await;
    assert!(observed_creation, "the event stream must make progress");
    assert!(
        stayed_current,
        "an unmapped helper must preserve the revision"
    );
    assert!(
        mapped_invalidated,
        "mapping a window must invalidate the revision"
    );
}

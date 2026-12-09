// SPDX-License-Identifier: MIT
use super::super::{
    capture::{Captured, now_ms},
    draft::write_empty_editor,
    object,
};
use super::checkpoints::{self, CheckedWindow};
use crate::{
    draft::{self, DraftResult, Editor},
    error::ReadError,
    model::UiState,
    telemetry,
    ui::{UiConfig, invalidation::Invalidation, x11::GeometryWatch},
    wechat::{self, ConversationTarget},
};
use std::sync::Arc;

/// 一条 worker 命令持有的写入上下文。对象引用可以复用，编辑框的正文和状态不能复用。
pub(in crate::ui) struct DraftAccess {
    captured: Captured,
    config: UiConfig,
    editor_id: usize,
    expected: Editor,
    checked_window: CheckedWindow,
    login: crate::ui::auth::Lease,
}

impl DraftAccess {
    pub(in crate::ui) fn into_editor(self) -> Editor {
        self.expected
    }

    pub(in crate::ui) fn into_send_target(self) -> (Editor, CheckedWindow) {
        (self.expected, self.checked_window)
    }

    pub(super) async fn open(
        captured: Captured,
        config: UiConfig,
        requested: &ConversationTarget,
        invalidation: Arc<Invalidation>,
        geometry: Option<&GeometryWatch>,
    ) -> Result<Option<Self>, ReadError> {
        let login = invalidation.login.lease();
        login.check()?;
        let editor_id = wechat::current_conversation(&captured.snapshot)?.editor.id;
        let mut captured = captured;
        let revision = invalidation.window_revision();
        let x11_window = geometry.map(GeometryWatch::last_window);
        let (window_ids, window_state) = refresh(&mut captured, editor_id, false).await?;
        let selected = match wechat::navigation::select(&captured.snapshot, requested) {
            Ok(selected) => selected,
            Err(ReadError::ConversationNotOpened) => return Ok(None),
            Err(error) => return Err(error),
        };
        let conversation = match wechat::navigation::verify_open(&captured.snapshot, &selected) {
            Ok(conversation) => conversation,
            Err(ReadError::ConversationNotOpened) => return Ok(None),
            Err(error) => return Err(error),
        };
        let expected =
            draft::editor_in_open_conversation(captured.snapshot.pid, &selected, conversation)?;
        let checked_window =
            CheckedWindow::new(&captured, window_ids, window_state, revision, x11_window);
        login.check()?;
        Ok(Some(Self {
            captured,
            config,
            editor_id,
            expected,
            checked_window,
            login,
        }))
    }

    pub(in crate::ui) async fn write(&self, text: &str) -> Result<(), ReadError> {
        self.login.check()?;
        // open 只验证定位和输入框状态。是否为空由紧邻设置的 CharacterCount 决定。
        write_empty_editor(
            &self.captured.bus,
            &self.captured.objects[self.editor_id],
            &self.config,
            self.expected.pid,
            text,
        )
        .await
    }

    pub(in crate::ui) async fn verify(
        &mut self,
        requested: &ConversationTarget,
        text: &str,
    ) -> Result<DraftResult, ReadError> {
        self.login
            .check()
            .map_err(|_| ReadError::DraftOutcomeUnknown)?;
        if let Ok(result) = self.verify_editor(text).await {
            self.login
                .check()
                .map_err(|_| ReadError::DraftOutcomeUnknown)?;
            return Ok(result);
        }
        self.login
            .check()
            .map_err(|_| ReadError::DraftOutcomeUnknown)?;
        refresh(&mut self.captured, self.editor_id, true).await?;
        self.login
            .check()
            .map_err(|_| ReadError::DraftOutcomeUnknown)?;
        draft::verify(&self.captured.snapshot, requested, text)
    }

    async fn verify_editor(&self, text: &str) -> Result<DraftResult, ReadError> {
        telemetry::measure("verify_draft_editor", async {
            let bus = &self.captured.bus;
            let object = &self.captured.objects[self.editor_id];
            let (body, truncated) = object::read_text(bus, object, "editor")
                .await
                .map_err(|_| ReadError::DraftOutcomeUnknown)?;
            if truncated || body.as_deref() != Some(text) {
                return Err(ReadError::DraftOutcomeUnknown);
            }
            // 切换会话时微信可以复用编辑框引用，读完正文后还要核对当前会话名。
            let name = object::read_name(bus, object, "editor")
                .await
                .map_err(|_| ReadError::DraftOutcomeUnknown)?;
            if name != self.expected.control.name {
                return Err(ReadError::ConversationChanged);
            }
            telemetry::region_stats(1);
            Ok(DraftResult::ready(name, text, now_ms()))
        })
        .await
    }
}

async fn refresh(
    captured: &mut Captured,
    editor_id: usize,
    read_body: bool,
) -> Result<([usize; 2], UiState), ReadError> {
    telemetry::measure("refresh_draft_target", async {
        let window = checkpoints::check_window(captured).await?;
        let parent = captured.snapshot.nodes[editor_id].parent;
        let (editor, _) = object::read_node_properties(
            &captured.bus,
            &captured.objects[editor_id],
            editor_id,
            parent,
            read_body,
            "editor",
        )
        .await
        .map_err(|_| ReadError::DraftEditorUnavailable)?
        .ok_or(ReadError::DraftEditorUnavailable)?;
        // 原名称来自完整发现。引用在切换后仍可调用，名称必须仍代表原会话。
        if editor.name != captured.snapshot.nodes[editor_id].name {
            return Err(ReadError::ConversationChanged);
        }
        captured.snapshot.nodes[editor_id] = editor;
        captured.snapshot.captured_at_unix_ms = now_ms();
        captured.snapshot.observation = None;
        telemetry::region_stats(3);
        Ok(window)
    })
    .await
}

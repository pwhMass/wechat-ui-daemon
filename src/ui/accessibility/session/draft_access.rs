// SPDX-License-Identifier: MIT
use crate::{
    draft::{self, DraftResult, Editor},
    error::ReadError,
    telemetry,
    ui::UiConfig,
    wechat::{self, ConversationTarget},
};

/// 一条 worker 命令持有的写入上下文。对象引用可以复用，编辑框的正文和状态不能复用。
pub(in crate::ui) struct DraftAccess {
    captured: super::super::Captured,
    config: UiConfig,
    editor_id: usize,
    expected: Editor,
}

impl DraftAccess {
    pub(super) async fn open(
        captured: super::super::Captured,
        config: UiConfig,
        requested: &ConversationTarget,
    ) -> Result<Option<Self>, ReadError> {
        let editor_id = wechat::current_conversation(&captured.snapshot)?.editor.id;
        let mut captured = captured;
        refresh(&mut captured, editor_id).await?;
        let selected = wechat::navigation::select(&captured.snapshot, requested)?;
        match wechat::navigation::read_selected(&captured.snapshot, &selected, 1) {
            Ok(_) => {}
            Err(ReadError::ConversationNotOpened) => return Ok(None),
            Err(error) => return Err(error),
        }
        let expected = draft::prepare(&captured.snapshot, requested)?;
        Ok(Some(Self {
            captured,
            config,
            editor_id,
            expected,
        }))
    }

    pub(in crate::ui) async fn write(&self, text: &str) -> Result<(), ReadError> {
        // open 已实时读取并验证输入框，期间没有聚焦/点击等 UI 动作。
        // 只保留紧邻设置的 CharacterCount==0；复用的是定位，空正文结论不跨命令保存。
        super::super::write_empty_editor(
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
        refresh(&mut self.captured, self.editor_id).await?;
        draft::verify(&self.captured.snapshot, requested, text)
    }
}

async fn refresh(captured: &mut super::super::Captured, editor_id: usize) -> Result<(), ReadError> {
    telemetry::measure("refresh_draft_target", async {
        super::checkpoints::check_window(captured).await?;
        let parent = captured.snapshot.nodes[editor_id].parent;
        let (editor, _) = super::super::read_node(
            &captured.bus,
            &captured.objects[editor_id],
            editor_id,
            parent,
        )
        .await
        .map_err(|_| ReadError::DraftEditorUnavailable)?
        .ok_or(ReadError::DraftEditorUnavailable)?;
        // 原名称来自完整发现。引用在切换后仍可调用，名称必须仍代表原会话。
        if editor.name != captured.snapshot.nodes[editor_id].name {
            return Err(ReadError::ConversationChanged);
        }
        captured.snapshot.nodes[editor_id] = editor;
        captured.snapshot.captured_at_unix_ms = super::super::now_ms();
        captured.snapshot.observation = None;
        telemetry::region_stats(3);
        Ok(())
    })
    .await
}

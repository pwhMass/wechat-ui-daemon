// SPDX-License-Identifier: MIT
//! 原始文件上传与暂存；不读取客户端本地路径，不探测文件类型。
mod staging;

use axum::body::Body;
#[cfg(any(target_os = "linux", test))]
use axum::body::Bytes;
use http_body_util::BodyExt;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncWriteExt, BufWriter};

use crate::{
    error::ReadError,
    wechat::{ChatType, ConversationTarget},
};
use staging::StagedFile;

pub const MAX_FILE_BYTES: usize = 100 * 1024 * 1024;
pub const FILE_RETENTION_SECS: u64 = 24 * 60 * 60;

#[cfg(target_os = "linux")]
pub(crate) async fn start_cleanup() -> Result<(), ReadError> {
    staging::start_cleanup().await
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum FileUpload {
    FileTransfer {
        filename: String,
    },
    Name {
        name: String,
        chat_type: Option<ChatType>,
        filename: String,
    },
}

impl FileUpload {
    pub(crate) fn into_parts(self) -> (ConversationTarget, String) {
        match self {
            Self::FileTransfer { filename } => (ConversationTarget::FileTransfer {}, filename),
            Self::Name {
                name,
                chat_type,
                filename,
            } => (ConversationTarget::Name { name, chat_type }, filename),
        }
    }
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub struct FileRequest {
    pub(crate) target: ConversationTarget,
    pub(crate) source: StagedFile,
    filename: String,
    bytes: usize,
}

impl FileRequest {
    /// 累计实际接收量，分块写盘；超限/断流时清理，不进入 UI 队列。
    pub async fn from_upload(
        target: ConversationTarget,
        filename: String,
        mut body: Body,
    ) -> Result<Self, ReadError> {
        if !target.is_valid() || !valid_filename(&filename) {
            return Err(ReadError::InvalidFile);
        }
        let source = StagedFile::create(&filename).await?;
        let file = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(source.path())
            .await
            .map_err(|_| ReadError::FileStorageUnavailable)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))
                .await
                .map_err(|_| ReadError::FileStorageUnavailable)?;
        }
        let mut file = BufWriter::with_capacity(256 * 1024, file);
        let mut bytes = 0usize;
        while let Some(frame) = body.frame().await {
            let frame = frame.map_err(|_| ReadError::InvalidFile)?;
            if let Ok(data) = frame.into_data() {
                bytes = bytes
                    .checked_add(data.len())
                    .filter(|n| *n <= MAX_FILE_BYTES)
                    .ok_or(ReadError::FileTooLarge)?;
                file.write_all(&data)
                    .await
                    .map_err(|_| ReadError::FileStorageUnavailable)?;
            }
        }
        if bytes == 0 {
            return Err(ReadError::InvalidFile);
        }
        // flush 等待文件写入完成即可让微信读取，无需为每个上传 fsync。
        file.flush()
            .await
            .map_err(|_| ReadError::FileStorageUnavailable)?;
        Ok(Self {
            target,
            source,
            filename,
            bytes,
        })
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn uri(&self) -> Bytes {
        use std::os::unix::ffi::OsStrExt;
        uri_bytes(self.source.path().as_os_str().as_bytes())
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn accepted(&self, chat: String, at: u64, confirmation: &'static str) -> FileResult {
        FileResult {
            state: "accepted_by_ui",
            chat,
            filename: self.filename.clone(),
            bytes: self.bytes,
            captured_at_unix_ms: at,
            confirmation_source: confirmation,
        }
    }
}

fn valid_filename(name: &str) -> bool {
    !name.trim().is_empty()
        && name.len() <= 255
        && ![".", ".."].contains(&name)
        && !name
            .chars()
            .any(|c| c.is_control() || c == '/' || c == '\\')
}

#[cfg(any(target_os = "linux", test))]
fn uri_bytes(path: &[u8]) -> Bytes {
    use std::fmt::Write;
    let mut uri = String::from("file://");
    for &b in path {
        if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
            uri.push(char::from(b));
        } else {
            write!(uri, "%{b:02X}").unwrap();
        }
    }
    uri.push_str("\r\n");
    uri.into()
}

#[derive(Debug, Serialize)]
pub struct FileResult {
    pub state: &'static str,
    pub chat: String,
    pub filename: String,
    pub bytes: usize,
    pub captured_at_unix_ms: u64,
    pub confirmation_source: &'static str,
}

#[cfg(test)]
mod tests {
    #[test]
    fn upload_retains_chat_type_when_building_the_target() {
        for (value, expected) in [
            ("contact", super::ChatType::Contact),
            ("group", super::ChatType::Group),
        ] {
            let query: super::FileUpload = serde_json::from_value(serde_json::json!({"kind":"name","name":"同名目标","chat_type":value,"filename":"synthetic.txt"})).unwrap();
            let (target, filename) = query.into_parts();
            assert_eq!(
                target,
                super::ConversationTarget::Name {
                    name: "同名目标".into(),
                    chat_type: Some(expected)
                }
            );
            assert_eq!(filename, "synthetic.txt");
        }
    }
    use super::*;
    #[test]
    fn filenames_cannot_escape_the_private_upload_directory() {
        for name in ["", " ", ".", "..", "../a", "a/b", "a\\b", "a\n", "a\0"] {
            assert!(!valid_filename(name), "{name:?}");
        }
        assert!(!valid_filename(&"测".repeat(86)));
        assert!(valid_filename("测试 #1?.txt"));
        assert!(valid_filename(&"x".repeat(255)));
        assert_eq!(
            uri_bytes("/tmp/测试 #1?.txt".as_bytes()),
            "file:///tmp/%E6%B5%8B%E8%AF%95%20%231%3F.txt\r\n"
        );
    }
}

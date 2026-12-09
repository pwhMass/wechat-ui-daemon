// SPDX-License-Identifier: MIT

use axum::body::Bytes;
use image::{ImageFormat, io::Reader as ImageReader};
use serde::Serialize;
use std::io::Cursor;

use crate::{error::ReadError, wechat::ConversationTarget};

pub const MAX_IMAGE_BYTES: usize = 100 * 1024 * 1024;

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub struct ImageRequest {
    pub(crate) target: ConversationTarget,
    pub(crate) bytes: Bytes,
    format: ImageFormat,
    width: u32,
    height: u32,
}

impl ImageRequest {
    pub fn new(target: ConversationTarget, bytes: Bytes) -> Result<Self, ReadError> {
        if bytes.len() > MAX_IMAGE_BYTES {
            return Err(ReadError::ImageTooLarge);
        }
        if !target.is_valid() || bytes.is_empty() {
            return Err(ReadError::InvalidImage);
        }
        let format = image::guess_format(&bytes).map_err(|_| ReadError::UnsupportedImage)?;
        if !matches!(format, ImageFormat::Png | ImageFormat::Jpeg) {
            return Err(ReadError::UnsupportedImage);
        }
        // 只解析格式和尺寸，保持原始编码供微信解码，避免为大图额外分配像素缓冲区。
        let (width, height) = ImageReader::with_format(Cursor::new(&bytes), format)
            .into_dimensions()
            .map_err(|_| ReadError::InvalidImage)?;
        if width == 0 || height == 0 {
            return Err(ReadError::InvalidImage);
        }
        Ok(Self {
            target,
            bytes,
            format,
            width,
            height,
        })
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn mime(&self) -> &'static str {
        match self.format {
            ImageFormat::Png => "image/png",
            ImageFormat::Jpeg => "image/jpeg",
            _ => unreachable!(),
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn accepted(
        &self,
        chat: String,
        at: u64,
        confirmation: &'static str,
    ) -> ImageResult {
        ImageResult {
            state: "accepted_by_ui",
            chat,
            media_type: self.mime(),
            bytes: self.bytes.len(),
            width: self.width,
            height: self.height,
            captured_at_unix_ms: at,
            confirmation_source: confirmation,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct ImageResult {
    pub state: &'static str,
    pub chat: String,
    pub media_type: &'static str,
    pub bytes: usize,
    pub width: u32,
    pub height: u32,
    pub captured_at_unix_ms: u64,
    pub confirmation_source: &'static str,
}

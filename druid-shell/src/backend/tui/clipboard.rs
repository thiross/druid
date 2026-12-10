// Copyright 2026 the Druid Authors
// SPDX-License-Identifier: Apache-2.0

//! Terminal clipboard support.

use std::io::{self, Write};
use std::sync::Arc;

use crate::clipboard::{ClipboardFormat, FormatId};

#[derive(Debug, Clone, Default)]
pub struct Clipboard {
    paste_text: Option<Arc<str>>,
}

impl Clipboard {
    pub(crate) fn for_paste(text: String) -> Self {
        Self {
            paste_text: Some(Arc::from(text)),
        }
    }

    pub fn put_string(&mut self, string: impl AsRef<str>) {
        write_osc52(string.as_ref().as_bytes());
    }

    pub fn put_formats(&mut self, formats: &[ClipboardFormat]) {
        if let Some(format) = formats
            .iter()
            .find(|format| format.identifier == ClipboardFormat::TEXT)
        {
            write_osc52(&format.data);
        }
    }

    pub fn get_string(&self) -> Option<String> {
        self.paste_text.as_deref().map(str::to_owned)
    }

    pub fn preferred_format(&self, formats: &[FormatId]) -> Option<FormatId> {
        self.paste_text.as_ref().and_then(|_| {
            formats
                .contains(&ClipboardFormat::TEXT)
                .then_some(ClipboardFormat::TEXT)
        })
    }

    pub fn get_format(&self, format: FormatId) -> Option<Vec<u8>> {
        (format == ClipboardFormat::TEXT)
            .then(|| {
                self.paste_text
                    .as_deref()
                    .map(|text| text.as_bytes().to_vec())
            })
            .flatten()
    }

    pub fn available_type_names(&self) -> Vec<String> {
        self.paste_text
            .as_ref()
            .map(|_| vec![ClipboardFormat::TEXT.to_owned()])
            .unwrap_or_default()
    }
}

fn write_osc52(data: &[u8]) {
    let mut stdout = io::stdout().lock();
    let _ = write!(stdout, "\x1b]52;c;{}\x07", base64(data));
    let _ = stdout.flush();
}

fn base64(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut encoded = String::with_capacity(data.len().div_ceil(3) * 4);

    for chunk in data.chunks(3) {
        let first = chunk[0];
        let second = chunk.get(1).copied().unwrap_or(0);
        let third = chunk.get(2).copied().unwrap_or(0);

        encoded.push(TABLE[(first >> 2) as usize] as char);
        encoded.push(TABLE[(((first & 0b11) << 4) | (second >> 4)) as usize] as char);
        if chunk.len() > 1 {
            encoded.push(TABLE[(((second & 0b1111) << 2) | (third >> 6)) as usize] as char);
        } else {
            encoded.push('=');
        }
        if chunk.len() > 2 {
            encoded.push(TABLE[(third & 0b11_1111) as usize] as char);
        } else {
            encoded.push('=');
        }
    }

    encoded
}

#[cfg(test)]
mod tests {
    use super::{base64, Clipboard};
    use crate::clipboard::ClipboardFormat;

    #[test]
    fn encodes_base64() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"hello world"), "aGVsbG8gd29ybGQ=");
    }

    #[test]
    fn paste_clipboard_exposes_only_the_pasted_text() {
        let clipboard = Clipboard::for_paste("alpha\nbeta".to_owned());
        assert_eq!(clipboard.get_string().as_deref(), Some("alpha\nbeta"));
        assert_eq!(
            clipboard.preferred_format(&[ClipboardFormat::TEXT]),
            Some(ClipboardFormat::TEXT)
        );
        assert_eq!(
            clipboard.get_format(ClipboardFormat::TEXT),
            Some(b"alpha\nbeta".to_vec())
        );
        assert_eq!(
            clipboard.available_type_names(),
            vec![ClipboardFormat::TEXT.to_owned()]
        );
    }
}

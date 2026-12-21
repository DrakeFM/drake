use std::io::Read;

use wl_clipboard_rs::copy::{MimeSource, MimeType, Options, Source};
use wl_clipboard_rs::paste::{self, ClipboardType, Seat};

use crate::transfer_data::TransferData;

pub fn read_contents(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    let mib = crate::tuning::clipboard::COPY_CONTENTS_MIB;
    read_bounded(std::fs::File::open(path)?, mib * 1024 * 1024).and_then(|bytes| {
        bytes.ok_or_else(|| std::io::Error::other(crate::strings::msg_copy_contents_too_large(mib)))
    })
}

/// Reads at most `limit` bytes; `None` when the reader holds more.
fn read_bounded(reader: impl Read, limit: usize) -> std::io::Result<Option<Vec<u8>>> {
    let mut bytes = Vec::new();
    reader.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    Ok((bytes.len() <= limit).then_some(bytes))
}

pub fn write(data: &TransferData) -> Result<(), String> {
    let mime_sources = data.to_mime_sources();
    tracing::debug!(
        "clipboard::write — {} MIME type(s): [{}]",
        mime_sources.len(),
        mime_sources
            .iter()
            .map(|(m, b)| format!("{m} ({} bytes)", b.len()))
            .collect::<Vec<_>>()
            .join(", ")
    );
    for (mime, bytes) in &mime_sources {
        if mime == "text/uri-list" || mime == "x-special/gnome-copied-files" {
            if let Ok(text) = std::str::from_utf8(bytes) {
                tracing::debug!("clipboard::write — {mime}:\n{text}");
            }
        }
    }

    let sources: Vec<MimeSource> = mime_sources
        .into_iter()
        .map(|(mime, bytes)| MimeSource {
            source: Source::Bytes(bytes.into_boxed_slice()),
            mime_type: MimeType::Specific(mime),
        })
        .collect();

    let mut opts = Options::new();
    if matches!(data, TransferData::Files { .. }) {
        opts.omit_additional_text_mime_types(true);
    }
    match opts.copy_multi(sources).map_err(|e| e.to_string()) {
        Ok(()) => {
            tracing::debug!("clipboard::write — Wayland selection acquired OK");
            Ok(())
        }
        Err(e) => {
            tracing::warn!("clipboard::write — failed: {e}");
            Err(e)
        }
    }
}

pub fn write_text(text: &str) -> Result<(), String> {
    let opts = Options::new();
    opts.copy(
        Source::Bytes(text.as_bytes().to_vec().into_boxed_slice()),
        MimeType::Text,
    )
    .map_err(|e| e.to_string())
}

pub fn read_best() -> Result<Option<TransferData>, String> {
    let mime_types = match paste::get_mime_types(ClipboardType::Regular, Seat::Unspecified) {
        Ok(types) => types,
        Err(paste::Error::NoSeats | paste::Error::ClipboardEmpty | paste::Error::NoMimeType) => {
            tracing::debug!("clipboard::read_best — clipboard empty / no seats / no MIME");
            return Ok(None);
        }
        Err(e) => {
            tracing::warn!("clipboard::read_best — get_mime_types error: {e}");
            return Err(e.to_string());
        }
    };

    let mut available: Vec<&str> = mime_types.iter().map(String::as_str).collect();
    available.sort_unstable();
    tracing::debug!(
        "clipboard::read_best — {} available MIME types: {:?}",
        available.len(),
        available
    );

    const PRIORITY: &[&str] = &[
        "x-special/gnome-copied-files",
        "text/uri-list",
        "image/png",
        "image/jpeg",
        "image/webp",
        "image/gif",
        "image/avif",
    ];

    let chosen = PRIORITY.iter().find(|&&m| mime_types.contains(m)).copied();
    let Some(mime) = chosen else {
        tracing::debug!(
            "clipboard::read_best — no usable MIME type in priority list, ignoring clipboard"
        );
        return Ok(None);
    };
    tracing::debug!("clipboard::read_best — chose mime '{mime}'");

    let (mut pipe, _) = paste::get_contents(
        ClipboardType::Regular,
        Seat::Unspecified,
        paste::MimeType::Specific(mime),
    )
    .map_err(|e| {
        tracing::warn!("clipboard::read_best — get_contents({mime}) error: {e}");
        e.to_string()
    })?;

    let mib = crate::tuning::clipboard::PASTE_MIB;
    let data = read_bounded(&mut pipe, mib * 1024 * 1024)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| crate::strings::msg_paste_too_large(mib))?;
    tracing::debug!(
        "clipboard::read_best — read {} bytes for '{mime}'",
        data.len()
    );

    if mime == "text/uri-list" || mime == "x-special/gnome-copied-files" {
        if let Ok(text) = std::str::from_utf8(&data) {
            tracing::debug!("clipboard::read_best — content:\n{text}");
        }
    }

    let transfer = TransferData::from_clipboard_read(mime, &data);
    tracing::debug!("clipboard::read_best — decoded: {transfer:?}");
    Ok(Some(transfer))
}

pub fn clear() {
    tracing::debug!("clipboard::clear — replacing selection with empty uri-list");
    let mut opts = Options::new();
    opts.omit_additional_text_mime_types(true);
    match opts.copy_multi(vec![MimeSource {
        source: Source::Bytes(Box::new([])),
        mime_type: MimeType::Specific("text/uri-list".into()),
    }]) {
        Ok(()) => tracing::debug!("clipboard::clear — OK"),
        Err(e) => tracing::warn!("clipboard::clear — failed: {e}"),
    }
}

#[cfg(test)]
mod bounded_tests {
    use super::*;
    #[test]
    fn contents_limit_checks_actual_bytes() {
        assert_eq!(
            read_bounded(&b"abcd"[..], 4).unwrap(),
            Some(b"abcd".to_vec())
        );
        assert_eq!(read_bounded(&b"abcde"[..], 4).unwrap(), None);
        assert_eq!(
            read_bounded(std::io::repeat(0), 4).unwrap(),
            None,
            "an endless offer stops at the limit"
        );
    }
}

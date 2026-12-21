use std::path::PathBuf;

use crate::core::{ClipKind, ClipboardView};

#[derive(Debug, Clone)]
pub enum TransferData {
    Files { kind: ClipKind, paths: Vec<PathBuf> },
    Bytes { mime: String, data: Vec<u8> },
}

impl TransferData {
    pub fn to_mime_sources(&self) -> Vec<(String, Vec<u8>)> {
        match self {
            TransferData::Files { kind, paths } => vec![
                ("text/uri-list".into(), encode_uri_list(paths)),
                (
                    "x-special/gnome-copied-files".into(),
                    encode_gnome_copied(*kind, paths),
                ),
            ],
            TransferData::Bytes { mime, data } => vec![(mime.clone(), data.clone())],
        }
    }

    pub fn from_clipboard_read(mime: &str, data: &[u8]) -> TransferData {
        match mime {
            "x-special/gnome-copied-files" => {
                if let Some((kind, paths)) = decode_gnome_copied(data) {
                    return TransferData::Files { kind, paths };
                }
                TransferData::Bytes {
                    mime: mime.to_string(),
                    data: data.to_vec(),
                }
            }
            "text/uri-list" => TransferData::Files {
                kind: ClipKind::Copy,
                paths: decode_uri_list(data),
            },
            _ => TransferData::Bytes {
                mime: mime.to_string(),
                data: data.to_vec(),
            },
        }
    }

    pub fn as_clipboard_view(&self) -> Option<ClipboardView> {
        match self {
            TransferData::Files { kind, paths } => Some(ClipboardView {
                kind: *kind,
                paths: paths.clone(),
            }),
            TransferData::Bytes { .. } => None,
        }
    }
}

fn encode_uri_list(paths: &[PathBuf]) -> Vec<u8> {
    paths
        .iter()
        .map(|p| path_to_file_uri(p))
        .collect::<Vec<_>>()
        .join("\n")
        .into_bytes()
}

fn decode_uri_list(data: &[u8]) -> Vec<PathBuf> {
    let Ok(text) = std::str::from_utf8(data) else {
        return Vec::new();
    };
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(file_uri_to_path)
        .collect()
}

fn encode_gnome_copied(kind: ClipKind, paths: &[PathBuf]) -> Vec<u8> {
    let action = match kind {
        ClipKind::Cut => "cut",
        ClipKind::Copy => "copy",
    };
    let mut lines = vec![action.to_string()];
    lines.extend(paths.iter().map(|p| path_to_file_uri(p)));
    lines.join("\n").into_bytes()
}

fn decode_gnome_copied(data: &[u8]) -> Option<(ClipKind, Vec<PathBuf>)> {
    let text = std::str::from_utf8(data).ok()?;
    let mut lines = text.lines();
    let kind = match lines.next()? {
        "cut" => ClipKind::Cut,
        "copy" => ClipKind::Copy,
        _ => return None,
    };
    let paths = lines
        .filter(|l| !l.is_empty())
        .filter_map(file_uri_to_path)
        .collect();
    Some((kind, paths))
}

pub(crate) use crate::core::file_uri::{file_uri_to_path, path_to_file_uri};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_uri_decodes_to_an_absolute_path() {
        assert_eq!(
            file_uri_to_path("file:///home/user/a%20b.md"),
            Some(PathBuf::from("/home/user/a b.md"))
        );
        assert_eq!(
            file_uri_to_path("file://localhost/etc/hostname"),
            Some(PathBuf::from("/etc/hostname"))
        );
        assert_eq!(
            file_uri_to_path("file://otherhost.invalid/etc/hostname"),
            None
        );
        assert_eq!(file_uri_to_path("file:///"), Some(PathBuf::from("/")));
    }

    #[test]
    fn file_uri_rejects_non_file_and_hostless_relative() {
        assert_eq!(file_uri_to_path("https://example.org/x"), None);
        assert_eq!(file_uri_to_path("file://host"), None);
    }

    fn files(kind: ClipKind, raw: &[&str]) -> TransferData {
        TransferData::Files {
            kind,
            paths: raw.iter().map(|s| PathBuf::from(*s)).collect(),
        }
    }

    #[test]
    fn uri_list_simple_round_trip() {
        let td = files(ClipKind::Copy, &["/home/user/file.txt"]);
        let src = td.to_mime_sources();
        let (mime, bytes) = src.iter().find(|(m, _)| m == "text/uri-list").unwrap();
        let decoded = TransferData::from_clipboard_read(mime, bytes);
        let TransferData::Files { kind, paths } = decoded else {
            panic!("expected Files")
        };
        assert_eq!(kind, ClipKind::Copy);
        assert_eq!(paths, vec![PathBuf::from("/home/user/file.txt")]);
    }

    #[test]
    fn uri_list_spaces_round_trip() {
        let td = files(ClipKind::Copy, &["/home/user/my documents/a b.txt"]);
        let src = td.to_mime_sources();
        let (mime, bytes) = src.iter().find(|(m, _)| m == "text/uri-list").unwrap();
        let decoded = TransferData::from_clipboard_read(mime, bytes);
        let TransferData::Files { paths, .. } = decoded else {
            panic!()
        };
        assert_eq!(paths[0], PathBuf::from("/home/user/my documents/a b.txt"));
    }

    #[test]
    fn uri_list_unicode_path() {
        let td = files(ClipKind::Copy, &["/home/user/Bilder/über_uns.jpg"]);
        let src = td.to_mime_sources();
        let (mime, bytes) = src.iter().find(|(m, _)| m == "text/uri-list").unwrap();
        let decoded = TransferData::from_clipboard_read(mime, bytes);
        let TransferData::Files { paths, .. } = decoded else {
            panic!()
        };
        assert_eq!(paths[0], PathBuf::from("/home/user/Bilder/über_uns.jpg"));
    }

    #[test]
    fn uri_list_decode_skips_comments_and_blanks() {
        let raw = b"# comment\nfile:///tmp/a.txt\n\nfile:///tmp/b.txt\n";
        let paths = decode_uri_list(raw);
        assert_eq!(
            paths,
            vec![PathBuf::from("/tmp/a.txt"), PathBuf::from("/tmp/b.txt")]
        );
    }

    #[test]
    fn gnome_copied_cut_round_trip() {
        let td = files(ClipKind::Cut, &["/tmp/a.txt", "/tmp/b.txt"]);
        let src = td.to_mime_sources();
        let (mime, bytes) = src
            .iter()
            .find(|(m, _)| m == "x-special/gnome-copied-files")
            .unwrap();
        let decoded = TransferData::from_clipboard_read(mime, bytes);
        let TransferData::Files { kind, paths } = decoded else {
            panic!()
        };
        assert_eq!(kind, ClipKind::Cut);
        assert_eq!(
            paths,
            vec![PathBuf::from("/tmp/a.txt"), PathBuf::from("/tmp/b.txt")]
        );
    }

    #[test]
    fn gnome_copied_copy_round_trip() {
        let td = files(ClipKind::Copy, &["/home/user/photo.jpg"]);
        let src = td.to_mime_sources();
        let (mime, bytes) = src
            .iter()
            .find(|(m, _)| m == "x-special/gnome-copied-files")
            .unwrap();
        let decoded = TransferData::from_clipboard_read(mime, bytes);
        let TransferData::Files { kind, .. } = decoded else {
            panic!()
        };
        assert_eq!(kind, ClipKind::Copy);
    }

    #[test]
    fn gnome_copied_malformed_gives_bytes() {
        let bad = b"neither-cut-nor-copy\nfile:///tmp/x\n";
        let decoded = TransferData::from_clipboard_read("x-special/gnome-copied-files", bad);
        assert!(matches!(decoded, TransferData::Bytes { .. }));
    }

    #[test]
    fn bytes_passthrough() {
        let raw = vec![0x89u8, 0x50, 0x4E, 0x47];
        let td = TransferData::Bytes {
            mime: "image/png".into(),
            data: raw.clone(),
        };
        let src = td.to_mime_sources();
        assert_eq!(src.len(), 1);
        assert_eq!(src[0].0, "image/png");
        let decoded = TransferData::from_clipboard_read("image/png", &raw);
        let TransferData::Bytes { mime, data } = decoded else {
            panic!()
        };
        assert_eq!(mime, "image/png");
        assert_eq!(data, raw);
    }

    #[test]
    fn as_clipboard_view_files() {
        let td = files(ClipKind::Cut, &["/a/b"]);
        let view = td.as_clipboard_view().unwrap();
        assert_eq!(view.kind, ClipKind::Cut);
        assert_eq!(view.paths[0], PathBuf::from("/a/b"));
    }

    #[test]
    fn as_clipboard_view_bytes_is_none() {
        let td = TransferData::Bytes {
            mime: "image/png".into(),
            data: vec![],
        };
        assert!(td.as_clipboard_view().is_none());
    }
}

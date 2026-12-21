use std::ffi::OsString;
use std::fmt::Write as _;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

pub fn path_to_file_uri(path: &Path) -> String {
    let mut uri = String::from("file://");
    for &byte in path.as_os_str().as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => {
                uri.push(byte as char);
            }
            b => {
                let _ = write!(uri, "%{b:02X}");
            }
        }
    }
    uri
}

/// Decodes a `file:` URI to the absolute path it names on this machine. Per RFC 8089 a
/// host other than empty, `localhost` or this machine's own name is a remote file, so it
/// names no local path.
pub fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let slash = rest.find('/')?;
    let (host, path_str) = rest.split_at(slash);
    if !is_local_host(host) {
        return None;
    }
    let decoded = percent_decode(path_str);
    decoded
        .as_bytes()
        .starts_with(b"/")
        .then(|| PathBuf::from(decoded))
}

fn is_local_host(host: &str) -> bool {
    host.is_empty()
        || host.eq_ignore_ascii_case("localhost")
        || host
            .as_bytes()
            .eq_ignore_ascii_case(rustix::system::uname().nodename().to_bytes())
}

pub fn percent_decode(s: &str) -> OsString {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push(h * 16 + l);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    OsString::from_vec(out)
}

fn hex_val(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(bytes: &[u8]) -> PathBuf {
        PathBuf::from(OsString::from_vec(bytes.to_vec()))
    }

    fn round_trip(path: &Path) -> PathBuf {
        file_uri_to_path(&path_to_file_uri(path)).expect("absolute file URI decodes")
    }

    #[test]
    fn non_utf8_path_round_trips_byte_exact() {
        for bytes in [
            &b"/tmp/drake-probe/caf\xe9"[..],
            b"/tmp/\x80/x",
            b"/tmp/a\xe2\x82",
            b"/tmp/\xff\xfe",
            b"/tmp/\xc3\xa9\xe9 x",
        ] {
            let path = raw(bytes);
            assert_eq!(round_trip(&path).as_os_str().as_bytes(), bytes);
        }
    }

    #[test]
    fn non_utf8_bytes_encode_as_their_own_escapes() {
        assert_eq!(
            path_to_file_uri(&raw(b"/tmp/drake-probe/caf\xe9")),
            "file:///tmp/drake-probe/caf%E9"
        );
    }

    #[test]
    fn space_unicode_and_reserved_paths_round_trip_byte_exact() {
        for s in [
            "/home/user/a b.md",
            "/home/user/Ünïcødé/ファイル",
            "/x/100%/#?&=+;,",
            "/",
            "/a%2Fb",
        ] {
            let path = PathBuf::from(s);
            assert_eq!(round_trip(&path).as_os_str().as_bytes(), s.as_bytes());
        }
        assert_eq!(path_to_file_uri(Path::new("/a b")), "file:///a%20b");
    }

    #[test]
    fn only_a_local_host_names_a_local_path() {
        assert_eq!(file_uri_to_path("file:///x"), Some(PathBuf::from("/x")));
        assert_eq!(
            file_uri_to_path("file://localhost/x"),
            Some(PathBuf::from("/x"))
        );
        let own = rustix::system::uname();
        let own = own.nodename().to_string_lossy();
        assert_eq!(
            file_uri_to_path(&format!("file://{own}/x")),
            Some(PathBuf::from("/x"))
        );
        assert_eq!(file_uri_to_path("file://otherhost.invalid/x"), None);
    }

    #[test]
    fn malformed_escape_stays_literal() {
        assert_eq!(percent_decode("/a%zz%4"), OsString::from("/a%zz%4"));
        assert_eq!(
            percent_decode("%41%e9"),
            OsString::from_vec(vec![b'A', 0xe9])
        );
    }
}

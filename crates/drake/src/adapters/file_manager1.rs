use gio::prelude::FileExt;
use std::path::PathBuf;

pub const BUS_NAME: &str = "org.freedesktop.FileManager1";
pub const OBJECT_PATH: &str = "/org/freedesktop/FileManager1";
pub const INTERFACE: &str = "org.freedesktop.FileManager1";

pub const INTERFACE_XML: &str = r#"
<node>
  <interface name="org.freedesktop.FileManager1">
    <method name="ShowFolders">
      <arg type="as" name="URIs" direction="in"/>
      <arg type="s" name="StartupId" direction="in"/>
    </method>
    <method name="ShowItems">
      <arg type="as" name="URIs" direction="in"/>
      <arg type="s" name="StartupId" direction="in"/>
    </method>
    <method name="ShowItemProperties">
      <arg type="as" name="URIs" direction="in"/>
      <arg type="s" name="StartupId" direction="in"/>
    </method>
  </interface>
</node>
"#;

#[derive(Debug, PartialEq, Eq)]
pub struct Reveal {
    pub dir: PathBuf,
    pub select: Option<PathBuf>,
}

pub fn plan(method: &str, uris: &[String]) -> Option<Vec<Reveal>> {
    let reveal_items = match method {
        "ShowItems" | "ShowItemProperties" => true,
        "ShowFolders" => false,
        _ => return None,
    };
    let cap = crate::tuning::desktop::FILE_MANAGER1_FOLDERS;
    let mut out: Vec<Reveal> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for path in uris.iter().filter_map(|u| local_path(u)) {
        let (dir, select) = match (reveal_items, path.parent()) {
            (true, Some(parent)) => (parent.to_path_buf(), Some(path)),
            // The root has no parent folder to open.
            _ => (path, None),
        };
        if seen.contains(&dir) {
            continue;
        }
        if out.len() == cap {
            tracing::warn!(
                cap,
                "FileManager1: more folders than one call opens; the rest are dropped"
            );
            break;
        }
        seen.insert(dir.clone());
        out.push(Reveal { dir, select });
    }
    Some(out)
}

fn local_path(uri: &str) -> Option<PathBuf> {
    if uri.starts_with('/') {
        return Some(PathBuf::from(uri));
    }
    if !uri.starts_with("file://") {
        return None;
    }
    gio::File::for_uri(uri).path()
}

#[cfg(test)]
mod tests {
    #[test]
    fn one_call_opens_at_most_the_tuned_number_of_windows() {
        let uris: Vec<String> = (0..1000).map(|i| format!("file:///r/folder{i}")).collect();
        let reveals = plan("ShowFolders", &uris).expect("known method");
        assert_eq!(reveals.len(), crate::tuning::desktop::FILE_MANAGER1_FOLDERS);
        let twice: Vec<String> = ["file:///r/a", "file:///r/a", "file:///r/b"]
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(plan("ShowFolders", &twice).expect("known method").len(), 2);
    }

    use super::*;

    fn uris(list: &[&str]) -> Vec<String> {
        list.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn show_items_opens_the_parent_selecting_the_file() {
        let got = plan(
            "ShowItems",
            &uris(&["file:///home/user/Downloads/a%20b.pdf"]),
        )
        .unwrap();
        assert_eq!(
            got,
            vec![Reveal {
                dir: "/home/user/Downloads".into(),
                select: Some("/home/user/Downloads/a b.pdf".into()),
            }]
        );
    }

    #[test]
    fn one_window_per_folder_selecting_the_first_item() {
        let got = plan(
            "ShowItems",
            &uris(&["file:///d/x", "file:///d/y", "file:///e/z"]),
        )
        .unwrap();
        assert_eq!(
            got,
            vec![
                Reveal {
                    dir: "/d".into(),
                    select: Some("/d/x".into())
                },
                Reveal {
                    dir: "/e".into(),
                    select: Some("/e/z".into())
                },
            ]
        );
    }

    #[test]
    fn show_folders_opens_the_folder_itself() {
        let got = plan("ShowFolders", &uris(&["file:///d/sub", "/d/sub"])).unwrap();
        assert_eq!(
            got,
            vec![Reveal {
                dir: "/d/sub".into(),
                select: None
            }]
        );
    }

    #[test]
    fn properties_reveal_like_items() {
        let got = plan("ShowItemProperties", &uris(&["file:///d/x"])).unwrap();
        assert_eq!(got[0].select, Some("/d/x".into()));
    }

    #[test]
    fn non_local_uris_are_skipped_and_root_opens_itself() {
        let got = plan(
            "ShowItems",
            &uris(&["https://x/y", "sftp://h/p", "file:///"]),
        )
        .unwrap();
        assert_eq!(
            got,
            vec![Reveal {
                dir: "/".into(),
                select: None
            }]
        );
    }

    #[test]
    fn unknown_method_is_refused() {
        assert!(plan("Frobnicate", &[]).is_none());
    }
}

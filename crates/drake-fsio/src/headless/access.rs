use gio::prelude::*;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

pub fn symbolic(mode: u32) -> String {
    let mut chars = ['-'; 9];
    for (i, bit) in [
        0o400, 0o200, 0o100, 0o040, 0o020, 0o010, 0o004, 0o002, 0o001,
    ]
    .iter()
    .enumerate()
    {
        if mode & bit != 0 {
            chars[i] = ['r', 'w', 'x'][i % 3];
        }
    }
    for (index, bit, on, off) in [
        (2, 0o4000, 's', 'S'),
        (5, 0o2000, 's', 'S'),
        (8, 0o1000, 't', 'T'),
    ] {
        if mode & bit != 0 {
            chars[index] = if chars[index] == 'x' { on } else { off };
        }
    }
    chars.iter().collect()
}

fn acl_marker(path: &Path) -> &'static str {
    let mut unknown = false;
    for name in ["system.posix_acl_access", "system.posix_acl_default"] {
        match rustix::fs::lgetxattr(path, name, &mut [] as &mut [u8]) {
            Ok(n) if n > 0 => return "+",
            Ok(_) | Err(rustix::io::Errno::NODATA | rustix::io::Errno::OPNOTSUPP) => (),
            Err(_) => unknown = true,
        }
    }
    if unknown {
        "?"
    } else {
        ""
    }
}

pub(crate) fn describe(path: &Path) -> String {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return String::new();
    };
    // NSS may block, so keep this lookup in the deadline-bounded child.
    let info = gio::File::for_path(path)
        .query_info(
            "owner::user,owner::group",
            gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
            gio::Cancellable::NONE,
        )
        .ok();
    let user = info
        .as_ref()
        .and_then(|i| i.attribute_string("owner::user"))
        .map_or_else(|| meta.uid().to_string(), |s| s.to_string());
    let group = info
        .as_ref()
        .and_then(|i| i.attribute_string("owner::group"))
        .map_or_else(|| meta.gid().to_string(), |s| s.to_string());
    let mode = meta.mode() & 0o7777;
    format!(
        "{user}:{group} {}{} {mode:03o}",
        symbolic(mode),
        acl_marker(path)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn modes_include_special_bits() {
        assert_eq!(symbolic(0o777), "rwxrwxrwx");
        assert_eq!(symbolic(0o640), "rw-r-----");
        assert_eq!(symbolic(0o4755), "rwsr-xr-x");
        assert_eq!(symbolic(0o2640), "rw-r-S---");
        assert_eq!(symbolic(0o1700), "rwx-----T");
        assert_eq!(symbolic(0o1777), "rwxrwxrwt");
    }
    #[test]
    fn metadata_and_acl_probe_do_not_follow_symlinks() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let root = std::env::temp_dir().join(format!("drake-access-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let file = root.join("file");
        std::fs::write(&file, b"test").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o640)).unwrap();
        assert!(describe(&file).ends_with(" rw-r----- 640"));
        let link = root.join("link");
        symlink(&file, &link).unwrap();
        assert!(describe(&link).contains("rwxrwxrwx"));
        let mut acl = 2u32.to_le_bytes().to_vec();
        for (tag, permission, id) in [
            (1u16, 6u16, u32::MAX),
            (2, 4, std::fs::symlink_metadata(&file).unwrap().uid()),
            (4, 4, u32::MAX),
            (16, 4, u32::MAX),
            (32, 0, u32::MAX),
        ] {
            acl.extend(tag.to_le_bytes());
            acl.extend(permission.to_le_bytes());
            acl.extend(id.to_le_bytes());
        }
        match rustix::fs::setxattr(
            &file,
            "system.posix_acl_access",
            &acl,
            rustix::fs::XattrFlags::empty(),
        ) {
            Ok(()) => {
                assert_eq!(acl_marker(&file), "+");
                assert_ne!(acl_marker(&link), "+");
                assert!(describe(&file).contains("rw-r-----+ 640"));
            }
            Err(rustix::io::Errno::OPNOTSUPP) => {
                eprintln!("test filesystem does not support POSIX ACLs");
            }
            Err(error) => panic!("set test ACL: {error}"),
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}

use std::path::{Path, PathBuf};
use std::{fs, io};

pub fn folder(root: &Path, slot: i32) -> io::Result<PathBuf> {
    let dir = match slot {
        1 => return Ok(root.to_owned()),
        2 | 3 => root.join(format!("account-{slot}")),
        _ => return Err(io::ErrorKind::InvalidInput.into()),
    };
    fs::create_dir_all(&dir)?;
    let meta = dir.symlink_metadata()?;
    if !meta.is_dir() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 { // FILE_ATTRIBUTE_REPARSE_POINT includes junctions
            return Err(io::ErrorKind::InvalidData.into());
        }
    }
    Ok(dir)
}

const ACTIVE: &str = "active-account";

pub fn current(root: &Path) -> io::Result<i32> {
    match fs::read(root.join(ACTIVE)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(1),
        Err(e) => Err(e),
        Ok(bytes) => match bytes.as_slice() {
            [slot @ b'1'..=b'3'] => Ok(i32::from(*slot - b'0')),
            _ => Err(io::ErrorKind::InvalidData.into()),
        },
    }
}

pub fn select(root: &Path, slot: i32) -> io::Result<()> {
    if !(1..=3).contains(&slot) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    replace(&root.join(ACTIVE), &slot.to_string())
}

pub fn replace(path: &Path, text: &str) -> io::Result<()> {
    use std::io::Write;
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    let mut file = fs::File::create_new(&tmp)?;
    let result = file.write_all(text.as_bytes()).and_then(|_| file.sync_all());
    drop(file);
    let result = result.and_then(|_| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn redirected_slot_is_not_an_account() {
        let root = std::env::temp_dir().join(format!("pitergram-link-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        std::os::unix::fs::symlink(&root, root.join("account-2")).unwrap();
        assert!(folder(&root, 2).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn selection_survives_restart_and_rejects_bad_slots() {
        let root = std::env::temp_dir().join(format!("pitergram-choice-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        assert_eq!(current(&root).unwrap(), 1);
        select(&root, 3).unwrap();
        assert_eq!(current(&root).unwrap(), 3);
        assert!(select(&root, -1).is_err());
        assert_eq!(current(&root).unwrap(), 3);
        select(&root, 1).unwrap();
        assert_eq!(current(&root).unwrap(), 1);
        fs::write(root.join("active-account"), "../2").unwrap();
        assert!(current(&root).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn portable_sessions_never_copy_or_replace_the_original() {
        let root = std::env::temp_dir().join(format!("pitergram-slots-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        fs::write(root.join("config.json"), "original").unwrap();
        assert_eq!(folder(&root, 1).unwrap(), root);
        let second = folder(&root, 2).unwrap();
        assert!(!second.join("config.json").exists());
        fs::write(second.join("config.json"), "second").unwrap();
        assert!(!folder(&root, 3).unwrap().join("config.json").exists());
        assert_eq!(fs::read(folder(&root, 2).unwrap().join("config.json")).unwrap(), b"second");
        assert_eq!(fs::read(root.join("config.json")).unwrap(), b"original");
        assert!(folder(&root, 0).is_err());
        assert!(folder(&root, 4).is_err());
        fs::remove_dir_all(root).unwrap();
    }
}

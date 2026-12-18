//! Explicit saves. Protected transfers retain a delete-on-close handle, never a persistent prefix.
use std::fs::{self, File};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

const CHUNK: u64 = 64 * 1024;

fn resume_offset(bytes: u64, size: Option<u64>) -> io::Result<u64> {
    if size.is_some_and(|n| bytes > n) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(if size == Some(bytes) {
        bytes
    } else {
        bytes / CHUNK * CHUNK
    })
}

pub fn safe_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_control() || "<>:\"/\\|?*".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let name = cleaned.trim_matches(|c: char| c == '.' || c.is_whitespace());
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ["COM", "LPT"].iter().any(|p| {
        stem.strip_prefix(p)
            .is_some_and(|s| s.chars().count() == 1 && "0123456789¹²³".contains(s))
    }) {
        format!("_{name}")
    } else {
        name.to_owned()
    }
}

fn delay(bytes: u64, kib: u32) -> Duration {
    if kib == 0 {
        Duration::ZERO
    } else {
        Duration::from_secs_f64(bytes as f64 / (1024. * kib as f64))
    }
}

pub fn regular(path: &Path) -> bool {
    path.symlink_metadata()
        .is_ok_and(|m| m.is_file() && !redirected(&m))
}

fn redirected(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        meta.is_symlink()
    }
}

pub fn directory(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)?;
    let meta = path.symlink_metadata()?;
    if !meta.is_dir() || redirected(&meta) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(())
}

fn open_part(path: &Path, size: Option<u64>) -> io::Result<(File, u64)> {
    let mut options = File::options();
    options.write(true).read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = if regular(path) {
        options.open(path)?
    } else {
        options.create_new(true).open(path)?
    };
    file.try_lock().map_err(io::Error::from)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if file.metadata()?.nlink() != 1 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
    }
    resume(file, size)
}

fn resume(mut file: File, size: Option<u64>) -> io::Result<(File, u64)> {
    let offset = resume_offset(file.metadata()?.len(), size)?;
    file.set_len(offset)?;
    file.seek(SeekFrom::Start(offset))?;
    Ok((file, offset))
}

#[cfg(windows)]
fn move_new(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(from: *const u16, to: *const u16, flags: u32) -> i32;
    }
    fn wide(path: &Path) -> io::Result<Vec<u16>> {
        let mut s: Vec<_> = path.as_os_str().encode_wide().collect();
        if s.contains(&0) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        s.push(0);
        Ok(s)
    }
    let (from, to) = (wide(from)?, wide(to)?);
    // No REPLACE_EXISTING or COPY_ALLOWED: same-volume rename or fail.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(unix)]
fn cpath(path: &Path) -> io::Result<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;
    Ok(std::ffi::CString::new(path.as_os_str().as_bytes())?)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn move_new(from: &Path, to: &Path) -> io::Result<()> {
    use std::ffi::c_char;
    let (from, to) = (cpath(from)?, cpath(to)?);
    #[cfg(target_os = "linux")]
    let rc = {
        unsafe extern "C" {
            fn renameat2(a: i32, from: *const c_char, b: i32, to: *const c_char, flags: u32)
            -> i32;
        }
        const AT_FDCWD: i32 = -100;
        const RENAME_NOREPLACE: u32 = 1;
        unsafe {
            renameat2(
                AT_FDCWD,
                from.as_ptr(),
                AT_FDCWD,
                to.as_ptr(),
                RENAME_NOREPLACE,
            )
        }
    };
    #[cfg(target_os = "macos")]
    let rc = {
        unsafe extern "C" {
            fn renamex_np(from: *const c_char, to: *const c_char, flags: u32) -> i32;
        }
        const RENAME_EXCL: u32 = 4;
        unsafe { renamex_np(from.as_ptr(), to.as_ptr(), RENAME_EXCL) }
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn move_new(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

// Never write a protected prefix to a named, persistent file. Queue clones
// retain the handle for resume; the kernel cleans up even on process::exit.
fn protected_file(temp: &Path) -> io::Result<File> {
    let mut options = File::options();
    options.read(true).write(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const DELETE: u32 = 0x10000;
        let f = options
            .create_new(true)
            .access_mode(0xc0000000 | DELETE)
            .share_mode(0)
            .open(temp)?;
        disposition(&f, true)?;
        Ok(f)
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        const O_TMPFILE: i32 = 0o20200000;
        options
            .mode(0o600)
            .custom_flags(O_TMPFILE)
            .open(temp.parent().ok_or(io::ErrorKind::InvalidInput)?)
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let file = options.mode(0o600).create_new(true).open(temp)?;
        fs::remove_file(temp)?;
        Ok(file)
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(windows)]
fn file_info(file: &File, class: i32, ptr: *const std::ffi::c_void, len: u32) -> io::Result<()> {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetFileInformationByHandle(
            file: *mut c_void,
            class: i32,
            info: *const c_void,
            len: u32,
        ) -> i32;
    }
    if unsafe { SetFileInformationByHandle(file.as_raw_handle(), class, ptr, len) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(windows)]
fn disposition(file: &File, delete: bool) -> io::Result<()> {
    const FILE_DISPOSITION_INFO: i32 = 4;
    file_info(
        file,
        FILE_DISPOSITION_INFO,
        std::ptr::from_ref(&(delete as i32)).cast(),
        4,
    )
}

fn publish_protected(file: &File, path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        const FILE_RENAME_INFO: i32 = 3;
        // FILE_RENAME_INFO: flags, aligned null root handle, byte count, UTF-16 path.
        let name: Vec<_> = path.as_os_str().encode_wide().collect();
        if name.contains(&0) || name.len() > 32767 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut info = vec![0usize; 3 + (name.len() * 2).div_ceil(size_of::<usize>())];
        let len = (name.len() * 2) as u32;
        info[2] = len as usize;
        unsafe {
            std::ptr::copy_nonoverlapping(
                name.as_ptr(),
                info.as_mut_ptr().add(2).cast::<u16>().add(2),
                name.len(),
            );
        }
        if fs::symlink_metadata(path).is_ok() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        // Windows can deny renaming a delete-pending file. Only disarm at
        // commit, after the full download, and rearm on any failed rename.
        disposition(file, false)?;
        if let Err(err) = file_info(
            file,
            FILE_RENAME_INFO,
            info.as_ptr().cast(),
            (info.len() * size_of::<usize>()) as u32,
        ) {
            disposition(file, true)?;
            return Err(err);
        }
        Ok(())
    }
    #[cfg(target_os = "linux")]
    {
        use std::{ffi::c_char, os::fd::AsRawFd};
        unsafe extern "C" {
            fn linkat(fd: i32, from: *const c_char, dir: i32, to: *const c_char, flags: i32)
            -> i32;
        }
        let path = cpath(path)?;
        const AT_EMPTY_PATH: i32 = 0x1000;
        if unsafe {
            linkat(
                file.as_raw_fd(),
                c"".as_ptr(),
                -100,
                path.as_ptr(),
                AT_EMPTY_PATH,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        use std::{ffi::c_char, os::fd::AsRawFd};
        unsafe extern "C" {
            fn fclonefileat(fd: i32, dir: i32, to: *const c_char, flags: u32) -> i32;
        }
        let path = cpath(path)?;
        const AT_FDCWD: i32 = -2;
        if unsafe { fclonefileat(file.as_raw_fd(), AT_FDCWD, path.as_ptr(), 0) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    Err(io::ErrorKind::Unsupported.into())
}

fn publish(
    dir: &Path,
    name: &str,
    mut commit: impl FnMut(&Path) -> io::Result<()>,
) -> io::Result<PathBuf> {
    let (stem, suffix) = name.rfind('.').map_or((name, ""), |i| name.split_at(i));
    for i in 0..10000 {
        let candidate = if i == 0 {
            dir.join(name)
        } else {
            dir.join(format!("{stem} ({i}){suffix}"))
        };
        match commit(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attachment {
    owner: i64,
    peer: i64,
    id: i32,
    kind: String,
    name: String,
    size: Option<u64>,
    media_id: i64,
    preview: (i32, i32, i32),
}

impl Attachment {
    pub fn key(&self) -> (i64, i32) {
        (self.peer, self.id)
    }
    fn matches(&self, other: &Self) -> bool {
        self.media_id != 0 && self == other
    }
}

use crate::{
    chats::{self, resolve_peer},
    error::UiError,
    media,
    store::chats::MessageRow,
    tg::{Handles, Telegram},
};
use grammers_client::media::Media;
use std::io::Read;

#[derive(Clone)]
pub struct Request {
    pub original: Attachment,
    pub dir: PathBuf,
    pub name: String,
    /// Only a file explicitly selected for replacement by the user.
    pub replace: Option<std::time::SystemTime>,
    private: std::sync::Arc<std::sync::Mutex<Option<File>>>,
}

impl Request {
    pub fn new(
        original: Attachment,
        dir: PathBuf,
        name: String,
        replace: Option<std::time::SystemTime>,
    ) -> Self {
        Self {
            original,
            dir,
            name,
            replace,
            private: Default::default(),
        }
    }
}

struct Stage(PathBuf);
impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn invalid() -> UiError {
    UiError::new("MEDIA_EMPTY", "the file is not available")
}
fn changed() -> UiError {
    UiError::new(
        "MEDIA_CHANGED",
        "The attachment changed. Refresh the chat and choose the file again.",
    )
}
fn locked() -> UiError {
    UiError::new("LOCKED", "account changed or locked")
}

async fn load(
    tg: &Telegram,
    owner: i64,
    peer_id: i64,
    id: i32,
) -> Result<(Handles, Media, Attachment), UiError> {
    let handles = tg.handles().await?;
    if handles.owner != owner || tg.is_locked() {
        return Err(locked());
    }
    let peer = resolve_peer(&handles, peer_id).await?;
    let message = handles
        .client
        .get_messages_by_id(peer, &[id])
        .await?
        .into_iter()
        .next()
        .flatten()
        .ok_or_else(invalid)?;
    if message.id() != id || chats::dialog_id(message.peer_id()) != peer_id {
        return Err(changed());
    }
    let media = media::media_of(&message).ok_or_else(invalid)?;
    if media::is_ephemeral(&media) {
        return Err(UiError::new(
            "MEDIA_EPHEMERAL",
            "self-destructing media cannot be saved",
        ));
    }
    let media_id = match &media {
        Media::Document(d) if d.raw.document.is_some() => d.id(),
        Media::Photo(p) if p.raw.photo.is_some() => p.id(),
        _ => return Err(invalid()),
    };
    let size = media.size().map(|n| n as u64);
    let info = media::describe(&message);
    let (width, height) = info
        .image
        .as_ref()
        .map_or((0, 0), |img| (img.width, img.height));
    if media_id == 0 {
        return Err(invalid());
    }
    let original = Attachment {
        owner,
        peer: peer_id,
        id,
        kind: info.kind.into(),
        name: info.file_name,
        size,
        media_id,
        preview: (width, height, info.duration),
    };
    Ok((handles, media, original))
}

/// MessageRow has no Telegram file ID. Resolve it immediately, before a queue wait or dialog.
pub async fn pin(tg: &Telegram, owner: i64, row: &MessageRow) -> Result<Attachment, UiError> {
    let (_, _, original) = load(tg, owner, row.peer_id, row.id).await?;
    if original.kind != row.kind
        || original.name != row.file_name
        || original.preview != (row.image_w, row.image_h, row.duration)
        || (row.file_size > 0 && original.size != Some(row.file_size as u64))
    {
        return Err(changed());
    }
    Ok(original)
}

pub async fn save(
    tg: &Telegram,
    req: Request,
    kib: u32,
    mut progress: impl FnMut(u64, Option<u64>),
) -> Result<PathBuf, UiError> {
    if req.name.is_empty() || safe_name(&req.name) != req.name || !req.dir.is_absolute() {
        return Err(io::Error::from(io::ErrorKind::InvalidInput).into());
    }
    let pin = &req.original;
    let (handles, media, current) = load(tg, pin.owner, pin.peer, pin.id).await?;
    if !pin.matches(&current) {
        return Err(changed());
    }
    let size = pin.size;
    let protected = tg.passcode_on() || req.private.lock().map_err(UiError::internal)?.is_some();
    if protected && req.replace.is_some() {
        return Err(UiError::new(
            "FILE_EXISTS",
            "Choose a new file name for this download.",
        ));
    }
    directory(&req.dir)?;
    let mut nonce = [0; 16];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut nonce)
        .map_err(UiError::internal)?;
    let temp = req.dir.join(format!(
        ".pitergram-{:x}.oxipart",
        u128::from_le_bytes(nonce)
    ));
    let cache = tg.cache_dir.join("files");
    if tg.is_locked() {
        return Err(locked());
    }
    let part = cache.join(format!(
        "{}-{}-{}-{}-{}.oxipart",
        pin.owner,
        pin.peer,
        pin.id,
        if pin.kind == "photo" { "photo" } else { "doc" },
        pin.media_id
    ));
    let (mut file, mut offset) = if protected {
        let mut held = req.private.lock().map_err(UiError::internal)?;
        let f = match held.as_ref() {
            Some(f) => f,
            None => held.insert(protected_file(&temp)?),
        };
        resume(f.try_clone()?, size)?
    } else {
        directory(&cache)?;
        open_part(&part, size)?
    };
    progress(offset, size);
    let index = i32::try_from(offset / CHUNK).map_err(UiError::internal)?;
    let mut stream = handles
        .client
        .iter_download(&media)
        .chunk_size(CHUNK as i32)
        .skip_chunks(index);
    while Some(offset) != size {
        if kib > 0 {
            tokio::time::sleep(delay(size.map_or(CHUNK, |n| (n - offset).min(CHUNK)), kib)).await;
        }
        if tg.is_locked() {
            return Err(locked());
        }
        let Some(bytes) = stream.next().await? else {
            break;
        };
        if tg.is_locked() {
            return Err(locked());
        }
        let next = offset + bytes.len() as u64;
        if bytes.is_empty()
            || size.is_some_and(|n| next > n || (next < n && bytes.len() as u64 != CHUNK))
        {
            return Err(invalid());
        }
        file.write_all(&bytes)?;
        offset = next;
        progress(offset, size);
    }
    if size.is_some_and(|n| n != offset) || offset == 0 {
        return Err(invalid());
    }
    let recheck = || async {
        let (now, _, fresh) = load(tg, pin.owner, pin.peer, pin.id).await?;
        if !pin.matches(&fresh) {
            return Err(changed());
        }
        if tg.is_locked()
            || (!protected && tg.passcode_on())
            || !std::sync::Arc::ptr_eq(&handles.session, &now.session)
        {
            return Err(locked());
        }
        Ok(())
    };
    if protected {
        file.sync_all()?;
        recheck().await?;
        let path = publish(&req.dir, &req.name, |path| publish_protected(&file, path))?;
        req.private.lock().map_err(UiError::internal)?.take();
        return Ok(path);
    }
    if tg.passcode_on() {
        return Err(locked());
    }
    let mut out = File::create_new(&temp)?;
    let stage = Stage(temp);
    file.rewind()?;
    let mut buf = vec![0; 256 * 1024];
    while offset > 0 {
        tokio::task::yield_now().await;
        if tg.is_locked() || tg.passcode_on() {
            return Err(locked());
        }
        let n = buf.len().min(offset as usize);
        file.read_exact(&mut buf[..n])?;
        out.write_all(&buf[..n])?;
        offset -= n as u64;
    }
    out.sync_all()?;
    drop(out);
    recheck().await?;
    let path = if let Some(time) = req.replace {
        let path = req.dir.join(&req.name);
        if !regular(&path) || path.metadata()?.modified()? != time {
            return Err(io::Error::from(io::ErrorKind::AlreadyExists).into());
        }
        fs::rename(&stage.0, &path)?;
        path
    } else {
        publish(&req.dir, &req.name, |path| move_new(&stage.0, path))?
    };
    drop(file);
    let _ = fs::remove_file(part);
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reloaded_attachment_must_match_the_original_not_the_save_as_name() {
        let pin = Attachment {
            owner: 1,
            peer: 2,
            id: 3,
            kind: "document".into(),
            name: "original.pdf".into(),
            size: Some(100),
            media_id: 71,
            preview: (0, 0, 0),
        };
        assert!(pin.matches(&pin));
        for edited in [
            Attachment {
                preview: (400, 300, 10),
                ..pin.clone()
            },
            Attachment {
                media_id: 72,
                ..pin.clone()
            },
            Attachment {
                name: "other.pdf".into(),
                ..pin.clone()
            },
            Attachment {
                kind: "photo".into(),
                ..pin.clone()
            },
            Attachment {
                size: None,
                ..pin.clone()
            },
            Attachment {
                owner: 4,
                ..pin.clone()
            },
            Attachment {
                peer: 4,
                ..pin.clone()
            },
            Attachment {
                id: 4,
                ..pin.clone()
            },
        ] {
            assert!(!pin.matches(&edited));
        }
    }

    #[test]
    fn protected_pause_resumes_only_whole_chunks_and_removal_closes_the_file() {
        let dir = std::env::temp_dir().join(format!("pitergram-resume-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("partial.oxipart");
        let held = protected_file(&path).unwrap();
        let mut worker = held.try_clone().unwrap();
        worker.write_all(&vec![7; CHUNK as usize + 2]).unwrap();
        drop(worker);
        let (mut worker, offset) = resume(held.try_clone().unwrap(), Some(CHUNK + 20)).unwrap();
        assert_eq!(offset, CHUNK);
        worker.write_all(&[1; 20]).unwrap();
        assert_eq!(held.metadata().unwrap().len(), CHUNK + 20);
        drop(worker);
        drop(held);
        assert!(!path.exists());
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn protected_exit_without_unwinding() {
        if let Some(temp) = std::env::var_os("PITERGRAM_EXIT_TEST_PATH") {
            let mut f = protected_file(Path::new(&temp)).unwrap();
            f.write_all(b"private").unwrap();
            f.sync_all().unwrap();
            std::process::exit(42);
        }
        let dir = std::env::temp_dir().join(format!("pitergram-exit-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .env("PITERGRAM_EXIT_TEST_PATH", dir.join("partial.oxipart"))
            .arg("protected_exit_without_unwinding")
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(42));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    #[cfg(windows)]
    fn protected_failed_rename_still_cleans_up() {
        let dir = std::env::temp_dir().join(format!("pitergram-missing-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let temp = dir.join("partial.oxipart");
        let mut file = protected_file(&temp).unwrap();
        file.write_all(b"complete").unwrap();
        assert!(publish_protected(&file, &dir.join("missing/out.bin")).is_err());
        drop(file);
        assert!(!temp.exists());
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn protected_publish_keeps_the_complete_file_only() {
        let dir = std::env::temp_dir().join(format!("pitergram-secure-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let temp = dir.join("partial.oxipart");
        let held = protected_file(&temp).unwrap();
        let mut file = held.try_clone().unwrap();
        file.write_all(b"complete").unwrap();
        let path = dir.join("new.bin");
        fs::write(&path, b"old").unwrap();
        assert_eq!(
            publish_protected(&file, &path).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&path).unwrap(), b"old");
        fs::remove_file(&path).unwrap();
        publish_protected(&file, &path).unwrap();
        drop(held);
        drop(file);
        assert_eq!(fs::read(&path).unwrap(), b"complete");
        assert!(!temp.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn resumes_only_whole_chunks_and_never_accepts_oversize() {
        assert_eq!(resume_offset(CHUNK + 17, Some(CHUNK * 2)).unwrap(), CHUNK);
        assert_eq!(resume_offset(17, Some(17)).unwrap(), 17);
        assert!(resume_offset(18, Some(17)).is_err());
    }
    #[test]
    fn paths_and_pacing() {
        assert_eq!(safe_name("../a:b?.txt"), "_a_b_.txt");
        assert_eq!(safe_name(".."), "");
        assert_eq!(safe_name("NUL.txt"), "_NUL.txt");
        assert_eq!(delay(CHUNK, 256), Duration::from_millis(250));
        assert_eq!(delay(CHUNK, 0), Duration::ZERO);
    }

    #[test]
    fn restart_truncates_a_torn_write_and_rejects_links() {
        let dir = std::env::temp_dir().join(format!("pitergram-part-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("partial");
        fs::write(&path, vec![7; CHUNK as usize + 11]).unwrap();
        let (mut file, offset) = open_part(&path, None).unwrap();
        assert_eq!(offset, CHUNK);
        file.write_all(&[8]).unwrap();
        drop(file);
        assert_eq!(fs::read(&path).unwrap()[CHUNK as usize..], [8]);
        #[cfg(unix)]
        {
            let link = dir.join("link");
            std::os::unix::fs::symlink(&path, &link).unwrap();
            assert!(open_part(&link, None).is_err());
            fs::remove_file(&link).unwrap();
            fs::hard_link(&path, &link).unwrap();
            assert!(open_part(&link, None).is_err());
        }
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn publish_never_clobbers_existing_default() {
        let dir = std::env::temp_dir().join(format!("pitergram-save-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("out.txt"), b"old").unwrap();
        let temp = dir.join("temp");
        fs::write(&temp, b"new").unwrap();
        let dest = publish(&dir, "out.txt", |path| move_new(&temp, path)).unwrap();
        assert_eq!(fs::read(dest).unwrap(), b"new");
        assert!(
            !temp.exists(),
            "publication must move, not link the temporary file"
        );
        assert_eq!(fs::read(dir.join("out.txt")).unwrap(), b"old");
        fs::remove_dir_all(dir).unwrap();
    }
}

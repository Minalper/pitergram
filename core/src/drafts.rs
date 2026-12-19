//! One account-local file. Replace it in place so a stale plaintext copy
//! can never take precedence over the sealed drafts.
use super::{Telegram, UiError, vault};
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::Path;
use std::sync::{Arc, MutexGuard};

pub(super) const FILE: &str = "native-drafts.json";
const MAGIC: &[u8] = b"PGD1";
type Drafts = HashMap<i64, String>;

fn read(path: &Path, key: Option<&vault::Key>) -> io::Result<Option<(Drafts, bool)>> {
    let bytes = match fs::read(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    let sealed = bytes.strip_prefix(MAGIC);
    let plain;
    let json = if let Some(data) = sealed {
        plain = key
            .and_then(|k| vault::open(k, data))
            .ok_or(io::ErrorKind::InvalidData)?;
        plain
            .strip_prefix(MAGIC)
            .ok_or(io::ErrorKind::InvalidData)?
    } else {
        &bytes[..]
    };
    Ok(Some((serde_json::from_slice(json)?, sealed.is_some())))
}

fn write(path: &Path, rows: &Drafts, key: Option<&vault::Key>) -> io::Result<()> {
    let mut data = serde_json::to_vec(rows)?;
    if let Some(key) = key {
        data = [MAGIC, &vault::seal(key, &[MAGIC, &data].concat())].concat();
    }
    vault::write_atomic(path, &data)
}

impl Telegram {
    // Serialize delayed composer saves with the two passcode transitions.
    fn draft_key(&self) -> Result<MutexGuard<'_, Option<Arc<vault::Key>>>, UiError> {
        let key = self.key.lock().map_err(UiError::internal)?;
        if self.is_locked() || key.is_some() != vault::path(&self.config_dir).try_exists()? {
            return Err(UiError::new("LOCKED", "Drafts are locked"));
        }
        Ok(key)
    }

    pub fn load_drafts(&self) -> Result<Drafts, UiError> {
        let key = self.draft_key()?;
        let path = self.config_dir.join(FILE);
        let Some((rows, sealed)) = read(&path, key.as_deref())? else {
            return Ok(Drafts::new());
        };
        if !sealed && key.is_some() {
            write(&path, &rows, key.as_deref())?;
        }
        Ok(rows)
    }

    pub fn save_drafts(&self, rows: &Drafts) -> Result<(), UiError> {
        let key = self.draft_key()?;
        let path = self.config_dir.join(FILE);
        // A failed read must not turn a damaged file into an empty draft list.
        read(&path, key.as_deref())?;
        write(&path, rows, key.as_deref())?;
        Ok(())
    }

    pub(super) fn convert_drafts(&self, key: &vault::Key, seal: bool) -> Result<(), UiError> {
        // Drain any save which started before the transition marked the account locked.
        let _guard = self.key.lock().map_err(UiError::internal)?;
        let path = self.config_dir.join(FILE);
        if let Some((rows, sealed)) = read(&path, Some(key))?
            && sealed != seal
        {
            write(&path, &rows, seal.then_some(key))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn failed_operations_never_replace_drafts() {
        let _turn = vault::MEDIA_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("pitergram-drafts-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let tg = Telegram::new(dir.clone(), dir.join("data"), dir.join("cache"));
        let path = dir.join(FILE);
        let pass = "draft-pass-1234";
        let rows = Drafts::from([(-42, "unsent".to_owned())]);
        fs::write(&path, b"{broken").unwrap();
        assert!(tg.save_drafts(&rows).is_err());
        assert!(tg.enable_passcode(pass).await.is_err());
        assert!(!tg.passcode_on());
        assert_eq!(fs::read(&path).unwrap(), b"{broken");
        fs::remove_file(&path).unwrap();
        tg.save_drafts(&rows).unwrap();
        let plain = fs::read(&path).unwrap();
        let blocked = dir.join("lock.tmp");
        fs::create_dir(&blocked).unwrap();
        assert!(tg.enable_passcode(pass).await.is_err());
        assert_eq!(fs::read(&path).unwrap(), plain);
        fs::remove_dir(blocked).unwrap();
        let staged = path.with_extension("tmp");
        fs::create_dir(&staged).unwrap();
        assert!(tg.enable_passcode(pass).await.is_err());
        assert!(tg.passcode_on() && tg.is_locked());
        assert_eq!(fs::read(&path).unwrap(), plain);
        fs::remove_dir(&staged).unwrap();
        tg.unlock(pass).await.unwrap();
        assert!(fs::read(&path).unwrap().starts_with(MAGIC));
        // Interrupted legacy migration is retried only after primary unlock.
        tg.lock().await.unwrap();
        fs::write(&path, &plain).unwrap();
        assert!(tg.load_drafts().is_err());
        tg.unlock(pass).await.unwrap();
        assert_eq!(tg.load_drafts().unwrap(), rows);
        let mut damaged = fs::read(&path).unwrap();
        fs::create_dir(&staged).unwrap();
        assert!(tg.save_drafts(&Drafts::new()).is_err());
        assert_eq!(fs::read(&path).unwrap(), damaged);
        assert!(tg.disable_passcode(pass).await.is_err());
        assert!(tg.is_locked() && tg.passcode_on());
        assert_eq!(fs::read(&path).unwrap(), damaged);
        fs::remove_dir(staged).unwrap();
        tg.unlock(pass).await.unwrap();
        assert!(damaged.starts_with(MAGIC));
        *damaged.last_mut().unwrap() ^= 1;
        fs::write(&path, &damaged).unwrap();
        assert!(tg.load_drafts().is_err());
        assert!(tg.save_drafts(&Drafts::new()).is_err());
        assert!(tg.disable_passcode(pass).await.is_err());
        assert!(tg.passcode_on());
        assert_eq!(fs::read(&path).unwrap(), damaged);
        tg.lock().await.unwrap();
        tg.forget_passcode().await.unwrap();
        assert!(!path.exists());
        drop(tg);
        fs::remove_dir_all(dir).unwrap();
    }
}

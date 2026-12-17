//! Slot-local snapshots. `inner` orders reads and writes with account changes.
use super::{Inner, Telegram, UiError, vault};
use ring::digest::{self, SHA256};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Read, Write},
    path::PathBuf,
};

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Space {
    pub owner: i64,
    pub chats: Vec<Chat>,
    #[serde(skip)]
    revision: Option<(Token, Token)>,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Chat {
    pub peer: i64,
    pub title: String,
    pub paused: bool,
    pub lines: Vec<Line>,
    #[serde(default)]
    pub hidden: Vec<i32>,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Line {
    pub id: i32,
    pub date: i32,
    pub sender: String,
    pub text: String,
    pub outgoing: bool,
}

const LIMIT: u64 = 48 * 1024 * 1024;
fn damaged() -> UiError {
    UiError::new("SPACE_DAMAGED", "Cannot verify the local space")
}
fn stale() -> UiError {
    UiError::new("SPACE_STALE", "Reopen the space before saving")
}
fn large() -> UiError {
    UiError::new("SPACE_LIMIT", "Local space exceeds 48 MiB")
}
fn denied() -> UiError {
    UiError::new("NOT_AUTHORIZED", "Not signed into this account")
}

fn remove(path: &std::path::Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

impl Telegram {
    fn space_path(&self) -> PathBuf {
        self.data_dir.join("space.v1")
    }
    fn space_grant(&self) -> PathBuf {
        self.config_dir.join("space-grant.v1")
    }
    // The database pins the current primary grant independently of both replayable files.
    fn space_anchor(&self, anchor: Option<&[u8]>) -> Result<(), UiError> {
        let db = Connection::open_with_flags(self.data_dir.join(super::DB_FILE), OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        db.execute_batch("CREATE TABLE IF NOT EXISTS space_anchor (id INTEGER PRIMARY KEY, digest BLOB)")?;
        db.execute("INSERT OR REPLACE INTO space_anchor VALUES (1, ?1)", [anchor])?;
        Ok(())
    }
    fn current_grant(&self, h: &Header) -> Result<Vec<u8>, UiError> {
        let sealed = Self::space_bytes(self.space_grant())?.ok_or_else(damaged)?;
        let anchor = h.anchor(&sealed)?;
        let db = Connection::open_with_flags(self.data_dir.join(super::DB_FILE), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let record: Vec<u8> = db.query_row("SELECT digest FROM space_anchor WHERE id=1 AND length(digest) BETWEEN 33 AND 256", [], |row| row.get(0))
            .map_err(|_| damaged())?;
        let proof = record.strip_prefix(anchor.as_ref()).ok_or_else(damaged)?;
        // Locked readers can check the public digest, but only the primary key
        // authorizes a generation for refreshing from Telegram's cache.
        if let Some(main) = self.key() {
            let expected = [b"pitergram-space-anchor-v1:".as_slice(), anchor.as_ref()].concat();
            if vault::open(&main, proof).as_deref() != Some(expected.as_slice()) {
                return Err(damaged());
            }
        } else if !self.is_locked() {
            return Err(damaged());
        }
        Ok(sealed)
    }
    pub(super) fn space_main(&self, inner: &Inner, owner: i64) -> Result<(), UiError> {
        if self.is_locked() {
            return Err(UiError::new("LOCKED", "Enter the main passcode first"));
        }
        if owner <= 0 || inner.connection.as_ref().and_then(|c| c.me.as_ref()).map(|m| m.id) != Some(owner) {
            return Err(denied());
        }
        self.lock_instance()
    }
    fn space_bytes(path: PathBuf) -> Result<Option<Vec<u8>>, UiError> {
        let file = match fs::File::open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let mut bytes = Vec::new();
        file.take(LIMIT + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > LIMIT {
            return Err(large());
        }
        Ok(Some(bytes))
    }
    fn space_save(path: PathBuf, bytes: &[u8]) -> Result<(), UiError> {
        if bytes.len() as u64 > LIMIT {
            return Err(large());
        }
        let stage = path.with_extension("tmp");
        remove(&stage)?;
        let mut f = fs::File::create_new(&stage)?;
        let result = (|| -> io::Result<()> {
            crate::config::restrict_to_owner(&stage)?;
            f.write_all(bytes)?;
            f.sync_all()?;
            drop(f);
            fs::rename(&stage, path)
        })();
        if result.is_err() {
            let _ = remove(&stage);
        }
        Ok(result?)
    }
}

type Token = [u8; 16];

pub(super) struct Session {
    epoch: Token,
    attempt: Option<(vault::Key, Vec<u8>)>,
    active: Option<(i64, vault::Key)>,
}
impl Default for Session {
    fn default() -> Self {
        Self {
            epoch: vault::random(),
            attempt: None,
            active: None,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Header {
    primary: Vec<u8>,
    secondary: Option<(vault::VaultFile, Vec<u8>)>,
}

fn context(file: &vault::VaultFile, owner: i64, role: &str) -> String {
    format!("oxigram-space-v1:{role}:{}:{owner}:", file.salt)
}

fn header(bytes: &[u8]) -> Result<(Header, &[u8]), UiError> {
    let end = bytes.iter().take(8192).position(|b| *b == b'\n').ok_or_else(damaged)?;
    let h = serde_json::from_slice(&bytes[..end]).map_err(|_| damaged())?;
    Ok((h, &bytes[end + 1..]))
}

// A secondary session can remove chats, hide lines or toggle pause, never
// subscribe the main account to a new peer or inject history into the copy.
fn local_edit(old: &Space, new: &Space) -> bool {
    let mut chats = old.chats.iter();
    new.chats.iter().all(|c| {
        let Some(prev) = chats.find(|p| p.peer == c.peer) else {
            return false;
        };
        let Some(hidden) = c.hidden.strip_prefix(prev.hidden.as_slice()) else {
            return false;
        };
        c.title == prev.title
            && c.hidden.len() <= 4096
            && hidden.len() + c.lines.len() == prev.lines.len()
            && prev.lines.iter().filter(|l| !hidden.contains(&l.id)).eq(&c.lines)
    })
}

impl Header {
    fn anchor(&self, sealed: &[u8]) -> Result<digest::Digest, UiError> {
        let mut hash = digest::Context::new(&SHA256);
        hash.update(&self.prefix()?);
        hash.update(sealed);
        Ok(hash.finish())
    }
    fn prefix(&self) -> Result<Vec<u8>, UiError> {
        let mut prefix = serde_json::to_vec(self).map_err(UiError::internal)?;
        prefix.push(b'\n');
        Ok(prefix)
    }
    fn decode(&self, key: &vault::Key, cipher: &[u8], owner: Option<i64>, epoch: Token) -> Result<Space, UiError> {
        let raw = vault::open(key, cipher).ok_or_else(damaged)?;
        let bytes = raw.strip_prefix(self.prefix()?.as_slice()).ok_or_else(damaged)?;
        Snapshot::decode(bytes, owner, epoch)
    }
}

fn persist(tg: &Telegram, space: Space, protected: Option<(&Header, &vault::Key)>) -> Result<(), UiError> {
    let mut bytes = match protected {
        Some((h, _)) => h.prefix()?,
        None => Vec::new(),
    };
    // Authenticate the public key slots along with the private snapshot.
    let mut raw = bytes.clone();
    serde_json::to_writer(&mut raw, &(vault::random::<16>(), space)).map_err(UiError::internal)?;
    if raw.len() as u64 > LIMIT {
        return Err(large());
    }
    if let Some((_, key)) = protected {
        bytes.extend_from_slice(&vault::seal(key, &raw));
        Telegram::space_save(tg.space_path(), &bytes)
    } else {
        Telegram::space_save(tg.space_path(), &raw)
    }
}

struct Snapshot {
    space: Space,
    protected: Option<(Header, vault::Key)>,
}

impl Snapshot {
    fn decode(bytes: &[u8], owner: Option<i64>, epoch: Token) -> Result<Space, UiError> {
        let (rev, mut s): (Token, Space) = serde_json::from_slice(bytes).map_err(|_| damaged())?;
        if s.owner <= 0 || owner.is_some_and(|id| s.owner != id) {
            return Err(denied());
        }
        s.revision = Some((epoch, rev));
        Ok(s)
    }
    fn save(self, tg: &Telegram) -> Result<(), UiError> {
        if self.space.chats.is_empty() && !self.protected.as_ref().is_some_and(|(h, _)| h.secondary.is_some()) {
            return tg.space_purge();
        }
        // Only main saves can change the authorized peers or key slots.
        if let Some((mut h, key)) = self.protected {
            let main = tg.key().ok_or_else(damaged)?;
            let file = vault::load(&tg.config_dir).ok_or_else(damaged)?;
            // Fresh wrapping nonce marks a primary generation; local edits retain it.
            h.primary = main.wrap(&key, context(&file, self.space.owner, "main").as_bytes());
            let mut grant = h.prefix()?;
            let peers: Vec<_> = self.space.chats.iter().map(|c| c.peer).collect();
            serde_json::to_writer(&mut grant, &peers).map_err(UiError::internal)?;
            let sealed = vault::seal(&main, &grant);
            let anchor = h.anchor(&sealed)?;
            persist(tg, self.space, Some((&h, &key)))?;
            Telegram::space_save(tg.space_grant(), &sealed)?;
            let payload = [b"pitergram-space-anchor-v1:".as_slice(), anchor.as_ref()].concat();
            let mut record = anchor.as_ref().to_vec();
            record.extend(vault::seal(&main, &payload));
            tg.space_anchor(Some(&record))
        } else {
            persist(tg, self.space, None)
        }
    }
}

impl Telegram {
    fn space_session(&self) -> std::sync::MutexGuard<'_, Session> {
        self.space.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub(super) fn space_reset(&self) -> Token {
        let mut session = self.space_session();
        *session = Session::default();
        session.epoch
    }
    pub fn space_close(&self) {
        self.space_reset();
    }

    // One fallback for this exact failed attempt, not a reusable failure counter.
    pub(super) fn space_attempt(&self, epoch: Token, code: &str) {
        let mut session = self.space_session();
        if session.epoch == epoch {
            let key = vault::Key::random();
            let sealed = vault::seal(&key, code.as_bytes());
            session.attempt = Some((key, sealed));
        }
    }
    fn space_exclusive(&self) -> Result<(), UiError> {
        fs::create_dir_all(&self.data_dir)?;
        self.lock_instance()?;
        remove(&self.space_path().with_extension("tmp"))?;
        remove(&self.space_grant().with_extension("tmp"))?;
        Ok(())
    }
    pub(super) fn space_before_passcode(&self) -> Result<(), UiError> {
        self.space_exclusive()?;
        if self.space_path().try_exists()? {
            return Err(UiError::new(
                "SPACE_RESET_REQUIRED",
                "In the main account, clear the second code and remove all local space chats before changing the main passcode",
            ));
        }
        self.space_close();
        Ok(())
    }
    pub(super) fn space_purge(&self) -> Result<(), UiError> {
        self.space_close();
        self.space_exclusive()?;
        if self.key().is_some() && self.data_dir.join(super::DB_FILE).try_exists()? {
            self.space_anchor(None)?;
        }
        remove(&self.space_grant())?;
        Ok(remove(&self.space_path())?)
    }
    pub fn space_has_code(&self) -> bool {
        let Ok(file) = fs::File::open(self.space_path()) else {
            return false;
        };
        let mut bytes = Vec::new();
        file.take(8192).read_to_end(&mut bytes).is_ok() && header(&bytes).is_ok_and(|(h, _)| h.secondary.is_some() && self.current_grant(&h).is_ok())
    }
    fn space_load(&self, owner: i64, epoch: Token) -> Result<Snapshot, UiError> {
        let bytes = Self::space_bytes(self.space_path())?;
        let empty = Space {
            owner,
            revision: Some((epoch, [0; 16])),
            ..Default::default()
        };
        let Some(main) = self.key() else {
            if vault::path(&self.config_dir).try_exists()? {
                return Err(damaged());
            }
            let space = match bytes {
                Some(b) => Snapshot::decode(&b, Some(owner), epoch)?,
                None => empty,
            };
            return Ok(Snapshot { space, protected: None });
        };
        let file = vault::load(&self.config_dir).ok_or_else(damaged)?;
        let ctx = context(&file, owner, "main");
        if let Some(bytes) = bytes {
            let (h, cipher) = header(&bytes)?;
            let sealed = self.current_grant(&h)?;
            let grant = vault::open(&main, &sealed).ok_or_else(damaged)?;
            let peers = grant.strip_prefix(h.prefix()?.as_slice()).ok_or_else(damaged)?;
            let peers: Vec<i64> = serde_json::from_slice(peers).map_err(|_| damaged())?;
            let key = main.unwrap_key(&h.primary, ctx.as_bytes()).ok_or_else(damaged)?;
            let space = h.decode(&key, cipher, Some(owner), epoch)?;
            // Local removals leave an ordered subset of the main selection.
            let mut allowed = peers.into_iter();
            if !space.chats.iter().all(|c| allowed.any(|peer| peer == c.peer)) {
                return Err(damaged());
            }
            Ok(Snapshot {
                space,
                protected: Some((h, key)),
            })
        } else {
            let key = vault::Key::random();
            let h = Header {
                primary: Vec::new(),
                secondary: None,
            };
            Ok(Snapshot {
                space: empty,
                protected: Some((h, key)),
            })
        }
    }
    pub(super) fn space_check_peer(&self, owner: i64, peer: i64) -> Result<(), UiError> {
        let snap = self.space_load(owner, self.space_session().epoch)?;
        if snap.space.chats.iter().any(|c| c.peer == peer) {
            return Err(UiError::new("SPACE_RESET_REQUIRED", "Remove this chat from the local space first"));
        }
        Ok(())
    }
    pub async fn space_code(&self, owner: i64, code: &str) -> Result<(), UiError> {
        let inner = self.inner.lock().await;
        self.space_main(&inner, owner)?;
        let mut snap = self.space_load(owner, self.space_session().epoch)?;
        let Some((h, key)) = &mut snap.protected else {
            return if code.is_empty() {
                Ok(())
            } else {
                Err(UiError::new("PASSCODE_NONE", "Set a main passcode first"))
            };
        };
        let main = vault::load(&self.config_dir).ok_or_else(damaged)?;
        // A saved old secondary wrapper must not open future snapshots.
        *key = vault::Key::random();
        if code.is_empty() {
            h.secondary = None;
        } else {
            if !vault::valid_passcode(code) {
                return Err(UiError::new("PASSCODE_SHORT", "At least 4 characters"));
            }
            match self.verify(code).await {
                Ok(_) => {
                    return Err(UiError::new(
                        "SPACE_SAME",
                        "Choose a different code from the main passcode",
                    ));
                }
                Err(e) if e.code == "PASSCODE_WRONG" => (),
                Err(e) => return Err(e),
            }
            let code = code.to_owned();
            let (file, second) = tokio::task::spawn_blocking(move || vault::create(&code))
                .await
                .map_err(UiError::internal)?
                .map_err(super::vault_error)?;
            h.secondary = Some((file, second.wrap(key, context(&main, 0, "second").as_bytes())));
        }
        snap.save(self)
    }
    pub async fn space_unlock(&self, code: &str) -> Result<Space, UiError> {
        let _inner = self.inner.lock().await;
        let wrong = || super::vault_error(vault::VaultError::WrongPasscode);
        let epoch = {
            let mut session = self.space_session();
            let (key, sealed) = session.attempt.take().ok_or_else(wrong)?;
            if !self.is_locked()
                || self.key().is_some()
                || vault::open(&key, &sealed).as_deref() != Some(code.as_bytes())
            {
                return Err(wrong());
            }
            session.epoch
        };
        self.space_exclusive()?;
        let bytes = Self::space_bytes(self.space_path())?.ok_or_else(wrong)?;
        let (h, cipher) = header(&bytes)?;
        self.current_grant(&h)?;
        let (file, wrapped) = h.secondary.as_ref().ok_or_else(wrong)?;
        if !file.current_parameters() {
            return Err(damaged());
        }
        let file = file.clone();
        let main = vault::load(&self.config_dir).ok_or_else(damaged)?;
        let code = code.to_owned();
        let second = tokio::task::spawn_blocking(move || vault::unlock(&file, &code))
            .await
            .map_err(UiError::internal)?
            .map_err(super::vault_error)?;
        let key = second
            .unwrap_key(wrapped, context(&main, 0, "second").as_bytes())
            .ok_or_else(damaged)?;
        let s = h.decode(&key, cipher, None, epoch)?;
        let mut session = self.space_session();
        if session.epoch != epoch {
            return Err(stale());
        }
        session.active = Some((s.owner, key));
        // Undo just this attempt. Knowing the second code must not reset main-code throttling.
        let mut failures = self.failures.lock().map_err(|_| damaged())?;
        failures.0 = failures.0.saturating_sub(1);
        if failures.0 == 0 {
            failures.1 = None;
        }
        Ok(s)
    }
    fn secondary(&self, owner: i64, session: &Session) -> Result<(Header, Space), UiError> {
        let Some((id, key)) = &session.active else {
            return Err(UiError::new("LOCKED", "Enter a passcode first"));
        };
        if owner != *id {
            return Err(denied());
        }
        let bytes = Self::space_bytes(self.space_path())?.ok_or_else(damaged)?;
        let (h, cipher) = header(&bytes)?;
        if h.secondary.is_none() {
            return Err(damaged());
        }
        self.current_grant(&h)?;
        let s = h.decode(key, cipher, Some(owner), session.epoch)?;
        Ok((h, s))
    }
    pub async fn space_read(&self, owner: i64) -> Result<Space, UiError> {
        let inner = self.inner.lock().await;
        if self.is_locked() {
            return self.secondary(owner, &self.space_session()).map(|(_, s)| s);
        }
        self.space_main(&inner, owner)?;
        Ok(self.space_load(owner, self.space_session().epoch)?.space)
    }
    pub async fn space_write(&self, space: Space) -> Result<(), UiError> {
        let inner = self.inner.lock().await;
        if self.is_locked() {
            let session = self.space_session();
            let (h, old) = self.secondary(space.owner, &session)?;
            if old.revision != space.revision {
                return Err(stale());
            }
            let (_, key) = session.active.as_ref().ok_or_else(denied)?;
            if !local_edit(&old, &space) {
                return Err(denied());
            }
            return persist(self, space, Some((&h, key)));
        }
        self.space_main(&inner, space.owner)?;
        let mut snap = self.space_load(space.owner, self.space_session().epoch)?;
        if snap.space.revision != space.revision {
            return Err(stale());
        }
        let protected = self.protected_peers(space.owner)?;
        if space.chats.iter().any(|c| protected.contains(&c.peer)) {
            return Err(UiError::new("CHAT_LOCKED", "Cannot copy a password-protected chat"));
        }
        snap.space = space;
        snap.save(self)
    }
}

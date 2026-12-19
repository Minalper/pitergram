//! Telegram connection lifecycle and the login state machine.
//!
//! `grammers_client::Client` is a cheap, thread-safe handle; all network I/O
//! is driven by one background task (`SenderPoolRunner::run`). The mutex here
//! only orders the login steps, it is not needed to use the client.

use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use grammers_client::client::{DialogIter, PasswordToken};
use grammers_client::sender::{AutoSleep, ConnectionParams, SenderPool};
use grammers_client::{Client, SignInError};
use grammers_session::updates::UpdatesLike;
use serde::Serialize;
use tokio::sync::{Mutex, Semaphore, mpsc};
use tokio::task::JoinHandle;

use crate::config::{self, ApiKeys};
use crate::proxy::{self, ProxyConfig};
use crate::error::UiError;
use crate::vault;
use crate::store::{self, Db, session::SqliteSession};
use crate::updates::{self, UiSink};

#[path = "chat_password.rs"]
mod chat_password;
#[path = "drafts.rs"]
mod drafts;
#[path = "space.rs"]
pub mod space;

const DB_FILE: &str = "oxigram.db";
const LOCK_FILE: &str = "oxigram.lock";
/// Thumbnails and avatars are small; a few at a time keeps scrolling smooth
/// without tripping flood limits.
const PARALLEL_DOWNLOADS: usize = 4;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Me {
    pub id: i64,
    pub name: String,
    pub username: Option<String>,
    pub phone: Option<String>,
    /// Profile photo ID, as a string: it does not fit a JavaScript number.
    pub photo_id: Option<String>,
}

/// Which screen the frontend should show.
#[derive(Clone, Serialize)]
#[serde(tag = "stage", rename_all = "camelCase")]
pub enum UiState {
    /// A passcode is set and not entered yet: nothing is decrypted, nothing
    /// connects.
    Locked,
    NeedKeys,
    NeedPhone,
    /// The code went out; how (app, SMS, call…) and whether it can be sent
    /// another way.
    NeedCode { sent: crate::login::CodeSent },
    /// Signing in by QR code: the code as path commands in a size×size box.
    NeedQr { path: String, size: i32 },
    NeedPassword { hint: Option<String> },
    Ready { me: Me },
}

enum Login {
    Idle,
    CodeSent { hash: String, sent: crate::login::CodeSent },
    /// Showing a QR code for this tg://login link.
    Qr { url: String },
    PasswordNeeded(PasswordToken),
}

struct Connection {
    client: Client,
    session: Arc<SqliteSession>,
    db: Db,
    pool_task: JoinHandle<()>,
    /// The only receiving end of the pool's update channel; handed to the
    /// update task once the account is authorized.
    updates: Option<mpsc::Receiver<UpdatesLike>>,
    update_task: Option<JoinHandle<()>>,
    me: Option<Me>,
}

struct Inner {
    keys: Option<ApiKeys>,
    connection: Option<Connection>,
    login: Login,
}

/// What the chat commands need; cheap to clone out of the lock so network
/// calls never hold it.
pub struct Handles {
    pub(crate) owner: i64,
    pub client: Client,
    pub session: Arc<SqliteSession>,
    pub db: Db,
}

/// Where the paged dialog list currently stands.
pub struct DialogCursor {
    pub iter: DialogIter,
    pub loaded: usize,
}

pub struct Telegram {
    config_dir: PathBuf,
    data_dir: PathBuf,
    inner: Mutex<Inner>,
    /// Separate from `inner` so paging dialogs does not block other commands.
    pub dialog_cursor: Mutex<Option<DialogCursor>>,
    /// Downloaded thumbnails and avatars.
    pub cache_dir: PathBuf,
    pub downloads: Semaphore,
    /// Where live events for the window go.
    pub ui: Arc<UiSink>,
    /// Files uploaded for an album and not sent yet, by their upload token.
    pub uploads: std::sync::Mutex<std::collections::HashMap<String, grammers_client::media::Uploaded>>,
    /// Held while the session is open, so the Tauri and the native build
    /// never use one authorization key from two processes at once.
    instance_lock: std::sync::Mutex<Option<std::fs::File>>,
    /// The proxy new connections go through.
    proxy: std::sync::Mutex<ProxyConfig>,
    /// The passcode's key while unlocked (`None` without a passcode, or locked).
    key: std::sync::Mutex<Option<Arc<vault::Key>>>,
    locked: std::sync::atomic::AtomicBool,
    /// Wrong passcodes in a row, and when the last one was entered.
    failures: std::sync::Mutex<(u32, Option<std::time::Instant>)>,
    space: std::sync::Mutex<space::Session>,
    chat_gate: std::sync::Mutex<chat_password::Gate>,
}

const KEYS_SEALED: &str = "keys.enc";
/// How long sign-out waits for auth.logOut.
const LOGOUT_WAIT: Duration = Duration::from_secs(2);

/// Marks how long a scope took (OXIGRAM_TIMING).
struct Timed(&'static str, std::time::Instant);

impl Drop for Timed {
    fn drop(&mut self) {
        crate::timing::mark(self.0, self.1);
    }
}
/// The 0.3.1 development format sealed the whole database; read once and
/// converted to sealed fields.
const DB_SEALED: &str = "oxigram.db.enc";

impl Telegram {
    pub fn new(config_dir: PathBuf, data_dir: PathBuf, cache_dir: PathBuf) -> Self {
        let passcode = vault::path(&config_dir).try_exists().unwrap_or(true);
        // With a passcode the keys are sealed and read only after unlocking.
        let keys = if passcode { None } else { config::load_keys(&config_dir) };
        if passcode {
            // Full files (videos, originals) are kept readable for the
            // players: left by a crash, they go before anything.
            let _ = std::fs::remove_dir_all(cache_dir.join("files"));
        }
        let proxy = if passcode { ProxyConfig::blocked() } else { proxy::load(&config_dir, None).unwrap_or_default() };
        Self {
            key: std::sync::Mutex::new(None),
            locked: std::sync::atomic::AtomicBool::new(passcode),
            failures: std::sync::Mutex::new((0, None)),
            space: Default::default(),
            chat_gate: Default::default(),
            config_dir,
            data_dir,
            inner: Mutex::new(Inner {
                keys,
                connection: None,
                login: Login::Idle,
            }),
            dialog_cursor: Mutex::new(None),
            cache_dir,
            downloads: Semaphore::new(PARALLEL_DOWNLOADS),
            ui: Arc::new(UiSink::default()),
            uploads: Default::default(),
            instance_lock: std::sync::Mutex::new(None),
            proxy: std::sync::Mutex::new(proxy),
        }
    }

    /// The saved proxy settings.
    pub fn proxy(&self) -> ProxyConfig {
        let route = self.proxy.lock().unwrap_or_else(|e| e.into_inner());
        if self.is_locked() { ProxyConfig::blocked() } else { route.clone() }
    }

    /// Saves the proxy and reconnects through it on the next request.
    pub async fn set_proxy(&self, config: ProxyConfig) -> Result<(), UiError> {
        config.validate()?;
        let mut inner = self.inner.lock().await;
        if self.is_locked() {
            return Err(UiError::new("LOCKED", "enter the passcode first"));
        }
        let key = self.key();
        if key.is_none() && vault::path(&self.config_dir).try_exists()? {
            return Err(UiError::new("LOCKED", "enter the passcode first"));
        }
        // Stop the direct media worker before committing a new route.
        self.disconnect(&mut inner).await;
        let mut route = self.proxy.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(error) = proxy::save(&self.config_dir, &config, key.as_deref()) {
            if config.enabled && !route.enabled { *route = ProxyConfig::blocked(); }
            return Err(error.into());
        }
        *route = config;
        Ok(())
    }

    pub async fn state(&self) -> Result<UiState, UiError> {
        let mut inner = self.inner.lock().await;
        self.current(&mut inner).await
    }

    /// Handles for an authorized account, or an error if nobody is signed in.
    pub async fn handles(&self) -> Result<Handles, UiError> {
        let mut inner = self.inner.lock().await;
        let connection = self.connect(&mut inner)?;
        let me = connection.me.as_ref().ok_or_else(|| UiError::new("NOT_AUTHORIZED", "not signed in"))?;
        Ok(Handles {
            owner: me.id,
            client: connection.client.clone(),
            session: Arc::clone(&connection.session),
            db: Arc::clone(&connection.db),
        })
    }

    pub async fn save_keys(&self, api_id: i32, api_hash: &str) -> Result<UiState, UiError> {
        let keys = ApiKeys::parse(api_id, api_hash)
            .ok_or_else(|| UiError::new("KEYS_INVALID", "malformed api_id or api_hash"))?;

        let mut inner = self.inner.lock().await;
        if inner.keys.as_ref() == Some(&keys) {
            return self.current(&mut inner).await;
        }

        self.require_no_chat_passwords()?;
        // Authorization keys are bound to the api_id they were created with.
        self.forget_account(&mut inner).await?;
        // Telegram only validates the keys when a login code is requested
        // (API_ID_INVALID), so nothing more can be checked at this point.
        self.store_keys(&keys)?;
        inner.keys = Some(keys);
        self.current(&mut inner).await
    }

    pub async fn clear_keys(&self) -> Result<UiState, UiError> {
        let mut inner = self.inner.lock().await;
        self.require_no_chat_passwords()?;
        self.forget_account(&mut inner).await?;
        config::clear_keys(&self.config_dir)?;
        vault::shred(&self.config_dir.join(KEYS_SEALED));
        inner.keys = None;
        Ok(UiState::NeedKeys)
    }

    pub async fn request_code(&self, phone: &str) -> Result<UiState, UiError> {
        let phone: String = phone
            .chars()
            .filter(|c| c.is_ascii_digit() || *c == '+')
            .collect();
        if phone.trim_start_matches('+').len() < 5 {
            return Err(UiError::new("PHONE_NUMBER_INVALID", "phone number too short"));
        }

        let mut inner = self.inner.lock().await;
        let (api_id, api_hash) = match &inner.keys {
            Some(keys) => (keys.api_id, keys.api_hash.clone()),
            None => return Ok(UiState::NeedKeys),
        };
        let connection = self.connect(&mut inner)?;
        let (client, session) = (connection.client.clone(), Arc::clone(&connection.session));
        let (hash, sent) = crate::login::send_code(&client, &session, &phone, api_id, &api_hash).await?;
        inner.login = Login::CodeSent { hash, sent: sent.clone() };
        Ok(UiState::NeedCode { sent })
    }

    /// "Send the code another way" (auth.resendCode).
    pub async fn resend_code(&self) -> Result<UiState, UiError> {
        let mut inner = self.inner.lock().await;
        let Login::CodeSent { hash, sent } = &inner.login else {
            return Err(wrong_stage());
        };
        let (hash, phone) = (hash.clone(), sent.phone.clone());
        let client = self.connect(&mut inner)?.client.clone();
        let (hash, sent) = crate::login::resend_code(&client, &phone, &hash).await?;
        inner.login = Login::CodeSent { hash, sent: sent.clone() };
        Ok(UiState::NeedCode { sent })
    }

    /// Signing in by QR code: asked again every few seconds while the code
    /// is on screen; the code (new when the token changed), or the next step
    /// once it was scanned.
    pub async fn qr_login(&self) -> Result<UiState, UiError> {
        let mut inner = self.inner.lock().await;
        let (api_id, api_hash) = match &inner.keys {
            Some(keys) => (keys.api_id, keys.api_hash.clone()),
            None => return Ok(UiState::NeedKeys),
        };
        if matches!(inner.login, Login::PasswordNeeded(_)) {
            return self.current(&mut inner).await;
        }
        let connection = self.connect(&mut inner)?;
        let (client, session) = (connection.client.clone(), Arc::clone(&connection.session));
        let asked = std::time::Instant::now();
        let qr = crate::login::qr(&client, &session, api_id, &api_hash).await;
        crate::timing::mark("qr: auth.exportLoginToken", asked);
        match qr? {
            crate::login::Qr::Show { url, .. } => {
                inner.login = Login::Qr { url };
                self.current(&mut inner).await
            }
            crate::login::Qr::Done(crate::login::Signed::In) => {
                inner.login = Login::Idle;
                self.current(&mut inner).await
            }
            crate::login::Qr::Done(crate::login::Signed::Password(token)) => {
                let hint = token.hint().map(str::to_owned);
                inner.login = Login::PasswordNeeded(token);
                Ok(UiState::NeedPassword { hint })
            }
        }
    }

    pub async fn submit_code(&self, code: &str) -> Result<UiState, UiError> {
        let mut inner = self.inner.lock().await;
        let Login::CodeSent { hash, sent } = std::mem::replace(&mut inner.login, Login::Idle) else {
            return Err(wrong_stage());
        };
        let connection = self.connect(&mut inner)?;
        let (client, session) = (connection.client.clone(), Arc::clone(&connection.session));

        match crate::login::sign_in(&client, &session, &sent.phone, &hash, code.trim()).await {
            Ok(crate::login::Signed::In) => self.current(&mut inner).await,
            Ok(crate::login::Signed::Password(password_token)) => {
                let hint = password_token.hint().map(str::to_owned);
                inner.login = Login::PasswordNeeded(password_token);
                Ok(UiState::NeedPassword { hint })
            }
            Err(err) => {
                // An expired code cannot be retried; anything else can.
                if err.code != "PHONE_CODE_EXPIRED" {
                    inner.login = Login::CodeSent { hash, sent };
                }
                Err(err)
            }
        }
    }

    pub async fn submit_password(&self, password: &str) -> Result<UiState, UiError> {
        let mut inner = self.inner.lock().await;
        let Login::PasswordNeeded(token) = std::mem::replace(&mut inner.login, Login::Idle) else {
            return Err(wrong_stage());
        };
        let client = self.connect(&mut inner)?.client.clone();

        match client.check_password(token, password).await {
            Ok(_) => self.current(&mut inner).await,
            Err(SignInError::InvalidPassword(token)) => {
                inner.login = Login::PasswordNeeded(token);
                Err(UiError::new("PASSWORD_INVALID", "invalid password"))
            }
            // The token is consumed by the attempt, so the login starts over.
            Err(err) => Err(err.into()),
        }
    }

    pub async fn back_to_phone(&self) -> Result<UiState, UiError> {
        let mut inner = self.inner.lock().await;
        inner.login = Login::Idle;
        self.current(&mut inner).await
    }

    pub async fn sign_out(&self) -> Result<UiState, UiError> {
        let started = std::time::Instant::now();
        let mut inner = self.inner.lock().await;
        if let Some(connection) = &inner.connection {
            // Telegram is asked to end the session, briefly: the account is
            // forgotten here whether it answers or not (the window already
            // shows the sign-in).
            let _ = tokio::time::timeout(LOGOUT_WAIT, connection.client.sign_out()).await;
        }
        crate::timing::mark("sign-out: auth.logOut", started);
        self.forget_account(&mut inner).await?;
        self.drop_passcode()?;
        crate::timing::mark("sign-out: total", started);
        // No new connection here: the next sign-in step opens it.
        Ok(if inner.keys.is_some() { UiState::NeedPhone } else { UiState::NeedKeys })
    }

    /// Forgets the account here only (the session was ended elsewhere).
    pub async fn forget_local_account(&self) -> Result<UiState, UiError> {
        let mut inner = self.inner.lock().await;
        self.forget_account(&mut inner).await?;
        self.drop_passcode()?;
        self.current(&mut inner).await
    }

    fn convert_proxy(&self, key: Option<&vault::Key>) -> Result<(), UiError> {
        let route = self.proxy.lock().unwrap_or_else(|e| e.into_inner());
        route.validate()?;
        if *route != ProxyConfig::default() || proxy::present(&self.config_dir)? {
            proxy::save(&self.config_dir, &route, key)?;
        }
        Ok(())
    }

    /// After a sign-out the passcode goes with the account's data; the API
    /// keys stay (as a plain file again).
    fn drop_passcode(&self) -> Result<(), UiError> {
        vault::shred(&self.config_dir.join(drafts::FILE));
        if !self.passcode_on() {
            return Ok(());
        }
        if let Some(key) = self.key()
            && let Some(keys) = self.sealed_keys(&key)?
        {
            config::save_keys(&self.config_dir, &keys)?;
        }
        self.convert_proxy(None)?;
        for path in [vault::path(&self.config_dir), self.config_dir.join(KEYS_SEALED), self.data_dir.join(DB_SEALED)] {
            vault::shred(&path);
        }
        self.set_key(None);
        Ok(())
    }

    /// Resolves the screen to show, connecting and asking Telegram whether
    /// the stored session is still authorized when needed.
    async fn current(&self, inner: &mut Inner) -> Result<UiState, UiError> {
        if self.is_locked() {
            return Ok(UiState::Locked);
        }
        if inner.keys.is_none() {
            return Ok(UiState::NeedKeys);
        }
        match &inner.login {
            Login::CodeSent { sent, .. } => {
                return Ok(UiState::NeedCode { sent: sent.clone() });
            }
            Login::Qr { url } => {
                let (path, size) = crate::login::qr_path(url).unwrap_or_default();
                return Ok(UiState::NeedQr { path, size });
            }
            Login::PasswordNeeded(token) => {
                return Ok(UiState::NeedPassword {
                    hint: token.hint().map(str::to_owned),
                });
            }
            Login::Idle => {}
        }

        let connection = self.connect(inner)?;
        if let Some(me) = &connection.me {
            return Ok(UiState::Ready { me: me.clone() });
        }
        let asked = std::time::Instant::now();
        let authorized = connection.client.is_authorized().await?;
        crate::timing::mark("connect: updates.getState (is_authorized)", asked);
        if !authorized {
            return Ok(UiState::NeedPhone);
        }
        let user = connection.client.get_me().await?;
        let me = Me {
            id: user.id().bare_id().unwrap_or_default(),
            name: user.full_name(),
            username: user.username().map(str::to_owned),
            phone: user.phone().map(str::to_owned),
            photo_id: user.photo().map(|photo| photo.photo_id.to_string()),
        };
        connection.me = Some(me.clone());
        if let Some(receiver) = connection.updates.take() {
            connection.update_task = Some(tokio::spawn(updates::run(
                connection.client.clone(),
                #[cfg(any(windows, all(target_os = "macos", target_arch = "aarch64")))]
                me.id,
                #[cfg(any(windows, all(target_os = "macos", target_arch = "aarch64")))]
                self.proxy().allows_calls(),
                receiver,
                Arc::clone(&connection.db),
                Arc::clone(&self.ui),
            )));
        }
        Ok(UiState::Ready { me })
    }

    /// Returns the live connection, creating it on first use. Sockets are
    /// opened lazily by the pool, so this does not touch the network.
    fn connect<'a>(&self, inner: &'a mut Inner) -> Result<&'a mut Connection, UiError> {
        // Locked: nothing is opened (and no readable database is created).
        if self.is_locked() {
            return Err(UiError::new("LOCKED", "enter the passcode first"));
        }
        let keys = inner
            .keys
            .as_ref()
            .ok_or_else(|| UiError::new("KEYS_MISSING", "API keys are not set"))?;

        if inner.connection.is_none() {
            let (db, session) = self.open_session()?;
            let session = Arc::new(session);
            let mut params = ConnectionParams {
                app_version: env!("CARGO_PKG_VERSION").to_owned(),
                // The default policy sleeps through flood waits of up to a
                // minute, which would look like a frozen button. Wait only for
                // short ones and report the rest to the user.
                retry_policy: Box::new(AutoSleep {
                    tries: NonZeroU32::new(2).unwrap_or(NonZeroU32::MIN),
                    threshold: Duration::from_secs(3),
                    io_errors_as_flood_of: Some(Duration::from_secs(1)),
                }),
                ..Default::default()
            };
            self.proxy().configure(&mut params, Arc::clone(&session))?;
            let SenderPool {
                runner,
                handle,
                updates,
            } = SenderPool::with_configuration(Arc::clone(&session), keys.api_id, params);

            inner.connection = Some(Connection {
                client: Client::new(handle),
                session,
                db,
                pool_task: tokio::spawn(runner.run()),
                updates: Some(updates),
                update_task: None,
                me: None,
            });
        }
        inner
            .connection
            .as_mut()
            .ok_or_else(|| UiError::internal("connection unavailable"))
    }

    fn open_session(&self) -> Result<(Db, SqliteSession), UiError> {
        let started = std::time::Instant::now();
        let _timing = Timed("connect: open the session", started);
        std::fs::create_dir_all(&self.data_dir)?;
        self.lock_instance()?;
        let db = store::open(self.data_dir.join(DB_FILE))?;
        if let Some(key) = self.key() {
            // A passcode: sensitive fields are sealed one by one.
            let conn = db.lock().map_err(|_| UiError::internal("database lock"))?;
            store::crypt::use_key(&conn, Some(key))?;
        }
        let session = SqliteSession::load(Arc::clone(&db)).map_err(UiError::internal)?;
        Ok((db, session))
    }

    /// Takes the per-account lock file, once per process.
    fn lock_instance(&self) -> Result<(), UiError> {
        let mut slot = self
            .instance_lock
            .lock()
            .map_err(|_| UiError::internal("instance lock is poisoned"))?;
        if slot.is_some() {
            return Ok(());
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.data_dir.join(LOCK_FILE))?;
        match file.try_lock() {
            Ok(()) => {
                *slot = Some(file);
                Ok(())
            }
            Err(std::fs::TryLockError::WouldBlock) => Err(UiError::new(
                "ALREADY_RUNNING",
                "Pitergram is already running with this account",
            )),
            Err(std::fs::TryLockError::Error(err)) => Err(err.into()),
        }
    }

    /// Stops the network task and returns the session it was using.
    async fn disconnect(&self, inner: &mut Inner) -> Option<Arc<SqliteSession>> {
        self.lock_chats();
        inner.login = Login::Idle;
        *self.dialog_cursor.lock().await = None;
        let connection = inner.connection.take()?;
        if let Some(task) = connection.update_task {
            task.abort();
            let _ = task.await;
            #[cfg(any(windows, all(target_os = "macos", target_arch = "aarch64")))]
            self.ui.reset_calls();
        }
        connection.client.disconnect();
        connection.pool_task.abort();
        // Wait until the runner has really stopped using the session.
        let _ = connection.pool_task.await;
        Some(connection.session)
    }

    /// Drops the connection and erases everything tied to the account.
    async fn forget_account(&self, inner: &mut Inner) -> Result<(), UiError> {
        if self.is_locked() {
            return Err(UiError::new("LOCKED", "Enter the main passcode first"));
        }
        self.space_purge()?;
        let session = match self.disconnect(inner).await {
            Some(session) => session,
            None => Arc::new(self.open_session()?.1),
        };
        session.wipe().map_err(UiError::internal)?;
        inner.login = Login::Idle;
        // Cached pictures belong to the account too. Thousands of files take
        // long to delete (antivirus), so the folder is moved aside at once
        // and deleted in the background; a file in use is left for later.
        self.discard_cache();
        Ok(())
    }

    /// Moves the media cache aside (instant) and deletes it on a thread.
    fn discard_cache(&self) {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let aside = self.cache_dir.with_file_name(format!("media-old-{stamp}"));
        let target = if std::fs::rename(&self.cache_dir, &aside).is_ok() { aside } else { self.cache_dir.clone() };
        std::thread::spawn(move || {
            let _ = std::fs::remove_dir_all(&target);
        });
    }
}

// ---- The local passcode ------------------------------------------------------

fn vault_error(err: vault::VaultError) -> UiError {
    match err {
        vault::VaultError::WrongPasscode => UiError::new("PASSCODE_WRONG", "wrong passcode"),
        vault::VaultError::Damaged => UiError::new("PASSCODE_DAMAGED", "the encrypted data cannot be read"),
        vault::VaultError::Io(message) => UiError::new("STORAGE", message),
    }
}

/// Seconds to wait after `failures` wrong passcodes in a row: none for the
/// first three, then 1, 2, 4… up to 60.
pub fn passcode_delay(failures: u32) -> u64 {
    if failures < 3 { 0 } else { (1u64 << (failures - 3).min(6)).min(60) }
}

impl Telegram {
    pub fn passcode_on(&self) -> bool {
        vault::path(&self.config_dir).is_file()
    }

    pub fn is_locked(&self) -> bool {
        self.locked.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn key(&self) -> Option<Arc<vault::Key>> {
        self.key.lock().ok().and_then(|k| k.clone())
    }

    fn set_key(&self, key: Option<vault::Key>) {
        let key = key.map(Arc::new);
        vault::set_media_key(key.clone());
        if let Ok(mut slot) = self.key.lock() {
            *slot = key;
        }
    }

    /// The API keys: sealed with a passcode, plain without.
    fn store_keys(&self, keys: &ApiKeys) -> Result<(), UiError> {
        match self.key() {
            Some(key) => {
                std::fs::create_dir_all(&self.config_dir)?;
                let raw = serde_json::to_vec(keys).map_err(UiError::internal)?;
                vault::write_sealed(&self.config_dir.join(KEYS_SEALED), &key, &raw)?;
            }
            None => config::save_keys(&self.config_dir, keys)?,
        }
        Ok(())
    }

    fn sealed_keys(&self, key: &vault::Key) -> Result<Option<ApiKeys>, UiError> {
        let raw = vault::read_sealed(&self.config_dir.join(KEYS_SEALED), key).map_err(vault_error)?;
        raw.map(|raw| serde_json::from_slice(&raw).map_err(|_| vault_error(vault::VaultError::Damaged))).transpose()
    }

    /// Opens the database file with `key` installed for enc() / dec().
    fn open_with(&self, key: Option<Arc<vault::Key>>) -> Result<Db, UiError> {
        std::fs::create_dir_all(&self.data_dir)?;
        let db = store::open(self.data_dir.join(DB_FILE))?;
        {
            let conn = db.lock().map_err(|_| UiError::internal("database lock"))?;
            store::crypt::use_key(&conn, key)?;
        }
        Ok(db)
    }

    /// Seals (`true`) or opens (`false`) the sensitive fields of the file.
    fn convert_db(&self, key: Arc<vault::Key>, seal: bool) -> Result<(), UiError> {
        // Don't let the cache's rebuild-on-open path replace an unreadable database.
        let path = self.data_dir.join(DB_FILE);
        let probe = rusqlite::Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        if probe.query_row("PRAGMA quick_check", [], |r| r.get::<_, String>(0))? != "ok" {
            return Err(vault_error(vault::VaultError::Damaged));
        }
        drop(probe);
        let db = self.open_with(Some(key))?;
        let mut conn = db.lock().map_err(|_| UiError::internal("database lock"))?;
        store::crypt::convert(&mut conn, seal)?;
        Ok(())
    }

    // Until lock.json is removed, either interrupted transition must finish sealed.
    fn finish_sealing(&self, key: &Arc<vault::Key>) -> Result<(), UiError> {
        self.convert_drafts(key, true)?;
        vault::convert_phrases(&self.config_dir, key, true)?;
        if self.data_dir.join(DB_FILE).try_exists()? {
            self.convert_db(Arc::clone(key), true)?;
        }
        let plain = self.config_dir.join("config.json");
        if plain.try_exists()? {
            if !self.config_dir.join(KEYS_SEALED).try_exists()? {
                return Err(vault_error(vault::VaultError::Damaged));
            }
            vault::shred(&plain);
            config::clear_keys(&self.config_dir)?;
        }
        self.clear_cache();
        std::fs::remove_file(self.config_dir.join("seal.pending"))?;
        Ok(())
    }

    /// Enters the passcode. Wrong ones in a row make the next try wait.
    /// Then `state` connects.
    pub async fn unlock(&self, passcode: &str) -> Result<(), UiError> {
        let mut inner = self.inner.lock().await;
        let epoch = self.space_reset();
        let Some(file) = vault::load(&self.config_dir) else {
            if self.is_locked() || self.key().is_some() || vault::path(&self.config_dir).try_exists()? {
                return Err(vault_error(vault::VaultError::Damaged));
            }
            return Ok(());
        };
        if let Ok(failures) = self.failures.lock()
            && let (count, Some(at)) = *failures
        {
            let wait = passcode_delay(count);
            let passed = at.elapsed().as_secs();
            if passed < wait {
                let mut err = UiError::new("PASSCODE_WAIT", "too many wrong passcodes");
                err.wait_seconds = Some((wait - passed) as u32);
                return Err(err);
            }
        }
        let attempt = passcode.to_owned();
        let result = tokio::task::spawn_blocking(move || vault::unlock(&file, &attempt))
            .await
            .map_err(UiError::internal)?;
        let key = match result {
            Ok(key) => key,
            Err(err) => {
                if err == vault::VaultError::WrongPasscode
                    && let Ok(mut failures) = self.failures.lock()
                {
                    *failures = (failures.0.saturating_add(1), Some(std::time::Instant::now()));
                    if self.is_locked() {
                        self.space_attempt(epoch, passcode);
                    }
                }
                return Err(vault_error(err));
            }
        };
        if let Ok(mut failures) = self.failures.lock() {
            *failures = (0, None);
        }
        let keys = self.sealed_keys(&key)?;
        let key = Arc::new(key);
        let route = proxy::load(&self.config_dir, Some(&key)).unwrap_or_default();
        if inner.connection.is_some() && route != self.proxy() {
            self.disconnect(&mut inner).await;
        }
        // A database sealed whole (0.3.1 development builds): back to a file
        // with sealed fields.
        let whole = self.data_dir.join(DB_SEALED);
        if let Some(image) = vault::read_sealed(&whole, &key).map_err(vault_error)? {
            store::write_file(image, &self.data_dir.join(DB_FILE))?;
            self.convert_db(Arc::clone(&key), true)?;
            std::fs::remove_file(whole)?;
        }
        if self.config_dir.join("seal.pending").try_exists()? {
            std::fs::create_dir_all(&self.data_dir)?;
            self.lock_instance()?;
            self.finish_sealing(&key)?;
        } else if self.data_dir.join(DB_FILE).try_exists()? {
            self.lock_instance()?;
            let probe = rusqlite::Connection::open_with_flags(
                self.data_dir.join(DB_FILE), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )?;
            let migrated = probe.table_exists(None, "sealed_metadata_v1")?;
            drop(probe);
            if !migrated { self.convert_db(Arc::clone(&key), true)?; }
        }
        vault::set_media_key(Some(Arc::clone(&key)));
        if let Ok(mut slot) = self.key.lock() {
            *slot = Some(key);
        }
        *self.proxy.lock().unwrap_or_else(|e| e.into_inner()) = route;
        self.locked.store(false, std::sync::atomic::Ordering::SeqCst);
        inner.keys = keys;
        Ok(())
    }

    /// Locks: seals the database, drops the connection, the keys and the
    /// key, and removes downloaded media.
    pub async fn lock(&self) -> Result<UiState, UiError> {
        let mut inner = self.inner.lock().await;
        self.space_close();
        if !self.passcode_on() && self.key().is_none() {
            return self.current(&mut inner).await;
        }
        self.disconnect(&mut inner).await;
        self.lock_disconnected(&mut inner);
        Ok(UiState::Locked)
    }

    fn lock_disconnected(&self, inner: &mut Inner) {
        inner.keys = None;
        self.set_key(None);
        *self.proxy.lock().unwrap_or_else(|e| e.into_inner()) = ProxyConfig::blocked();
        self.locked.store(true, std::sync::atomic::Ordering::SeqCst);
        // Pictures are sealed and stay; full files are readable and go.
        let _ = std::fs::remove_dir_all(self.cache_dir.join("files"));
    }

    /// Turns the passcode on: seals the database and the API keys, then
    /// removes their readable files and the downloaded media.
    pub async fn enable_passcode(&self, passcode: &str) -> Result<(), UiError> {
        let mut inner = self.inner.lock().await;
        if self.is_locked() { return Err(UiError::new("LOCKED", "Enter the main passcode first")); }
        if self.key().is_some() || vault::path(&self.config_dir).try_exists()? {
            return Err(UiError::new("PASSCODE_SET", "a passcode is already set"));
        }
        if !vault::valid_main_passcode(passcode) {
            return Err(UiError::new("PASSCODE_SHORT", "at least 12 non-whitespace characters"));
        }
        if inner.keys.is_none() && self.config_dir.join("config.json").try_exists()? {
            return Err(vault_error(vault::VaultError::Damaged));
        }
        let passcode = passcode.to_owned();
        let key = vault::Key::random();
        let (file, key) = tokio::task::spawn_blocking(move || {
            vault::wrap_main(&passcode, &key).map(|file| (file, key))
        })
            .await
            .map_err(UiError::internal)?
            .map_err(vault_error)?;
        self.space_before_passcode()?;
        self.load_drafts()?;
        self.disconnect(&mut inner).await;
        std::fs::create_dir_all(&self.config_dir)?;
        let key = Arc::new(key);
        if let Some(keys) = &inner.keys {
            let raw = serde_json::to_vec(keys).map_err(UiError::internal)?;
            vault::write_sealed(&self.config_dir.join(KEYS_SEALED), &key, &raw)?;
        } else if self.config_dir.join(KEYS_SEALED).try_exists()? {
            std::fs::remove_file(self.config_dir.join(KEYS_SEALED))?;
        }
        self.proxy().validate()?;
        vault::write_atomic(&self.config_dir.join("seal.pending"), &[])?;
        vault::save(&self.config_dir, &file)?;
        let result = (|| {
            self.convert_proxy(Some(&key))?;
            self.finish_sealing(&key)
        })();
        if let Err(error) = result {
            self.lock_disconnected(&mut inner);
            return Err(error);
        }
        vault::set_media_key(Some(Arc::clone(&key)));
        if let Ok(mut slot) = self.key.lock() {
            *slot = Some(key);
        }
        Ok(())
    }

    /// Checks a passcode without changing anything.
    async fn verify(&self, passcode: &str) -> Result<vault::Key, UiError> {
        let file = vault::load(&self.config_dir).ok_or_else(|| UiError::new("PASSCODE_NONE", "no passcode is set"))?;
        let active = self.key().ok_or_else(|| UiError::new("LOCKED", "Enter the main passcode first"))?;
        file.check_payload(&active).map_err(|_| vault_error(vault::VaultError::Damaged))?;
        let passcode = passcode.to_owned();
        tokio::task::spawn_blocking(move || vault::unlock(&file, &passcode))
            .await
            .map_err(UiError::internal)?
            .map_err(vault_error)
    }

    /// Turns the passcode off: the database and the keys become plain files again.
    pub async fn disable_passcode(&self, passcode: &str) -> Result<(), UiError> {
        let mut inner = self.inner.lock().await;
        if self.is_locked() { return Err(UiError::new("LOCKED", "Enter the main passcode first")); }
        let key = self.verify(passcode).await?;
        self.require_no_chat_passwords()?;
        self.space_before_passcode()?;
        self.load_drafts()?;
        let keys = self.sealed_keys(&key)?;
        if keys != inner.keys { return Err(vault_error(vault::VaultError::Damaged)); }
        self.proxy().validate()?;
        self.disconnect(&mut inner).await;
        let key = Arc::new(key);
        let pending = self.config_dir.join("seal.pending");
        vault::write_atomic(&pending, &[])?;
        // Block concurrent draft saves until the key and lock file agree again.
        self.locked.store(true, std::sync::atomic::Ordering::SeqCst);
        let result = (|| -> Result<(), UiError> {
            if let Some(keys) = keys {
                config::save_keys(&self.config_dir, &keys)?;
                std::fs::OpenOptions::new().write(true).open(self.config_dir.join("config.json"))?.sync_all()?;
            }
            if self.data_dir.join(DB_FILE).try_exists()? {
                self.convert_db(Arc::clone(&key), false)?;
            }
            self.convert_drafts(&key, false)?;
            vault::convert_phrases(&self.config_dir, &key, false)?;
            self.convert_proxy(None)?;
            std::fs::remove_file(vault::path(&self.config_dir))?;
            Ok(())
        })();
        if let Err(error) = result {
            // Keep the marker until the proxy is back under seal as well.
            let restored = self.convert_proxy(Some(&key));
            self.lock_disconnected(&mut inner);
            if restored.is_ok() {
                let _ = self.finish_sealing(&key);
            }
            return Err(error);
        }
        let _ = std::fs::remove_file(pending);
        vault::shred(&self.data_dir.join(DB_SEALED));
        vault::shred(&self.config_dir.join(KEYS_SEALED));
        self.set_key(None);
        self.locked.store(false, std::sync::atomic::Ordering::SeqCst);
        // Sealed pictures would no longer open.
        self.clear_cache();
        Ok(())
    }

    /// Only lock.json changes. Existing ciphertext and live handles keep their data key.
    pub async fn change_passcode(&self, old: &str, new: &str) -> Result<(), UiError> {
        let _inner = self.inner.lock().await;
        if self.is_locked() { return Err(UiError::new("LOCKED", "Enter the main passcode first")); }
        if !vault::valid_main_passcode(new) {
            return Err(UiError::new("PASSCODE_SHORT", "at least 12 non-whitespace characters"));
        }
        let key = self.verify(old).await?;
        // Keep the distinct-code guards: a secondary code must never become a main login.
        self.require_no_chat_passwords()?;
        self.space_before_passcode()?;
        let new = new.to_owned();
        let file = tokio::task::spawn_blocking(move || vault::wrap_main(&new, &key))
            .await
            .map_err(UiError::internal)?
            .map_err(vault_error)?;
        vault::save(&self.config_dir, &file)?;
        Ok(())
    }

    /// "Забыли код?": the encrypted data cannot be opened, so it is deleted
    /// (the account is signed out locally; its session stays listed in
    /// Telegram's active sessions until ended from another device).
    pub async fn forget_passcode(&self) -> Result<UiState, UiError> {
        let mut inner = self.inner.lock().await;
        self.space_purge()?;
        // The forgotten key cannot recover a route. Require an explicit replacement.
        let route = if proxy::present(&self.config_dir)? {
            proxy::save(&self.config_dir, &ProxyConfig::blocked(), None)?;
            ProxyConfig::blocked()
        } else { ProxyConfig::default() };
        *self.proxy.lock().unwrap_or_else(|e| e.into_inner()) = route;
        self.set_key(None);
        vault::set_media_key(None);
        self.disconnect(&mut inner).await;
        inner.keys = None;
        for path in [
            vault::path(&self.config_dir),
            self.config_dir.join(KEYS_SEALED),
            self.data_dir.join(DB_SEALED),
            self.data_dir.join(DB_FILE),
            self.data_dir.join("oxigram.db-wal"),
            self.data_dir.join("oxigram.db-shm"),
            self.config_dir.join(drafts::FILE),
            self.config_dir.join("config.json"),
        ] {
            vault::shred(&path);
        }
        self.clear_cache();
        if let Ok(mut failures) = self.failures.lock() {
            *failures = (0, None);
        }
        self.locked.store(false, std::sync::atomic::Ordering::SeqCst);
        Ok(UiState::NeedKeys)
    }
}

impl Telegram {
    /// Bytes of downloaded pictures, avatars and media kept on disk.
    pub fn cache_size(&self) -> u64 {
        fn walk(dir: &std::path::Path) -> u64 {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return 0;
            };
            entries
                .filter_map(Result::ok)
                .map(|entry| match entry.metadata() {
                    Ok(meta) if meta.is_dir() => walk(&entry.path()),
                    Ok(meta) => meta.len(),
                    Err(_) => 0,
                })
                .sum()
        }
        walk(&self.cache_dir)
    }

    /// Deletes downloaded media; it is fetched again when needed. Files in
    /// use (a video playing right now) are skipped.
    pub fn clear_cache(&self) {
        fn walk(dir: &std::path::Path) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.filter_map(Result::ok) {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path);
                    let _ = std::fs::remove_dir(&path);
                } else {
                    let _ = std::fs::remove_file(&path);
                }
            }
        }
        walk(&self.cache_dir);
    }
}

/// Telegram no longer knows this session (signed out or ended elsewhere).
pub fn session_gone(code: &str) -> bool {
    matches!(
        code,
        "AUTH_KEY_UNREGISTERED" | "AUTH_KEY_INVALID" | "SESSION_REVOKED" | "SESSION_EXPIRED" | "USER_DEACTIVATED" | "NOT_AUTHORIZED"
    )
}

fn wrong_stage() -> UiError {
    UiError::new("WRONG_STAGE", "this login step is no longer pending")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dialog(title: &str) -> store::chats::DialogRow {
        store::chats::DialogRow {
            id: 42,
            kind: "user".into(),
            title: title.into(),
            last_text: "last words".into(),
            last_date: 0,
            last_outgoing: false,
            last_id: 0,
            unread: 0,
            pinned: false,
            archived: false,
            photo_id: None,
            read_outbox: 0,
            read_inbox: 0,
            unread_reactions: 0,
            mentioned: false,
            muted: false,
            contact: false,
            bot: false,
            presence: None,
            can_post: true,
        }
    }

    fn file_has(dir: &std::path::Path, needle: &[u8]) -> bool {
        ["oxigram.db", "oxigram.db-wal"].iter().any(|name| {
            std::fs::read(dir.join(name)).is_ok_and(|bytes| bytes.windows(needle.len()).any(|w| w == needle))
        })
    }

    #[tokio::test]
    async fn chat_password() {
        async fn sign_in(tg: &Telegram) {
            let mut inner = tg.inner.lock().await;
            inner.keys = ApiKeys::parse(1, "0123456789abcdef0123456789abcdef");
            tg.connect(&mut inner).unwrap().me = Some(Me {
                id: 7, name: String::new(), username: None, phone: None, photo_id: None,
            });
        }
        let _turn = vault::MEDIA_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("oxi-chat-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let tg = Telegram::new(dir.clone(), dir.clone(), dir.join("cache"));
        sign_in(&tg).await;
        assert!(tg.chat_passwords(7).await.unwrap().is_empty());
        assert_eq!(tg.set_chat_password(7, -3, "secret").await.unwrap_err().code, "PASSCODE_NONE");
        tg.enable_passcode("main-pass-1234").await.unwrap();
        sign_in(&tg).await;
        {
            let mut row = dialog("group");
            row.id = -3;
            let db = tg.handles().await.unwrap().db;
            store::chats::save_dialogs(&mut db.lock().unwrap(), 0, &[row]).unwrap();
        }
        let previews = || crate::chats::cached_dialogs(&tg);
        assert_eq!(previews().await.unwrap()[0].last_text, "last words");
        assert!(tg.set_chat_password(8, -3, "secret").await.is_err());
        assert!(tg.set_chat_password(7, 0, "secret").await.is_err());
        assert!(tg.set_chat_password(7, -3, "abc").await.is_err());
        let mut snapshot = tg.space_read(7).await.unwrap();
        snapshot.chats.push(crate::space::Chat { peer: -3, ..Default::default() });
        tg.space_write(snapshot).await.unwrap();
        assert_eq!(tg.set_chat_password(7, -3, "secret").await.unwrap_err().code, "SPACE_RESET_REQUIRED");
        let mut snapshot = tg.space_read(7).await.unwrap();
        snapshot.chats.clear();
        tg.space_write(snapshot).await.unwrap();
        assert!(tg.set_chat_password(7, -3, "main-pass-1234").await.is_err());
        tg.set_chat_password(7, -3, "secret").await.unwrap();
        assert_eq!(tg.chat_passwords(7).await.unwrap(), [-3]);
        assert!(previews().await.unwrap()[0].last_text.is_empty());
        let mut snapshot = tg.space_read(7).await.unwrap();
        snapshot.chats.push(crate::space::Chat { peer: -3, ..Default::default() });
        assert_eq!(tg.space_write(snapshot).await.unwrap_err().code, "CHAT_LOCKED");
        assert!(!std::fs::read_to_string(vault::path(&dir)).unwrap().contains("secret"));
        let original = vault::load(&dir).unwrap();
        let mut damaged = original.clone();
        damaged.passes = u32::MAX;
        assert!(matches!(vault::unlock(&damaged, "main-pass-1234"), Err(vault::VaultError::Damaged)));
        damaged = original.clone();
        damaged.check.pop();
        vault::save(&dir, &damaged).unwrap();
        assert_eq!(tg.chat_passwords(7).await.unwrap_err().code, "CHAT_PASSWORD_DAMAGED");
        assert!(tg.set_chat_password(7, -3, "another").await.is_err());
        assert!(previews().await.is_err());
        assert_eq!(vault::load(&dir).unwrap(), damaged);
        vault::save(&dir, &original).unwrap();
        assert_eq!(tg.set_chat_password(7, -3, "another").await.unwrap_err().code, "CHAT_PASSWORD_SET");
        assert_eq!(tg.disable_passcode("main-pass-1234").await.unwrap_err().code, "CHAT_PASSWORD_RESET_REQUIRED");
        assert_eq!(tg.change_passcode("main-pass-1234", "different-9876").await.unwrap_err().code, "CHAT_PASSWORD_RESET_REQUIRED");
        assert_eq!(tg.clear_keys().await.err().unwrap().code, "CHAT_PASSWORD_RESET_REQUIRED");
        let history = || crate::chats::cached_history(&tg, -3, None, 1);
        assert_eq!(history().await.unwrap_err().code, "CHAT_LOCKED");
        tg.unlock_chat(7, -3, "secret").await.unwrap();
        history().await.unwrap();
        assert!(crate::chats::space_history(&tg, 7, -3).await.is_err());
        assert!(tg.unlock_chat(7, -4, "secret").await.is_err());
        assert!(tg.unlock_chat(8, -3, "secret").await.is_err());
        tg.lock_chats();
        assert_eq!(history().await.unwrap_err().code, "CHAT_LOCKED");
        tg.unlock_chat(7, -3, "secret").await.unwrap();
        tg.lock().await.unwrap();
        assert!(tg.unlock_chat(7, -3, "secret").await.is_err());
        tg.unlock("main-pass-1234").await.unwrap();
        sign_in(&tg).await;
        assert_eq!(history().await.unwrap_err().code, "CHAT_LOCKED");
        for _ in 0..3 {
            assert_eq!(tg.remove_chat_password(7, -3, "wrong").await.unwrap_err().code, "PASSCODE_WRONG");
        }
        tg.lock_chats();
        assert_eq!(tg.unlock_chat(7, -3, "secret").await.unwrap_err().code, "PASSCODE_WAIT");
        tokio::time::sleep(Duration::from_secs(1)).await;
        tg.remove_chat_password(7, -3, "secret").await.unwrap();
        assert_eq!(vault::load(&dir).unwrap().version, 3);
        assert_eq!(previews().await.unwrap()[0].last_text, "last words");
        assert!(tg.chat_passwords(7).await.unwrap().is_empty());
        tg.lock().await.unwrap();
        drop(tg);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn space_local() {
        use crate::space::Chat;
        let dir = std::env::temp_dir().join(format!("oxi-space-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let tg = Telegram::new(dir.clone(), dir.clone(), dir.join("cache"));
        assert_eq!(tg.space_read(7).await.unwrap_err().code, "NOT_AUTHORIZED");
        {
            let mut inner = tg.inner.lock().await;
            inner.keys = ApiKeys::parse(1, "0123456789abcdef0123456789abcdef");
            tg.connect(&mut inner).unwrap().me = Some(Me {
                id: 7, name: String::new(), username: None, phone: None, photo_id: None,
            });
        }
        assert_eq!(tg.space_read(8).await.unwrap_err().code, "NOT_AUTHORIZED");
        let mut s = tg.space_read(7).await.unwrap();
        assert!(s.chats.is_empty());
        s.chats.push(Chat { peer: 3, title: "private-title".into(), ..Default::default() });
        tg.space_write(s.clone()).await.unwrap();
        assert_eq!(tg.space_write(s).await.unwrap_err().code, "SPACE_STALE");
        assert_eq!(tg.space_read(7).await.unwrap().chats[0].title, "private-title");
        assert_eq!(tg.space_code(7, "5678").await.unwrap_err().code, "PASSCODE_NONE");
        assert_eq!(tg.enable_passcode("main-pass-1234").await.unwrap_err().code, "SPACE_RESET_REQUIRED");
        let mut s = tg.space_read(7).await.unwrap();
        s.chats.clear();
        tg.space_write(s).await.unwrap();
        tg.enable_passcode("main-pass-1234").await.unwrap();
        {
            let mut inner = tg.inner.lock().await;
            tg.connect(&mut inner).unwrap().me = Some(Me {
                id: 7, name: String::new(), username: None, phone: None, photo_id: None,
            });
        }
        let mut s = tg.space_read(7).await.unwrap();
        s.chats.push(Chat {
            peer: 3, title: "private-title".into(),
            lines: vec![crate::space::Line { id: 42, ..Default::default() }], ..Default::default()
        });
        s.chats.push(Chat { peer: 5, ..Default::default() });
        tg.space_write(s).await.unwrap();
        assert!(!tg.space_has_code());
        assert_eq!(tg.space_read(7).await.unwrap().chats[0].title, "private-title");
        assert_eq!(tg.space_code(7,"main-pass-1234").await.unwrap_err().code,"SPACE_SAME");
        tg.space_code(7,"second-secret").await.unwrap();
        assert!(tg.space_has_code());
        let bytes = std::fs::read(dir.join("space.v1")).unwrap();
        for secret in ["private-title", "second-secret", "\"owner\":7"] {
            assert!(!bytes.windows(secret.len()).any(|w| w == secret.as_bytes()));
        }
        assert_eq!(tg.disable_passcode("main-pass-1234").await.unwrap_err().code, "SPACE_RESET_REQUIRED");
        assert_eq!(tg.change_passcode("main-pass-1234","different-5678").await.unwrap_err().code, "SPACE_RESET_REQUIRED");
        tg.lock().await.unwrap();
        drop(tg);
        let tg = Telegram::new(dir.clone(), dir.clone(), dir.join("cache"));
        assert!(tg.space_unlock("second-secret").await.is_err());
        for code in ["bad1", "bad2"] {
            assert_eq!(tg.unlock(code).await.unwrap_err().code, "PASSCODE_WRONG");
            assert!(tg.space_unlock("second-secret").await.is_err());
        }
        assert_eq!(tg.unlock("second-secret").await.unwrap_err().code, "PASSCODE_WRONG");
        let mut s = tg.space_unlock("second-secret").await.unwrap();
        // A valid second code must not erase previous wrong main-code guesses.
        assert_eq!(tg.failures.lock().unwrap().0, 2);
        assert!(tg.is_locked() && tg.key().is_none() && tg.inner.lock().await.keys.is_none());
        assert!(tg.handles().await.is_err());
        assert!(tg.clear_keys().await.is_err());
        assert!(tg.space_code(7, "").await.is_err());
        assert!(tg.space_read(8).await.is_err());
        let mut forged = s.clone();
        forged.chats[0].peer = 19;
        assert_eq!(tg.space_write(forged).await.unwrap_err().code, "NOT_AUTHORIZED");
        assert_eq!(s.chats.pop().unwrap().peer, 5);
        s.chats[0].paused = true;
        s.chats[0].hidden.push(42);
        s.chats[0].lines.clear();
        tg.space_write(s.clone()).await.unwrap();
        assert_eq!(tg.space_write(s).await.unwrap_err().code, "SPACE_STALE");
        let s = tg.space_read(7).await.unwrap();
        assert!(s.chats[0].paused);
        assert_eq!(s.chats[0].hidden, [42]);
        assert!(s.chats[0].lines.is_empty());
        tg.space_close();
        assert!(tg.space_read(7).await.is_err());
        assert!(tg.space_write(s).await.is_err());
        *tg.failures.lock().unwrap() = (0, None);
        for _ in 0..3 {
            assert_eq!(tg.unlock("bad").await.unwrap_err().code, "PASSCODE_WRONG");
            assert!(tg.space_unlock("bad").await.is_err());
        }
        // Debug Argon2 for the secondary attempt can outlast the first cooldown.
        assert_eq!(tg.failures.lock().unwrap().0, 3);
        tg.failures.lock().unwrap().1 = Some(std::time::Instant::now());
        assert_eq!(tg.unlock("second-secret").await.unwrap_err().code, "PASSCODE_WAIT");
        assert!(tg.space_unlock("second-secret").await.is_err());
        *tg.failures.lock().unwrap() = (0, None);
        tg.unlock("main-pass-1234").await.unwrap();
        {
            let mut inner = tg.inner.lock().await;
            tg.connect(&mut inner).unwrap().me = Some(Me {
                id: 7, name: String::new(), username: None, phone: None, photo_id: None,
            });
        }
        let path = dir.join("space.v1");
        let original = std::fs::read(&path).unwrap();
        let view = tg.space_read(7).await.unwrap();
        assert_eq!(view.chats.len(), 1);
        // Bypass local_edit with only the secondary credential and the public header.
        let end = original.iter().position(|b| *b == b'\n').unwrap() + 1;
        let slots: serde_json::Value = serde_json::from_slice(&original[..end]).unwrap();
        let (file, wrapped): (vault::VaultFile, Vec<u8>) = serde_json::from_value(slots["secondary"].clone()).unwrap();
        let ctx = format!("oxigram-space-v1:second:{}:0:", vault::load(&dir).unwrap().salt);
        let key = vault::unlock(&file, "second-secret").unwrap().unwrap_key(&wrapped, ctx.as_bytes()).unwrap();
        let mut forged = original[..end].to_vec();
        let mut raw = vault::open(&key, &original[end..]).unwrap();
        let mut body: serde_json::Value = serde_json::from_slice(&raw[end..]).unwrap();
        body[1]["chats"][0]["peer"] = 19.into();
        raw.truncate(end);
        serde_json::to_writer(&mut raw, &body).unwrap();
        forged.extend(vault::seal(&key, &raw));
        std::fs::write(&path, forged).unwrap();
        assert_eq!(tg.space_read(7).await.unwrap_err().code, "SPACE_DAMAGED");
        assert_eq!(tg.space_write(view).await.unwrap_err().code, "SPACE_DAMAGED");
        let mut bad = original.clone();
        *bad.last_mut().unwrap() ^= 1;
        std::fs::write(&path, &bad).unwrap();
        assert_eq!(tg.space_code(7, "").await.unwrap_err().code, "SPACE_DAMAGED");
        assert_eq!(std::fs::read(&path).unwrap(), bad);
        std::fs::write(&path, &original).unwrap();
        let mut synced = tg.space_read(7).await.unwrap();
        assert_eq!(synced.chats[0].hidden, [42]);
        synced.chats[0].title = "refreshed".into();
        tg.space_write(synced).await.unwrap();
        assert_eq!(tg.space_read(7).await.unwrap().chats[0].title, "refreshed");
        let synced_bytes = std::fs::read(&path).unwrap();
        std::fs::write(&path, original).unwrap();
        assert_eq!(tg.space_read(7).await.unwrap_err().code, "SPACE_DAMAGED");
        std::fs::write(&path, &synced_bytes).unwrap();
        let original = synced_bytes;
        let grant_path = dir.join("space-grant.v1");
        let old_grant = std::fs::read(&grant_path).unwrap();
        let mut forged = ring::digest::Context::new(&ring::digest::SHA256);
        forged.update(&original[..=original.iter().position(|b| *b == b'\n').unwrap()]);
        forged.update(&old_grant);
        let forged = forged.finish();
        tg.space_code(7, "replacement").await.unwrap();
        let rotated = std::fs::read(&path).unwrap();
        let current_grant = std::fs::read(&grant_path).unwrap();
        std::fs::write(&path, original).unwrap();
        assert_eq!(tg.space_read(7).await.unwrap_err().code, "SPACE_DAMAGED");
        std::fs::write(&grant_path, old_grant).unwrap();
        assert_eq!(tg.space_read(7).await.err().map(|e|e.code).as_deref(), Some("SPACE_DAMAGED"));
        {
            let db = rusqlite::Connection::open(dir.join(DB_FILE)).unwrap();
            let current: Vec<u8> = db.query_row("SELECT digest FROM space_anchor WHERE id=1", [], |r| r.get(0)).unwrap();
            let mut edited = current.clone();
            edited[..32].copy_from_slice(forged.as_ref());
            db.execute("UPDATE space_anchor SET digest=?1 WHERE id=1", [edited]).unwrap();
            assert_eq!(tg.space_read(7).await.err().map(|e|e.code).as_deref(), Some("SPACE_DAMAGED"));
            db.execute("UPDATE space_anchor SET digest=?1 WHERE id=1", [current]).unwrap();
        }
        tg.lock().await.unwrap();
        assert_eq!(tg.unlock("second-secret").await.unwrap_err().code, "PASSCODE_WRONG");
        assert_eq!(tg.space_unlock("second-secret").await.unwrap_err().code, "SPACE_DAMAGED");
        tg.unlock("main-pass-1234").await.unwrap();
        {
            let mut inner = tg.inner.lock().await;
            tg.connect(&mut inner).unwrap().me = Some(Me {
                id: 7, name: String::new(), username: None, phone: None, photo_id: None,
            });
        }
        std::fs::write(&grant_path, current_grant).unwrap();
        std::fs::write(&path, &rotated).unwrap();
        tg.space_code(7, "").await.unwrap();
        assert!(!tg.space_has_code());
        assert!(tg.space_read(7).await.unwrap().chats[0].paused);
        let first_header = bytes.split(|b| *b == b'\n').next().unwrap();
        let header: serde_json::Value = serde_json::from_slice(first_header).unwrap();
        let current = std::fs::read(&path).unwrap();
        std::fs::write(&path, rotated).unwrap();
        assert_eq!(tg.space_read(7).await.unwrap_err().code, "SPACE_DAMAGED");
        std::fs::write(&path, &current).unwrap();
        let wrapped: Vec<u8> = serde_json::from_value(header["primary"].clone()).unwrap();
        let ctx = format!("oxigram-space-v1:main:{}:7:", vault::load(&dir).unwrap().salt);
        let old = tg.key().unwrap().unwrap_key(&wrapped, ctx.as_bytes()).unwrap();
        let cipher = |data: Vec<u8>| data.splitn(2, |b| *b == b'\n').nth(1).unwrap().to_vec();
        assert!(vault::open(&old, &cipher(bytes)).is_some());
        assert!(vault::open(&old, &cipher(current)).is_none());
        tg.forget_passcode().await.unwrap();
        assert!(!dir.join("space.v1").exists());

        drop(tg);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn proxy_survives_passcode_and_restart() {
        let _turn = vault::MEDIA_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("oxi-route-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let start = || Telegram::new(dir.clone(), dir.join("data"), dir.join("cache"));
        let proxy = ProxyConfig { enabled: true, kind: "http".into(), host: "example.org".into(),
            port: 80, username: "user".into(), password: "proxy-password".into(),
            secret: "old-proxy-secret".into(), ..Default::default() };
        let tg = start();
        let phrases = dir.join("quick-phrases.dat");
        let sample = b"v2:7\nHello\tHello!\n";
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&phrases, sample).unwrap();
        tg.set_proxy(proxy.clone()).await.unwrap();
        let contains = |needle: &[u8]| std::fs::read(dir.join("proxy.json")).unwrap()
            .windows(needle.len()).any(|w| w == needle);
        assert!(contains(b"proxy-password"));
        tg.enable_passcode("route-pass-123").await.unwrap();
        assert!(!contains(b"proxy-password") && !contains(b"old-proxy-secret"));
        let encrypted = std::fs::read(&phrases).unwrap();
        assert_ne!(encrypted, sample);
        assert_eq!(vault::read_media(&phrases).unwrap(), sample);
        tg.lock().await.unwrap();
        assert!(tg.proxy().enabled && tg.proxy().password.is_empty());
        drop(tg);
        let tg = start();
        assert!(tg.proxy().secret.is_empty());
        tg.unlock("route-pass-123").await.unwrap();
        assert_eq!(tg.proxy(), proxy);
        tg.change_passcode("route-pass-123", "route-next-456").await.unwrap();
        assert_eq!(std::fs::read(&phrases).unwrap(), encrypted);
        tg.lock().await.unwrap();
        tg.unlock("route-next-456").await.unwrap();
        assert_eq!(tg.proxy(), proxy);
        let mut changed = proxy.clone();
        changed.enabled = false;
        tg.set_proxy(changed.clone()).await.unwrap();
        assert!(!contains(b"proxy-password"));
        tg.lock().await.unwrap();
        tg.unlock("route-next-456").await.unwrap();
        assert_eq!(tg.proxy(), changed);
        tg.save_drafts(&std::collections::HashMap::from([(7, "draft".to_owned())])).unwrap();
        let staged = dir.join(drafts::FILE).with_extension("tmp");
        std::fs::create_dir(&staged).unwrap();
        assert!(tg.disable_passcode("route-next-456").await.is_err());
        assert!(!contains(b"proxy-password"));
        std::fs::remove_dir(staged).unwrap();
        tg.unlock("route-next-456").await.unwrap();
        tg.disable_passcode("route-next-456").await.unwrap();
        assert_eq!(std::fs::read(&phrases).unwrap(), sample);
        assert_eq!(start().proxy(), changed);
        std::fs::create_dir(dir.join("proxy.tmp")).unwrap();
        assert!(tg.set_proxy(proxy).await.is_err());
        assert!(tg.proxy().enabled && tg.proxy().validate().is_err());
        drop(tg);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn interrupted_passcode_conversion_recovers_locked() {
        let _turn = vault::MEDIA_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("oxi-convert-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let data = dir.join("data");
        std::fs::create_dir_all(data.join(DB_FILE)).unwrap();
        let keys = ApiKeys::parse(1, "0123456789abcdef0123456789abcdef").unwrap();
        config::save_keys(&dir, &keys).unwrap();
        let start = || Telegram::new(dir.clone(), data.clone(), dir.join("cache"));
        let tg = start();
        assert!(tg.enable_passcode("main-pass-1234").await.is_err());
        assert!(tg.is_locked() && tg.passcode_on() && tg.key().is_none());
        drop(tg);
        std::fs::remove_dir(data.join(DB_FILE)).unwrap();
        let tg = start();
        tg.unlock("main-pass-1234").await.unwrap();
        assert!(!dir.join("config.json").exists());
        assert!(tg.inner.lock().await.keys.as_ref() == Some(&keys));
        std::fs::create_dir(dir.join("config.json")).unwrap();
        assert!(tg.disable_passcode("main-pass-1234").await.is_err());
        assert!(tg.is_locked() && tg.passcode_on() && tg.key().is_none());
        std::fs::remove_dir(dir.join("config.json")).unwrap();
        tg.unlock("main-pass-1234").await.unwrap();
        tg.disable_passcode("main-pass-1234").await.unwrap();
        assert!(config::load_keys(&dir) == Some(keys));
        drop(tg);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn legacy_passcode_change_is_atomic() {
        let _turn = vault::MEDIA_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("oxi-legacy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (file, key) = vault::create("1234").unwrap();
        vault::save(&dir, &file).unwrap();
        let keys = ApiKeys::parse(1, "0123456789abcdef0123456789abcdef").unwrap();
        let sealed = vault::seal(&key, &serde_json::to_vec(&keys).unwrap());
        std::fs::write(dir.join(KEYS_SEALED), &sealed).unwrap();
        let tg = Telegram::new(dir.clone(), dir.join("data"), dir.join("cache"));
        tg.unlock("1234").await.unwrap();
        std::fs::create_dir(dir.join("lock.tmp")).unwrap();
        assert!(tg.change_passcode("1234", "other-pass-5678").await.is_err());
        assert_eq!(vault::load(&dir).unwrap(), file);
        assert_eq!(std::fs::read(dir.join(KEYS_SEALED)).unwrap(), sealed);
        std::fs::remove_dir(dir.join("lock.tmp")).unwrap();
        assert_eq!(tg.change_passcode("1234", "12345678 901").await.unwrap_err().code, "PASSCODE_SHORT");
        tg.change_passcode("1234", "other-pass-5678").await.unwrap();
        tg.lock().await.unwrap();
        assert!(tg.unlock("1234").await.is_err());
        tg.unlock("other-pass-5678").await.unwrap();
        assert!(tg.inner.lock().await.keys.as_ref() == Some(&keys));
        tg.lock().await.unwrap();
        drop(tg);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The passcode seals and opens fields in the database file in place.
    #[tokio::test(flavor = "multi_thread")]
    async fn passcode_seals_and_restores_the_data() {
        let _turn = vault::MEDIA_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("oxigram-pin-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (config_dir, data_dir, cache_dir) = (dir.join("config"), dir.join("data"), dir.join("cache"));
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(cache_dir.join("avatars")).unwrap();
        std::fs::write(cache_dir.join("avatars").join("a.jpg"), b"picture").unwrap();
        let keys = ApiKeys::parse(1, "0123456789abcdef0123456789abcdef").unwrap();
        config::save_keys(&config_dir, &keys).unwrap();
        {
            let db = store::open(data_dir.join(DB_FILE)).unwrap();
            let mut conn = db.lock().unwrap();
            store::chats::save_dialogs(&mut conn, 0, &[dialog("very-secret-title")]).unwrap();
        }
        assert!(file_has(&data_dir, b"very-secret-title"));

        // On: the fields are sealed in the file, media is removed.
        let telegram = Telegram::new(config_dir.clone(), data_dir.clone(), cache_dir.clone());
        let drafts = config_dir.join("native-drafts.json");
        let legacy = br#"{"-42":"secret draft"}"#;
        std::fs::write(&drafts, legacy).unwrap();
        assert!(telegram.enable_passcode("").await.is_err());
        assert_eq!(std::fs::read(&drafts).unwrap(), legacy);
        telegram.enable_passcode("main-pass-1234").await.unwrap();
        let protected = std::fs::read(&drafts).unwrap();
        assert!(!protected.windows(12).any(|w| w == b"secret draft"));
        assert!(data_dir.join(DB_FILE).exists());
        assert!(!file_has(&data_dir, b"very-secret-title"));
        assert!(!config_dir.join("config.json").exists());
        assert!(!cache_dir.join("avatars").join("a.jpg").exists());
        let sealed_keys = std::fs::read(config_dir.join(KEYS_SEALED)).unwrap();
        assert!(!sealed_keys.windows(32).any(|w| w == b"0123456789abcdef0123456789abcdef"));
        drop(telegram);

        // A new start is locked; a wrong passcode is refused, the right one opens.
        let telegram = Telegram::new(config_dir.clone(), data_dir.clone(), cache_dir.clone());
        assert!(telegram.is_locked());
        assert_eq!(telegram.set_proxy(Default::default()).await.unwrap_err().code, "LOCKED");
        assert!(telegram.load_drafts().is_err());
        assert!(telegram.save_drafts(&Default::default()).is_err());
        assert_eq!(std::fs::read(&drafts).unwrap(), protected);
        assert!(matches!(telegram.state().await, Ok(UiState::Locked)));
        assert_eq!(telegram.unlock("0000").await.err().map(|e| e.code).as_deref(), Some("PASSCODE_WRONG"));
        telegram.unlock("main-pass-1234").await.unwrap();
        assert_eq!(telegram.load_drafts().unwrap()[&-42], "secret draft");
        assert!(!telegram.is_locked());
        assert!(telegram.inner.lock().await.keys.as_ref() == Some(&keys));
        {
            let (db, _) = telegram.open_session().unwrap();
            let rows = store::chats::load_dialogs(&db.lock().unwrap()).unwrap();
            assert_eq!(rows[0].title, "very-secret-title");
            assert_eq!(rows[0].last_text, "last words");
        }

        // Force a staging failure: neither ciphertext nor credentials may change.
        let before = std::fs::read(data_dir.join(DB_FILE)).unwrap();
        let staged = config_dir.join("lock.tmp");
        std::fs::create_dir(&staged).unwrap();
        assert!(telegram.change_passcode("main-pass-1234", "other-pass-5678").await.is_err());
        std::fs::remove_dir(staged).unwrap();
        assert_eq!(std::fs::read(config_dir.join(KEYS_SEALED)).unwrap(), sealed_keys);
        assert_eq!(std::fs::read(data_dir.join(DB_FILE)).unwrap(), before);
        telegram.verify("main-pass-1234").await.unwrap();

        // A new passcode; the old one no longer opens, the data still reads.
        telegram.change_passcode("main-pass-1234", "other-pass-5678").await.unwrap();
        assert!(telegram.verify("main-pass-1234").await.is_err());
        assert_eq!(std::fs::read(data_dir.join(DB_FILE)).unwrap(), before);
        assert_eq!(std::fs::read(config_dir.join(KEYS_SEALED)).unwrap(), sealed_keys);
        telegram.lock().await.unwrap();
        telegram.unlock("other-pass-5678").await.unwrap();
        assert_eq!(std::fs::read(&drafts).unwrap(), protected);
        let mut rows = telegram.load_drafts().unwrap();
        rows.insert(17, "second draft".to_owned());
        telegram.save_drafts(&rows).unwrap();
        telegram.lock().await.unwrap();
        assert!(telegram.load_drafts().is_err());
        telegram.unlock("other-pass-5678").await.unwrap();
        assert_eq!(telegram.load_drafts().unwrap(), rows);
        assert!(!file_has(&data_dir, b"very-secret-title"));
        {
            let (db, _) = telegram.open_session().unwrap();
            let rows = store::chats::load_dialogs(&db.lock().unwrap()).unwrap();
            assert_eq!(rows[0].title, "very-secret-title");
        }

        // Off: the fields are plain again.
        telegram.disable_passcode("other-pass-5678").await.unwrap();
        assert_eq!(telegram.load_drafts().unwrap(), rows);
        assert_eq!(serde_json::from_slice::<std::collections::HashMap<i64, String>>(&std::fs::read(&drafts).unwrap()).unwrap(), rows);
        assert!(!vault::path(&config_dir).exists());
        assert!(config::load_keys(&config_dir) == Some(keys));
        let db = store::open(data_dir.join(DB_FILE)).unwrap();
        let rows = store::chats::load_dialogs(&db.lock().unwrap()).unwrap();
        assert_eq!(rows[0].title, "very-secret-title");
        drop(db);
        drop(telegram);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Signing out leaves nothing of the account: no session keys, chats,
    /// messages or pictures; the API keys stay.
    #[tokio::test(flavor = "multi_thread")]
    async fn sign_out_forgets_the_account() {
        let dir = std::env::temp_dir().join(format!("oxigram-signout-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (config_dir, data_dir, cache_dir) = (dir.join("config"), dir.join("data"), dir.join("cache"));
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(cache_dir.join("avatars")).unwrap();
        std::fs::write(cache_dir.join("avatars").join("a.jpg"), b"picture").unwrap();
        let keys = ApiKeys::parse(1, "0123456789abcdef0123456789abcdef").unwrap();
        config::save_keys(&config_dir, &keys).unwrap();
        {
            let db = store::open(data_dir.join(DB_FILE)).unwrap();
            let mut conn = db.lock().unwrap();
            store::chats::save_dialogs(&mut conn, 0, &[dialog("very-secret-title")]).unwrap();
            conn.execute("INSERT INTO dc_option VALUES (2, '149.154.167.51:443', '[::]:443', ?1)", [vec![7u8; 256]]).unwrap();
        }

        let telegram = Telegram::new(config_dir.clone(), data_dir.clone(), cache_dir.clone());
        std::fs::write(data_dir.join("space.v1"), b"snapshot").unwrap();
        std::fs::write(data_dir.join("space.tmp"), b"staged").unwrap();
        {
            let mut inner = telegram.inner.lock().await;
            telegram.forget_account(&mut inner).await.unwrap();
        }
        assert!(!data_dir.join("space.v1").exists());
        assert!(!data_dir.join("space.tmp").exists());
        telegram.drop_passcode().unwrap();
        let (db, _) = telegram.open_session().unwrap();
        {
            let conn = db.lock().unwrap();
            let count = |table: &str| -> i64 { conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0)).unwrap() };
            assert_eq!(count("dialogs"), 0);
            assert_eq!(count("messages"), 0);
            assert_eq!(count("dc_option"), 0);
        }
        assert!(!file_has(&data_dir, b"very-secret-title"));
        assert!(!cache_dir.join("avatars").join("a.jpg").exists());
        assert!(config::load_keys(&config_dir) == Some(keys));
        drop(db);
        drop(telegram);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wrong_passcodes_wait_longer() {
        assert_eq!(passcode_delay(2), 0);
        assert_eq!(passcode_delay(3), 1);
        assert_eq!(passcode_delay(5), 4);
        assert_eq!(passcode_delay(20), 60);
    }

    /// Talks to Telegram's production servers, so it only runs on request:
    /// `cargo test -- --ignored`.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs network access to Telegram"]
    async fn made_up_keys_are_refused_when_requesting_a_code() {
        let dir = std::env::temp_dir().join(format!("oxigram-tg-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let telegram = Telegram::new(dir.join("config"), dir.join("data"), dir.join("cache"));

        assert!(matches!(telegram.state().await, Ok(UiState::NeedKeys)));

        let malformed = telegram.save_keys(1, "not-a-hash").await;
        assert_eq!(
            malformed.err().map(|err| err.code).as_deref(),
            Some("KEYS_INVALID")
        );

        // Well-formed keys are accepted locally; a fresh session is not authorized.
        let saved = telegram
            .save_keys(1, "0123456789abcdef0123456789abcdef")
            .await;
        assert!(matches!(saved, Ok(UiState::NeedPhone)), "save failed");

        // +999 is not an assigned country code, so no real phone is involved.
        let refused = telegram.request_code("+99966 2 0000").await;
        assert_eq!(
            refused.err().map(|err| err.code).as_deref(),
            Some("API_ID_INVALID")
        );

        // Changing keys erases the session and the saved keys.
        assert!(matches!(telegram.clear_keys().await, Ok(UiState::NeedKeys)));
        assert!(config::load_keys(&dir.join("config")).is_none());

        drop(telegram);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

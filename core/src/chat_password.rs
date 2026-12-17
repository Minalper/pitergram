//! Device-local access gate. Telegram updates and the shared SQLite cache
//! still use the account key, not the chat password.
use super::{Telegram, UiError, passcode_delay, vault, vault_error};
use grammers_session::types::PeerId;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Arc, time::Instant};

#[derive(Default)]
pub(super) struct Gate {
    epoch: u64,
    open: Option<(i64, i64, [u8; 16])>,
    failures: BTreeMap<(i64, i64), (u32, Instant)>,
}

#[derive(Serialize, Deserialize)]
struct Record {
    salt: [u8; 16],
    check: Vec<u8>,
}

type Records = BTreeMap<i64, Record>;

fn damaged() -> UiError {
    UiError::new("CHAT_PASSWORD_DAMAGED", "Cannot verify chat passwords")
}

fn context(owner: i64, peer: i64) -> String {
    format!("pitergram-chat-v1:{owner}:{peer}")
}

async fn derive(password: &str, salt: [u8; 16]) -> Result<vault::Key, UiError> {
    let password = password.to_owned();
    tokio::task::spawn_blocking(move || vault::chat_key(&password, &salt))
        .await
        .map_err(UiError::internal)?
        .map_err(vault_error)
}

struct Registry {
    file: vault::VaultFile,
    key: Arc<vault::Key>,
    records: Records,
}

impl Registry {
    fn save(mut self, tg: &Telegram, owner: i64) -> Result<(), UiError> {
        let payload = if self.records.is_empty() {
            None
        } else {
            Some(serde_json::to_vec(&(owner, self.records)).map_err(UiError::internal)?)
        };
        self.file.set_chat_payload(&self.key, payload.as_deref());
        vault::save(&tg.config_dir, &self.file)?;
        tg.lock_chats();
        Ok(())
    }
}

impl Telegram {
    fn gate(&self) -> std::sync::MutexGuard<'_, Gate> {
        self.chat_gate.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn lock_chats(&self) {
        let mut gate = self.gate();
        gate.open = None;
        gate.epoch = gate.epoch.wrapping_add(1);
    }

    fn registry(&self, owner: i64) -> Result<Registry, UiError> {
        let key = self
            .key()
            .ok_or_else(|| UiError::new("PASSCODE_NONE", "Set a main passcode first"))?;
        let file = vault::load(&self.config_dir).ok_or_else(damaged)?;
        if file.version == 2 && !file.valid_chat_parameters() {
            return Err(damaged());
        }
        let mut records = Records::new();
        if let Some(bytes) = file.check_payload(&key).map_err(|_| damaged())? {
            let (id, entries): (i64, Records) =
                serde_json::from_slice(&bytes).map_err(|_| damaged())?;
            if id != owner
                || entries.is_empty()
                || entries.iter().any(|(&peer, r)| {
                    PeerId::from_bot_api_dialog_id(peer).is_none()
                        || r.check.len() != context(id, peer).len() + 28
                })
            {
                return Err(damaged());
            }
            records = entries;
        }
        Ok(Registry { file, key, records })
    }

    pub(super) fn require_no_chat_passwords(&self) -> Result<(), UiError> {
        let Some(key) = self.key() else {
            return Ok(());
        };
        let file = vault::load(&self.config_dir).ok_or_else(damaged)?;
        if file.check_payload(&key).map_err(|_| damaged())?.is_some() {
            return Err(UiError::new(
                "CHAT_PASSWORD_RESET_REQUIRED",
                "Remove chat passwords first",
            ));
        }
        Ok(())
    }

    pub(super) fn protected_peers(&self, owner: i64) -> Result<Vec<i64>, UiError> {
        if self.key().is_none() && !vault::path(&self.config_dir).try_exists()? {
            return Ok(vec![]);
        }
        Ok(self.registry(owner)?.records.into_keys().collect())
    }

    pub async fn chat_passwords(&self, owner: i64) -> Result<Vec<i64>, UiError> {
        let inner = self.inner.lock().await;
        self.space_main(&inner, owner)?;
        self.protected_peers(owner)
    }

    pub(crate) async fn chat_handles(&self, peer: i64) -> Result<super::Handles, UiError> {
        let handles = self.handles().await?;
        self.check_chat(handles.owner, peer).await?;
        Ok(handles)
    }

    pub(crate) async fn check_chat(&self, owner: i64, peer: i64) -> Result<(), UiError> {
        let inner = self.inner.lock().await;
        self.space_main(&inner, owner)?;
        if self.key().is_none() && !vault::path(&self.config_dir).try_exists()? {
            return Ok(());
        }
        if let Some(r) = self.registry(owner)?.records.get(&peer)
            && self.gate().open != Some((owner, peer, r.salt))
        {
            return Err(UiError::new("CHAT_LOCKED", "Enter the chat password"));
        }
        Ok(())
    }

    pub async fn set_chat_password(
        &self,
        owner: i64,
        peer: i64,
        password: &str,
    ) -> Result<(), UiError> {
        let inner = self.inner.lock().await;
        self.space_main(&inner, owner)?;
        let mut registry = self.registry(owner)?;
        if !registry.file.valid_chat_parameters() {
            return Err(UiError::new(
                "PASSCODE_UPGRADE",
                "Change your main passcode first",
            ));
        }
        if PeerId::from_bot_api_dialog_id(peer).is_none() {
            return Err(UiError::new("PEER_UNKNOWN", "Invalid chat"));
        }
        if registry.records.contains_key(&peer) {
            return Err(UiError::new(
                "CHAT_PASSWORD_SET",
                "Chat password already set",
            ));
        }
        if !vault::valid_passcode(password) {
            return Err(UiError::new("PASSCODE_SHORT", "At least 4 characters"));
        }
        self.space_check_peer(owner, peer)?;
        match self.verify(password).await {
            Ok(_) => {
                return Err(UiError::new(
                    "CHAT_PASSWORD_SAME",
                    "Choose a different password from the main passcode",
                ));
            }
            Err(e) if e.code == "PASSCODE_WRONG" => (),
            Err(e) => return Err(e),
        }
        let salt = vault::random();
        let key = derive(password, salt).await?;
        let check = vault::seal(&key, context(owner, peer).as_bytes());
        registry.records.insert(peer, Record { salt, check });
        registry.save(self, owner)
    }

    pub async fn unlock_chat(&self, owner: i64, peer: i64, password: &str) -> Result<(), UiError> {
        self.verify_chat(owner, peer, password, false).await
    }

    pub async fn remove_chat_password(
        &self,
        owner: i64,
        peer: i64,
        password: &str,
    ) -> Result<(), UiError> {
        self.verify_chat(owner, peer, password, true).await
    }

    async fn verify_chat(
        &self,
        owner: i64,
        peer: i64,
        password: &str,
        remove: bool,
    ) -> Result<(), UiError> {
        let epoch = self.gate().epoch;
        let inner = self.inner.lock().await;
        self.space_main(&inner, owner)?;
        let mut registry = self.registry(owner)?;
        let record = registry
            .records
            .remove(&peer)
            .ok_or_else(|| UiError::new("CHAT_PASSWORD_NONE", "No chat password"))?;
        let id = (owner, peer);
        if let Some(&(count, at)) = self.gate().failures.get(&id) {
            let wait = passcode_delay(count).saturating_sub(at.elapsed().as_secs());
            if wait > 0 {
                let mut err = UiError::new("PASSCODE_WAIT", "Too many wrong passwords");
                err.wait_seconds = Some(wait as u32);
                return Err(err);
            }
        }
        let key = derive(password, record.salt).await?;
        let mut gate = self.gate();
        if vault::open(&key, &record.check).as_deref() != Some(context(owner, peer).as_bytes()) {
            let entry = gate.failures.entry(id).or_insert((0, Instant::now()));
            *entry = (entry.0.saturating_add(1), Instant::now());
            return Err(vault_error(vault::VaultError::WrongPasscode));
        }
        if gate.epoch != epoch {
            return Err(UiError::new("CHAT_LOCKED", "Chat was locked"));
        }
        gate.failures.remove(&id);
        if remove {
            drop(gate);
            registry.save(self, owner)
        } else {
            gate.open = Some((owner, peer, record.salt));
            Ok(())
        }
    }
}

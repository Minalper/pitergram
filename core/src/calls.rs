//! One private voice call per signed-in account. No audio engine while ringing.
mod abi;
mod guard;
mod microphone;
mod ntg;
use crate::{
    chats,
    error::UiError,
    store::Db,
    tg::Telegram,
    tr,
    updates::{UiEvent, UiSink},
};
use grammers_client::{
    Client,
    tl::{
        self,
        enums::{self, PhoneCall as Call, PhoneCallDiscardReason as Reason},
        functions::phone,
        types,
    },
};
use guard::Identity;
use ntg::{Engine, Event};
use ring::rand::{SecureRandom, SystemRandom};
use std::time::{Duration, Instant, SystemTime};
use tokio::{sync::mpsc, time::timeout};

type Result<T> = std::result::Result<T, UiError>;
fn error(message: &str) -> UiError {
    UiError::new("VOICE_CALL", message)
}

pub enum AudioAction {
    Devices { input: bool },
    Select { input: bool, uid: String },
    Mute { input: bool, muted: bool },
}
type Choices = Vec<(String, String)>;

pub(crate) enum Command {
    Audio(
        i64,
        AudioAction,
        tokio::sync::oneshot::Sender<Result<Choices>>,
    ),
    Dial(i64, enums::InputUser),
    Answer(i64),
    Native(Event),
    Update(Call),
    Signal(i64, Vec<u8>),
}
impl UiSink {
    pub fn set_microphone(&self, name: String) {
        *self.microphone.lock().unwrap() = name;
    }
    pub(crate) fn voice(&self, command: Command) -> bool {
        self.calls
            .lock()
            .ok()
            .is_some_and(|tx| tx.as_ref().is_some_and(|tx| tx.try_send(command).is_ok()))
    }
    pub async fn call_audio(&self, id: i64, action: AudioAction) -> Result<Choices> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        if !self.voice(Command::Audio(id, action, tx)) {
            return Err(error(&tr!("Call service unavailable")));
        }
        rx.await
            .map_err(|_| error(&tr!("Call service unavailable")))?
    }
    pub fn answer_call(&self, id: i64) -> bool {
        self.voice(Command::Answer(id))
    }
    pub fn end_call(&self, id: i64) -> bool {
        self.hangup.lock().ok().is_some_and(|mut pending| {
            pending
                .take_if(|(call_id, _)| *call_id == id)
                .is_some_and(|(_, tx)| tx.send(()).is_ok())
        })
    }
    pub(crate) fn reset_calls(&self) {
        self.calls.lock().unwrap().take();
        if self.hangup.lock().unwrap().take().is_some() {
            self.status(0, 0, String::new(), false, false);
        }
    }
    fn status(&self, id: i64, user: i64, status: String, incoming: bool, failure: bool) {
        self.call_state(id, user, status, incoming, failure, false, false);
    }
    fn call_state(
        &self,
        id: i64,
        user: i64,
        status: String,
        incoming: bool,
        failure: bool,
        connected: bool,
        dialing: bool,
    ) {
        self.send(vec![UiEvent::Voice {
            dialing,
            connected,
            id,
            user,
            status,
            incoming,
            failure,
        }]);
    }
}
pub fn supported() -> bool {
    #[cfg(windows)]
    { true }
    #[cfg(target_os = "macos")]
    {
        static AVAILABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *AVAILABLE.get_or_init(|| {
            // The bundled arm64 library has LC_BUILD_VERSION minos 14.0.
            ntg::library_path().is_ok_and(|path| path.is_file()) &&
            std::process::Command::new("/usr/bin/sw_vers").arg("-productVersion")
                .output().is_ok_and(|out| out.status.success() && std::str::from_utf8(&out.stdout)
                    .ok().and_then(|v| v.split('.').next()?.parse::<u32>().ok()).is_some_and(|v| v >= 14))
        })
    }
}

pub async fn dial(tg: &Telegram, user: i64) -> Result<()> {
    if user <= 0 {
        return Err(error("Private calls only"));
    }
    let handles = tg.handles().await?;
    let peer = chats::resolve_peer(&handles, user).await?;
    if !tg.ui.voice(Command::Dial(user, (&peer).into())) {
        return Err(error("Call service unavailable"));
    }
    Ok(())
}

fn peer(id: i64, access_hash: i64) -> enums::InputPhoneCall {
    types::InputPhoneCall { id, access_hash }.into()
}

// The DLL checks the peer's DH range, g_a commitment and key fingerprint;
// validate the prime and generator before giving them to its exponentiation code.
async fn prepare(
    client: &Client,
    user: i64,
    hash: Option<&[u8]>,
    tx: mpsc::Sender<Event>,
) -> Result<(Engine, Vec<u8>)> {
    let enums::messages::DhConfig::Config(config) = client
        .invoke(&tl::functions::messages::GetDhConfig {
            version: 0,
            random_length: 256,
        })
        .await?
    else {
        return Err(error("Missing DH configuration"));
    };
    if config.random.len() != 256
        || !(2..=7).contains(&config.g)
        || config.p.first().is_none_or(|b| *b < 128)
        || !grammers_crypto::two_factor_auth::check_p_and_g(&config.p, &config.g)
    {
        return Err(error("Invalid DH configuration"));
    }
    let engine = Engine::new(user, tx)?;
    let key = engine.init(config, hash)?;
    Ok((engine, key))
}

struct Session {
    identity: Identity,
    peer: enums::InputPhoneCall,
    user: i64,
    hash: Option<Vec<u8>>,
    engine: Option<Engine>,
    connected: Option<Instant>,
}
impl Session {
    async fn start(
        client: &Client,
        me: i64,
        ui: &UiSink,
        db: &Db,
        cmd: Command,
        tx: mpsc::Sender<Event>,
    ) -> Result<Option<Self>> {
        match cmd {
            Command::Update(Call::Requested(r)) => {
                let identity = Identity {
                    id: r.id,
                    admin: r.admin_id,
                    participant: r.participant_id,
                };
                let now = SystemTime::now()
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs() as i64;
                if r.video || r.g_a_hash.len() != 32 || !identity.incoming(me, r.date, now) {
                    return Ok(None);
                }
                let peer = peer(r.id, r.access_hash);
                if !client
                    .invoke(&phone::ReceivedCall { peer: peer.clone() })
                    .await?
                {
                    return Ok(None);
                }
                ui.notify_call(db, r.admin_id, tr!("Incoming call"));
                ui.status(r.id, r.admin_id, tr!("Incoming call"), true, false);
                Ok(Some(Self {
                    identity,
                    peer,
                    user: r.admin_id,
                    hash: Some(r.g_a_hash),
                    engine: None,
                    connected: None,
                }))
            }
            Command::Dial(user, user_id) if user != me => {
                let (engine, g_a_hash) = prepare(client, user, None, tx).await?;
                let mut random = [0; 4];
                SystemRandom::new()
                    .fill(&mut random)
                    .map_err(|_| error("System RNG unavailable"))?;
                let enums::phone::PhoneCall::Call(response) = client
                    .invoke(&phone::RequestCall {
                        video: false,
                        user_id,
                        random_id: i32::from_le_bytes(random),
                        g_a_hash,
                        protocol: engine.protocol()?,
                    })
                    .await?;
                let Call::Waiting(w) = response.phone_call else {
                    return Err(error("Call unavailable"));
                };
                let identity = Identity {
                    id: w.id,
                    admin: me,
                    participant: user,
                };
                if w.video || !identity.matches(w.id, w.admin_id, w.participant_id) {
                    return Err(error("Unexpected call participant"));
                }
                ui.call_state(w.id, user, tr!("Calling…"), false, false, false, true);
                Ok(Some(Self {
                    identity,
                    peer: peer(w.id, w.access_hash),
                    user,
                    hash: None,
                    engine: Some(engine),
                    connected: None,
                }))
            }
            _ => Ok(None),
        }
    }

    async fn active(
        &mut self,
        client: &Client,
        ui: &UiSink,
        rx: &mut mpsc::Receiver<Command>,
        tx: mpsc::Sender<Event>,
        mut events: mpsc::Receiver<Event>,
    ) -> Result<Option<Reason>> {
        let id = self.identity.id;
        let peer = &self.peer;
        let mut early = Vec::new();
        let mut emojis = None;
        let mut deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        loop {
            let command = tokio::select! {
                _ = tokio::time::sleep_until(deadline), if self.connected.is_none() => return Ok(Some(Reason::Missed)),
                Some(event) = events.recv() => Command::Native(event),
                Some(command) = rx.recv() => command,
            };
            let update = match command {
                Command::Audio(i, action, reply) if i == id && self.connected.is_some() => {
                    if let Some(engine) = self.engine.as_mut() {
                        let _ = reply.send(engine.audio(action));
                    }
                    continue;
                }
                Command::Native(Event::Signal(data)) => {
                    let req = phone::SendSignalingData {
                        peer: peer.clone(),
                        data,
                    };
                    if !timeout(Duration::from_secs(5), client.invoke(&req))
                        .await
                        .map_err(|_| error("Signaling timeout"))??
                    {
                        return Err(error("Signaling rejected"));
                    }
                    continue;
                }
                Command::Native(Event::State(state)) => {
                    let status = match state {
                        0 => tr!("Connecting…"),
                        1 => {
                            self.connected.get_or_insert_with(Instant::now);
                            format!("{} {}", tr!("Connected"), emojis.as_deref().unwrap_or(""))
                        }
                        _ => return Err(error("Voice connection lost")),
                    };
                    ui.call_state(id, self.user, status, false, false, state == 1, false);
                    continue;
                }
                Command::Answer(i) if i == id && self.engine.is_none() => {
                    ui.status(id, self.user, tr!("Connecting…"), false, false);
                    let (engine, g_b) = timeout(
                        Duration::from_secs(10),
                        prepare(client, self.user, self.hash.as_deref(), tx.clone()),
                    )
                    .await
                    .map_err(|_| error("DH timeout"))??;
                    let accept = phone::AcceptCall {
                        peer: peer.clone(),
                        g_b,
                        protocol: engine.protocol()?,
                    };
                    self.engine = Some(engine);
                    let enums::phone::PhoneCall::Call(response) =
                        timeout(Duration::from_secs(10), client.invoke(&accept))
                            .await
                            .map_err(|_| error("Answer timeout"))??;
                    deadline = tokio::time::Instant::now() + Duration::from_secs(30);
                    response.phone_call
                }
                Command::Signal(i, data) if i == id => {
                    if let Some(engine) = &self.engine {
                        if emojis.is_some() {
                            engine.receive(&data)?;
                        } else if early.len() < 32 {
                            early.push(data);
                        } else {
                            return Err(error("Too many early signals"));
                        }
                    }
                    continue;
                }
                Command::Update(call) if call.id() == id => call,
                _ => continue,
            };
            if update.id() != id {
                return Err(error("Unexpected call ID"));
            }
            if matches!(update, Call::Discarded(_) | Call::Empty(_)) {
                return Ok(None);
            }
            let Some(engine) = self.engine.as_mut() else {
                if matches!(update, Call::Call(_) | Call::Accepted(_)) {
                    return Ok(None);
                }
                continue;
            };
            if emojis.is_some() {
                continue;
            }
            let (call, fingerprint) = match update {
                Call::Accepted(a)
                    if self.hash.is_none()
                        && !a.video
                        && self.identity.matches(a.id, a.admin_id, a.participant_id) =>
                {
                    ui.status(id, self.user, tr!("Connecting…"), false, false);
                    let (key_fingerprint, g_a) = engine.exchange(&a.g_b, 0)?;
                    let confirm = phone::ConfirmCall {
                        peer: peer.clone(),
                        g_a,
                        key_fingerprint,
                        protocol: engine.protocol()?,
                    };
                    let enums::phone::PhoneCall::Call(response) =
                        timeout(Duration::from_secs(10), client.invoke(&confirm))
                            .await
                            .map_err(|_| error("Confirm timeout"))??;
                    let Call::Call(c) = response.phone_call else {
                        return Err(error("Call not confirmed"));
                    };
                    (c, key_fingerprint)
                }
                Call::Call(c)
                    if self.hash.is_some()
                        && self.identity.matches(c.id, c.admin_id, c.participant_id) =>
                {
                    let (fingerprint, _) = engine.exchange(&c.g_a_or_b, c.key_fingerprint)?;
                    (c, fingerprint)
                }
                _ => continue,
            };
            if call.video
                || !self
                    .identity
                    .matches(call.id, call.admin_id, call.participant_id)
                || call.key_fingerprint != fingerprint
            {
                return Err(error("Call identity or fingerprint mismatch"));
            }
            let microphone = ui.microphone.lock().unwrap().clone();
            emojis = Some(engine.connect(call, &microphone)?);
            for data in early.drain(..) {
                engine.receive(&data)?;
            }
            deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        }
    }
}

pub(crate) async fn run(
    client: &Client,
    me: i64,
    db: &Db,
    ui: &UiSink,
    mut rx: mpsc::Receiver<Command>,
) {
    while let Some(cmd) = rx.recv().await {
        if !matches!(cmd, Command::Dial(..) | Command::Update(Call::Requested(_))) {
            continue;
        }
        let (tx, events) = mpsc::channel(128);
        let mut session = match timeout(
            Duration::from_secs(20),
            Session::start(client, me, ui, db, cmd, tx.clone()),
        )
        .await
        {
            Ok(Ok(Some(session))) => session,
            Ok(Ok(None)) => continue,
            other => {
                let message = match other {
                    Ok(Err(e)) => e.message,
                    _ => "Call timeout".into(),
                };
                ui.status(0, 0, message, false, true);
                continue;
            }
        };
        // Hang up immediately, even during a pending Telegram RPC or a full signal queue.
        let (stop, stopped) = tokio::sync::oneshot::channel();
        *ui.hangup.lock().unwrap() = Some((session.identity.id, stop));
        let result = tokio::select! {
            biased;
            _ = stopped => Ok(Some(if session.engine.is_none() {
                Reason::Busy
            } else if session.hash.is_none() && session.connected.is_none() {
                Reason::Missed
            } else {
                Reason::Hangup
            })),
            outcome = session.active(client, ui, &mut rx, tx, events) => outcome,
        };
        ui.hangup.lock().unwrap().take();
        drop(session.engine.take());
        let reason = match result {
            Ok(reason) => {
                ui.status(0, 0, String::new(), false, false);
                reason
            }
            Err(e) => {
                ui.status(0, 0, e.message, false, true);
                Some(Reason::Disconnect)
            }
        };
        if let Some(reason) = reason {
            let duration = session
                .connected
                .map_or(0, |t| t.elapsed().as_secs() as i32);
            let req = phone::DiscardCall {
                peer: session.peer,
                video: false,
                reason,
                duration,
                connection_id: 0,
            };
            let _ = timeout(Duration::from_secs(5), client.invoke(&req)).await;
        }
    }
}

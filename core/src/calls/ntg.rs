use super::{AudioAction, Choices, Result, abi::*, error, microphone};
use grammers_client::tl::{enums, types};
use std::{
    ffi::{CStr, CString, c_char, c_void},
    ptr::null,
    sync::OnceLock,
};
use tokio::sync::mpsc;

type Handle = *mut c_void;
type Signal = unsafe extern "C" fn(Handle, i64, *const u8, usize, Handle);
type State = unsafe extern "C" fn(Handle, i64, Connection, Handle);

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn dlopen(name: *const c_char, flags: i32) -> Handle;
    #[link_name = "dlsym"]
    fn symbol(lib: Handle, name: *const u8) -> *const c_void;
    #[link_name = "dlclose"]
    fn close(lib: Handle) -> i32;
}

#[cfg(target_os = "macos")]
pub(super) fn library_path() -> std::io::Result<std::path::PathBuf> {
    let exe = std::env::current_exe()?;
    let contents = exe.parent().filter(|d| d.ends_with("Contents/MacOS"))
        .and_then(|d| d.parent()).ok_or(std::io::ErrorKind::NotFound)?;
    Ok(contents.join("Frameworks/libntgcalls.dylib"))
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryExW(path: *const u16, file: Handle, flags: u32) -> Handle;
    #[link_name = "GetProcAddress"]
    fn symbol(lib: Handle, name: *const u8) -> *const c_void;
    #[link_name = "FreeLibrary"]
    fn close(lib: Handle) -> i32;
}

macro_rules! exports {
    ($($name:ident: $ty:ty),* $(,)?) => {
        struct Api { $($name: $ty,)* }
        impl Api {
            unsafe fn bind(lib: Handle) -> Result<Self> {
                Ok(Self { $($name: {
                    let p = unsafe { symbol(lib,concat!("ntg_",stringify!($name),"\0").as_ptr()) };
                    if p.is_null() { return Err(error("Incompatible NTgCalls library")); }
                    unsafe { std::mem::transmute::<*const c_void,$ty>(p) }
                },)* })
            }
        }
    }
}
exports! {
    get_version: unsafe extern "C" fn()->*const c_char,
    instance_create: unsafe extern "C" fn()->Handle,
    instance_destroy: unsafe extern "C" fn(Handle),
    create_p2p_call: unsafe extern "C" fn(Handle,i64)->i32,
    on_signaling_data_callback: unsafe extern "C" fn(Handle,Signal,Handle)->i32,
    on_connection_change_callback: unsafe extern "C" fn(Handle,State,Handle)->i32,
    mute: unsafe extern "C" fn(Handle,i64,*mut bool)->i32,
    unmute: unsafe extern "C" fn(Handle,i64,*mut bool)->i32,
    get_media_devices: unsafe extern "C" fn(*mut MediaDevices)->i32,
    media_devices_free: unsafe extern "C" fn(*mut MediaDevices),
    get_protocol: unsafe extern "C" fn(*mut Protocol)->i32,
    protocol_free: unsafe extern "C" fn(*mut Protocol),
    init_exchange: unsafe extern "C" fn(Handle,i64,Dh,*const u8,usize,*mut *const u8,*mut usize)->i32,
    bytes_free: unsafe extern "C" fn(*const u8),
    exchange_keys: unsafe extern "C" fn(Handle,i64,*const u8,usize,i64,*mut Auth)->i32,
    auth_params_free: unsafe extern "C" fn(*mut Auth),
    get_emojis_fingerprint: unsafe extern "C" fn(Handle,i64,*mut *const c_char)->i32,
    string_free: unsafe extern "C" fn(*const c_char),
    set_stream_sources: unsafe extern "C" fn(Handle,i64,i32,Media)->i32,
    connect_p2p: unsafe extern "C" fn(Handle,i64,*const Server,usize,*const *const c_char,usize,bool,*const c_char)->i32,
    send_signaling_data: unsafe extern "C" fn(Handle,i64,*const u8,usize)->i32,
}

fn api() -> Result<&'static Api> {
    // WebRTC owns process-wide workers. Destroy the call, not their code mapping.
    static API: OnceLock<Api> = OnceLock::new();
    if let Some(api) = API.get() {
        return Ok(api);
    }
    unsafe {
        #[cfg(windows)]
        let lib = {
            use std::os::windows::ffi::OsStrExt;
            let path = std::env::current_exe()?.with_file_name("ntgcalls.dll");
            let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
            LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), 0x800)
        };
        #[cfg(target_os = "macos")]
        let lib = {
            use std::os::unix::ffi::OsStrExt;
            let path = CString::new(library_path()?.as_os_str().as_bytes()).map_err(|_| error("Invalid bundle path"))?;
            dlopen(path.as_ptr(), 2 | 4 | 0x100) // RTLD_NOW | LOCAL | FIRST
        };
        if lib.is_null() {
            return Err(error("Cannot load bundled NTgCalls 3.0.7"));
        }
        let result = Api::bind(lib).and_then(|api| {
            let p = (api.get_version)();
            if p.is_null() || CStr::from_ptr(p) != c"3.0.7" {
                return Err(error("Expected NTgCalls 3.0.7"));
            }
            Ok(api)
        });
        if result.is_err() {
            close(lib);
        }
        let api = result?;
        if API.set(api).is_err() {
            close(lib);
        }
        Ok(API.get().unwrap())
    }
}
fn check(code: i32) -> Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(error(&format!("NTgCalls: {code}")))
    }
}

pub enum Event {
    Signal(Vec<u8>),
    State(i32),
}
type Sender = mpsc::Sender<Event>;
unsafe extern "C" fn signal(_: Handle, _: i64, data: *const u8, len: usize, ctx: Handle) {
    if !data.is_null() && (1..=65536).contains(&len) {
        let data = unsafe { std::slice::from_raw_parts(data, len) }.to_vec();
        let _ = unsafe { &*ctx.cast::<Sender>() }.try_send(Event::Signal(data));
    }
}
unsafe extern "C" fn state(_: Handle, _: i64, info: Connection, ctx: Handle) {
    let _ = unsafe { &*ctx.cast::<Sender>() }.try_send(Event::State(info.state));
}

pub struct Engine {
    api: &'static Api,
    handle: Handle,
    id: i64,
    _sender: Box<Sender>,
    speaker: microphone::Speaker,
}
// Exclusive per-call owner; the C API dispatches events on its own worker.
unsafe impl Send for Engine {}
impl Drop for Engine {
    fn drop(&mut self) {
        // The destructor stops connections and joins the callback thread before the box drops.
        unsafe { (self.api.instance_destroy)(self.handle) }
    }
}
impl Engine {
    pub fn new(id: i64, tx: Sender) -> Result<Self> {
        let api = api()?;
        let handle = unsafe { (api.instance_create)() };
        if handle.is_null() {
            return Err(error("Cannot initialize NTgCalls"));
        }
        let sender = Box::new(tx);
        let ctx = std::ptr::from_ref(&*sender).cast_mut().cast();
        let engine = Self {
            api,
            handle,
            id,
            _sender: sender,
            speaker: Default::default(),
        };
        unsafe {
            check((api.on_signaling_data_callback)(handle, signal, ctx))?;
            check((api.on_connection_change_callback)(handle, state, ctx))?;
            check((api.create_p2p_call)(handle, id))?;
        }
        Ok(engine)
    }
    pub fn protocol(&self) -> Result<enums::PhoneCallProtocol> {
        let mut p = Protocol::default();
        unsafe {
            check((self.api.get_protocol)(&mut p))?;
            let versions = if !p.versions.is_null() && (1..=64).contains(&p.len) {
                std::slice::from_raw_parts(p.versions, p.len)
                    .iter()
                    .filter(|v| !v.is_null())
                    .map(|v| CStr::from_ptr(*v).to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            let protocol = types::PhoneCallProtocol {
                min_layer: p.min,
                max_layer: p.max,
                udp_p2p: p.p2p,
                udp_reflector: p.reflector,
                library_versions: versions,
            };
            (self.api.protocol_free)(&mut p);
            if protocol.library_versions.is_empty() {
                return Err(error("No voice protocols"));
            }
            Ok(protocol.into())
        }
    }
    pub fn init(&self, config: types::messages::DhConfig, hash: Option<&[u8]>) -> Result<Vec<u8>> {
        let dh = Dh {
            g: config.g,
            p: config.p.as_ptr(),
            p_len: config.p.len(),
            random: config.random.as_ptr(),
            random_len: config.random.len(),
        };
        let (ptr, size) = hash.map_or((null(), 0), |h| (h.as_ptr(), h.len()));
        let (mut out, mut len) = (null(), 0);
        unsafe {
            check((self.api.init_exchange)(
                self.handle,
                self.id,
                dh,
                ptr,
                size,
                &mut out,
                &mut len,
            ))?;
            let valid = if hash.is_some() {
                (248..=256).contains(&len)
            } else {
                len == 32
            };
            let bytes =
                (!out.is_null() && valid).then(|| std::slice::from_raw_parts(out, len).to_vec());
            (self.api.bytes_free)(out);
            bytes.ok_or_else(|| error("Invalid DH response"))
        }
    }
    pub fn exchange(&self, key: &[u8], fingerprint: i64) -> Result<(i64, Vec<u8>)> {
        if !(248..=256).contains(&key.len()) {
            return Err(error("Invalid DH key"));
        }
        let mut auth = Auth::default();
        unsafe {
            check((self.api.exchange_keys)(
                self.handle,
                self.id,
                key.as_ptr(),
                key.len(),
                fingerprint,
                &mut auth,
            ))?;
            let result = (!auth.ga.is_null() && (248..=256).contains(&auth.len)).then(|| {
                (
                    auth.fingerprint,
                    std::slice::from_raw_parts(auth.ga, auth.len).to_vec(),
                )
            });
            (self.api.auth_params_free)(&mut auth);
            result.ok_or_else(|| error("Invalid key exchange"))
        }
    }
    fn devices(&self, input: bool) -> Result<microphone::Devices> {
        let mut list = MediaDevices::default();
        unsafe {
            check((self.api.get_media_devices)(&mut list))?;
            let (ptr, len) = if input {
                (list.microphone, list.microphone_len)
            } else {
                (list.speaker, list.speaker_len)
            };
            let devices = if ptr.is_null() || len > 4096 {
                Vec::new()
            } else {
                microphone::endpoints(
                    input,
                    std::slice::from_raw_parts(ptr, len)
                        .iter()
                        .filter_map(|info| {
                            if info.name.is_null() || info.metadata.is_null() {
                                return None;
                            }
                            Some((
                                CStr::from_ptr(info.name).to_str().ok()?,
                                CStr::from_ptr(info.metadata).to_str().ok()?,
                            ))
                        }),
                )
            };
            (self.api.media_devices_free)(&mut list);
            Ok(devices)
        }
    }

    fn route(&self, input: bool, uid: Option<&str>) -> Result<()> {
        let data = match uid {
            None => {
                return unsafe {
                    check((self.api.set_stream_sources)(
                        self.handle,
                        self.id,
                        1,
                        Media::default(),
                    ))
                };
            }
            Some("") => {
                serde_json::json!({"is_microphone":input,"index":0,"uid":"","automatic_restart":true})
            }
            Some(uid) => microphone::by_uid(&self.devices(input)?, uid)
                .cloned()
                .ok_or_else(|| error(&crate::tr!("Audio device unavailable")))?,
        };
        let metadata =
            CString::new(data.to_string()).map_err(|_| error("Invalid device metadata"))?;
        let audio = Audio {
            source: 4,
            rate: 48000,
            channels: 1,
            input: metadata.as_ptr(),
            keep_open: false,
        };
        // Both modes address the microphone track; playback writes the peer's audio.
        let media = Media {
            microphone: &audio,
            ..Default::default()
        };
        unsafe {
            check((self.api.set_stream_sources)(
                self.handle,
                self.id,
                i32::from(!input),
                media,
            ))
        }
    }

    pub fn audio(&mut self, action: AudioAction) -> Result<Choices> {
        match action {
            AudioAction::Devices { input } => {
                return Ok(self
                    .devices(input)?
                    .into_iter()
                    .map(|(name, data)| (name, data["uid"].as_str().unwrap().to_owned()))
                    .collect());
            }
            AudioAction::Select { input: true, uid } => self.route(true, Some(&uid))?,
            AudioAction::Select { input: false, uid } => {
                let next = microphone::Speaker {
                    uid,
                    muted: self.speaker.muted,
                };
                self.route(false, next.playback())?;
                self.speaker = next;
            }
            AudioAction::Mute { input: true, muted } => {
                let op = if muted {
                    self.api.mute
                } else {
                    self.api.unmute
                };
                let mut changed = false;
                unsafe {
                    check(op(self.handle, self.id, &mut changed))?;
                }
                if !changed {
                    return Err(error(&crate::tr!("Call service unavailable")));
                }
            }
            AudioAction::Mute {
                input: false,
                muted,
            } => {
                let next = microphone::Speaker {
                    uid: self.speaker.uid.clone(),
                    muted,
                };
                self.route(false, next.playback())?;
                self.speaker = next;
            }
        }
        Ok(Vec::new())
    }
    pub fn connect(&self, call: types::PhoneCall, microphone: &str) -> Result<String> {
        let mut strings = Vec::new();
        let mut string = |s: &str| -> Result<*const c_char> {
            let c = CString::new(s).map_err(|_| error("Invalid call parameter"))?;
            let p = c.as_ptr();
            strings.push(c);
            Ok(p)
        };
        let mut servers = Vec::new();
        for c in &call.connections {
            let mut server = Server {
                id: c.id() as u64,
                ip: string(&c.ip())?,
                ipv6: string(&c.ipv6())?,
                port: u16::try_from(c.port())
                    .ok()
                    .filter(|p| *p != 0)
                    .ok_or_else(|| error("Invalid relay port"))?,
                ..Default::default()
            };
            match c {
                enums::PhoneConnection::Connection(v) => {
                    if v.peer_tag.len() != 16 {
                        return Err(error("Invalid relay tag"));
                    }
                    server.tcp = v.tcp;
                    server.tag = v.peer_tag.as_ptr();
                    server.len = v.peer_tag.len();
                }
                enums::PhoneConnection::Webrtc(v) => {
                    server.username = string(&v.username)?;
                    server.password = string(&v.password)?;
                    server.turn = v.turn;
                    server.stun = v.stun;
                }
            }
            servers.push(server);
        }
        let enums::PhoneCallProtocol::Protocol(p) = call.protocol;
        let versions = p
            .library_versions
            .iter()
            .map(|v| string(v))
            .collect::<Result<Vec<_>>>()?;
        if servers.is_empty() || versions.is_empty() {
            return Err(error("No voice relay or protocol"));
        }
        let custom = match call.custom_parameters {
            Some(enums::DataJson::Json(j)) => string(&j.data)?,
            None => null(),
        };
        unsafe {
            let mut emojis = null();
            check((self.api.get_emojis_fingerprint)(
                self.handle,
                self.id,
                &mut emojis,
            ))?;
            if emojis.is_null() {
                return Err(error("Missing call fingerprint"));
            }
            let fingerprint = CStr::from_ptr(emojis).to_string_lossy().into_owned();
            (self.api.string_free)(emojis);
            if microphone.is_empty() {
                self.route(true, Some(""))?;
            } else {
                let device =
                    microphone::resolve(microphone, self.devices(true)?).ok_or_else(|| {
                        error(&crate::tr!(
                            "Microphone unavailable or ambiguous. Choose another in settings."
                        ))
                    })?;
                self.route(true, device["uid"].as_str())?;
            }
            self.route(false, self.speaker.playback())?;
            check((self.api.connect_p2p)(
                self.handle,
                self.id,
                servers.as_ptr(),
                servers.len(),
                versions.as_ptr(),
                versions.len(),
                call.p2p_allowed,
                custom,
            ))?;
            Ok(fingerprint)
        }
    }
    pub fn receive(&self, data: &[u8]) -> Result<()> {
        unsafe {
            check((self.api.send_signaling_data)(
                self.handle,
                self.id,
                data.as_ptr(),
                data.len(),
            ))
        }
    }
}

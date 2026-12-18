//! NTgCalls v3.0.7, include/ntgcalls.h (Windows x64 and macOS arm64).
use std::ffi::{c_char, c_void};

#[repr(C)]
pub struct Dh {
    pub g: i32,
    pub p: *const u8,
    pub p_len: usize,
    pub random: *const u8,
    pub random_len: usize,
}
#[repr(C)]
#[derive(Default)]
pub struct Auth {
    pub fingerprint: i64,
    pub ga: *const u8,
    pub len: usize,
}
#[repr(C)]
#[derive(Default)]
pub struct Protocol {
    pub min: i32,
    pub max: i32,
    pub p2p: bool,
    pub reflector: bool,
    pub versions: *const *const c_char,
    pub len: usize,
}
#[repr(C)]
pub struct DeviceInfo {
    pub name: *const c_char,
    pub metadata: *const c_char,
}
#[repr(C)]
#[derive(Default)]
pub struct MediaDevices {
    pub microphone: *const DeviceInfo,
    pub microphone_len: usize,
    pub speaker: *const DeviceInfo,
    pub speaker_len: usize,
    pub camera: *const DeviceInfo,
    pub camera_len: usize,
    pub screen: *const DeviceInfo,
    pub screen_len: usize,
}
#[repr(C)]
pub struct Audio {
    pub source: i32,
    pub rate: u32,
    pub channels: u8,
    pub input: *const c_char,
    pub keep_open: bool,
}
#[repr(C)]
#[derive(Default)]
pub struct Media {
    pub microphone: *const Audio,
    pub speaker: *const Audio,
    pub camera: *const c_void,
    pub screen: *const c_void,
}
#[repr(C)]
#[derive(Default)]
pub struct Server {
    pub id: u64,
    pub ip: *const c_char,
    pub ipv6: *const c_char,
    pub port: u16,
    pub username: *const c_char,
    pub password: *const c_char,
    pub turn: bool,
    pub stun: bool,
    pub tcp: bool,
    pub tag: *const u8,
    pub len: usize,
}
#[repr(C)]
pub struct Connection {
    pub state: i32,
    pub kind: i32,
}

#[test]
fn win64_release_layout() {
    use std::mem::{offset_of, size_of};
    assert_eq!(size_of::<DeviceInfo>(), 16);
    assert_eq!(size_of::<MediaDevices>(), 64);
    assert_eq!(offset_of!(MediaDevices, microphone_len), 8);
    assert_eq!(size_of::<Dh>(), 40);
    assert_eq!(size_of::<Auth>(), 24);
    assert_eq!(size_of::<Protocol>(), 32);
    assert_eq!(size_of::<Audio>(), 32);
    assert_eq!(size_of::<Media>(), 32);
    assert_eq!(size_of::<Server>(), 72);
    assert_eq!(offset_of!(Server, tag), 56);
    assert_eq!(size_of::<Connection>(), 8);
}

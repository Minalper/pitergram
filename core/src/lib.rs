//! Everything Oxigram does that does not depend on a window toolkit: the
//! MTProto connection and login (grammers), the SQLite cache, chats,
//! messages, media and live updates. The native window (`native/`) is a thin
//! front end over this crate.

pub mod actions;
pub mod bot_commands;
#[cfg(windows)]
pub mod calls;
pub mod chats;
pub mod config;
pub mod downloads;
pub mod group_admin;
pub mod invite_bot;
pub mod profile_tools;
pub mod network_audit;
pub mod polls;
pub mod error;
pub mod i18n;
pub mod login;
pub mod markup;
pub mod media;
pub mod mem;
pub mod proxy;
mod proxy_http;
mod proxy_mt;
mod proxy_ws;
pub mod scheduled;
pub mod service;
pub mod store;
pub mod stories;
pub mod tg;
pub use tg::space;
pub mod timing;
pub mod update;
pub mod updates;
pub mod vault;

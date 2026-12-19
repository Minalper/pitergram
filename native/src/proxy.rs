//! The proxy window: reachable from the first screen (before the API keys,
//! which can only be checked by connecting) and from the settings.

use oxigram_core::proxy::ProxyConfig;
use oxigram_core::tr;
use slint::SharedString;

use crate::{AppWindow, format, login_step, run, tg, ui};

pub fn wire(window: &AppWindow) {
    window.on_open_proxy(|| {
        let Some(ui) = unlocked() else { return };
        ui.set_proxy_epoch(ui.get_proxy_epoch().wrapping_add(1));
        let config = tg().proxy();
        ui.set_proxy_enabled(config.enabled || config.kind.is_empty());
        ui.set_proxy_kind(if config.kind.is_empty() { "socks5".into() } else { config.kind.clone().into() });
        ui.set_proxy_host(config.host.clone().into());
        ui.set_proxy_port(if config.port == 0 { SharedString::new() } else { config.port.to_string().into() });
        ui.set_proxy_user(config.username.clone().into());
        ui.set_proxy_pass(config.password.clone().into());
        ui.set_proxy_secret(config.secret.clone().into());
        let previous = if config.is_websocket() { &config.previous_kind } else { &config.kind };
        ui.set_proxy_previous_kind(match previous.as_str() {
            "http" | "mtproto" => previous.as_str().into(),
            _ => "socks5".into(),
        });
        ui.set_proxy_status(if config.enabled && !config.active() {
            tr!("Invalid proxy settings. Direct connection blocked.").into()
        } else { SharedString::new() });
        ui.set_proxy_status_ok(false);
        ui.set_proxy_busy(false);
        ui.set_proxy_open(true);
    });
    window.on_proxy_check(|| {
        let Some(window) = unlocked().filter(|w| w.get_proxy_open()) else { return };
        let epoch = window.get_proxy_epoch();
        let mut config = from_ui(&window);
        config.enabled = true;
        window.set_proxy_busy(true);
        window.set_proxy_status_ok(false);
        window.set_proxy_status(tr!("Checking…").into());
        run(async move { oxigram_core::proxy::check(&config).await }, move |result| {
            let Some(ui) = current(epoch) else { return };
            ui.set_proxy_busy(false);
            match result {
                Ok(took) => {
                    ui.set_proxy_status_ok(true);
                    ui.set_proxy_status(tr!("Works, Telegram is reachable ({} ms)", took.as_millis()).into());
                }
                Err(err) => ui.set_proxy_status(proxy_error(&err.code, &format::error(&err)).into()),
            }
        });
    });
    window.on_proxy_save(|| {
        let Some(window) = unlocked().filter(|w| w.get_proxy_open()) else { return };
        let epoch = window.get_proxy_epoch();
        let config = from_ui(&window);
        if let Err(err) = config.validate() {
            window.set_proxy_status_ok(false);
            window.set_proxy_status(proxy_error(&err.code, &format::error(&err)).into());
            return;
        }
        window.set_proxy_busy(true);
        run(async move { tg().set_proxy(config).await }, move |result| {
            let Some(ui) = unlocked() else { return };
            if ui.get_proxy_epoch() != epoch {
                show_summary(&ui);
                return;
            }
            ui.set_proxy_busy(false);
            match result {
                Ok(()) => {
                    clear(&ui);
                    show_summary(&ui);
                    crate::menus::toast(tr!("Proxy saved"));
                    // Reconnect through the new route (also refreshes the login screen).
                    login_step(async { tg().state().await });
                }
                Err(err) => {
                    ui.set_proxy_status_ok(false);
                    show_summary(&ui);
                    if !ui.get_proxy_open() { crate::menus::toast(format::error(&err)); }
                    ui.set_proxy_status(format::error(&err).into());
                }
            }
        });
    });
    show_summary(window);
}

fn unlocked() -> Option<AppWindow> {
    ui().filter(|w| w.get_stage() != "locked" && !tg().is_locked())
}

fn current(epoch: i32) -> Option<AppWindow> {
    unlocked().filter(|w| w.get_proxy_open() && w.get_proxy_epoch() == epoch)
}

pub fn clear(ui: &AppWindow) {
    ui.set_proxy_open(false);
    ui.set_proxy_summary(Default::default());
    ui.set_proxy_blocks_calls(true);
    ui.set_proxy_busy(false);
    ui.set_proxy_host(Default::default());
    ui.set_proxy_port(Default::default());
    ui.set_proxy_user(Default::default());
    ui.set_proxy_pass(Default::default());
    ui.set_proxy_secret(Default::default());
    ui.set_proxy_status(Default::default());
}

/// "Off" or "SOCKS5 · host:port" in the settings.
pub fn show_summary(ui: &AppWindow) {
    let config = tg().proxy();
    ui.set_proxy_blocks_calls(!config.allows_calls());
    if tg().is_locked() {
        ui.set_proxy_summary(Default::default());
        return;
    }
    let text = if config.active() && config.is_websocket() {
        tr!("Bypass blocking (WebSocket)")
    } else if config.active() {
        let kind = match config.kind.as_str() { "http" => "HTTP", "mtproto" => "MTProto", _ => "SOCKS5" };
        format!("{kind} · {}:{}", config.host.trim(), config.port)
    } else if config.enabled {
        tr!("Invalid proxy settings")
    } else {
        tr!("Off")
    };
    ui.set_proxy_summary(text.into());
}

pub(super) fn from_ui(ui: &AppWindow) -> ProxyConfig {
    let kind = ui.get_proxy_kind().to_string();
    let previous_kind = if kind == "websocket" { ui.get_proxy_previous_kind().to_string() } else { String::new() };
    let mt = kind == "mtproto" || previous_kind == "mtproto";
    ProxyConfig {
        enabled: ui.get_proxy_enabled(),
        kind,
        previous_kind,
        host: ui.get_proxy_host().trim().to_owned(),
        port: ui.get_proxy_port().trim().parse().unwrap_or(0),
        username: if mt { String::new() } else { ui.get_proxy_user().trim().to_owned() },
        password: if mt { String::new() } else { ui.get_proxy_pass().to_string() },
        secret: if mt { ui.get_proxy_secret().trim().to_owned() } else { String::new() },
    }
}

fn proxy_error(code: &str, fallback: &str) -> String {
    match code {
        "PROXY_UNSUPPORTED" => tr!("Invalid proxy settings"),
        "PROXY_SECRET_INVALID" => tr!("Use 32 hex digits, optionally prefixed with dd."),
        "PROXY_FAILED" if fallback.contains("MTProxy") => tr!("Check the MTProxy address, port and secret."),
        "PROXY_HOST_INVALID" => tr!("Check the proxy address."),
        "PROXY_PORT_INVALID" => tr!("The port is a number from 1 to 65535."),
        "PROXY_TIMEOUT" => tr!("The proxy did not answer within 10 seconds."),
        "PROXY_FAILED" if fallback.contains("WebSocket") || fallback.contains("kws") => {
            tr!("Telegram web addresses are unreachable: {}", fallback)
        }
        "PROXY_UNREACHABLE" => tr!("The proxy is unreachable: check the address and port."),
        "PROXY_AUTH" => tr!("The proxy did not accept the username or password."),
        "PROXY_FAILED" => tr!("Could not connect through the proxy: {}", fallback),
        _ => fallback.to_owned(),
    }
}

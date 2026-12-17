use oxigram_core::{network_audit, tr};
use slint::winit_030::winit::{
    event::WindowEvent,
    keyboard::{KeyCode, ModifiersState, PhysicalKey},
};

pub fn wire(ui: &crate::AppWindow) {
    ui.on_emergency_exit(|| emergency_exit());
    ui.on_audit_peers(|| {
        let Some(ui) = crate::ui() else {
            return Default::default();
        };
        if !ui.get_proxy_open()
            || ui.get_stage() == "locked"
            || ui.get_space_open()
            || crate::tg().is_locked()
        {
            return Default::default();
        }
        match network_audit::snapshot() {
            Ok(peers) if peers.is_empty() => tr!("No connected TCP peers").into(),
            Ok(peers) => peers
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n")
                .into(),
            Err(_) => tr!("TCP snapshot unavailable").into(),
        }
    });
}

// Use the tray's existing event filter so text fields and lock screens cannot swallow the shortcut.
pub fn hotkey() -> impl FnMut(&WindowEvent) {
    let mut armed = false;
    move |event| match event {
        WindowEvent::Focused(false) => armed = false,
        WindowEvent::ModifiersChanged(keys) => {
            armed = keys.state() == (ModifiersState::CONTROL | ModifiersState::SHIFT)
        }
        WindowEvent::KeyboardInput {
            event,
            is_synthetic: false,
            ..
        } if armed
            && event.state.is_pressed()
            && !event.repeat
            && event.physical_key == PhysicalKey::Code(KeyCode::KeyK) =>
        {
            emergency_exit()
        }
        _ => {}
    }
}

fn emergency_exit() -> ! {
    // Skip tray handling, pending tasks and account-switch relaunch.
    std::process::exit(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emergency_exit_stops_the_process_without_unwinding() {
        const CHILD: &str = "PITERGRAM_TEST_EMERGENCY_CHILD";
        if std::env::var_os(CHILD).is_some() {
            struct Unwind;
            impl Drop for Unwind {
                fn drop(&mut self) {
                    std::process::exit(42);
                }
            }
            let _guard = Unwind;
            emergency_exit();
        }
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("emergency_exit_stops_the_process_without_unwinding")
            .env(CHILD, "1")
            .status()
            .unwrap();
        assert_eq!(result.code(), Some(0));
    }
}

use crate::{AppWindow, FarmView, settings, tg, with_app};
use chrono::{Datelike, Local};
use slint::ComponentHandle;
use std::io;

#[path = "farm_field.rs"]
mod field;

fn update(action: &str) -> io::Result<FarmView> {
    let owner = with_app(|a| a.me_id)
        .filter(|id| *id > 0)
        .ok_or(io::ErrorKind::PermissionDenied)?;
    let file = field::path(settings::dir().ok_or(io::ErrorKind::NotFound)?, owner);
    let mut f = field::Field::load(&file)?;
    let day = Local::now().num_days_from_ce();
    if f.act(action, day) {
        f.save(&file)?;
    }
    Ok(FarmView {
        coins: f.coins,
        seeds: f.seeds,
        potatoes: f.potatoes,
        stage: f.stage,
        watered: f.watered >= day,
        ready: true,
    })
}

pub fn wire(ui: &AppWindow) {
    let weak = ui.as_weak();
    ui.on_farm_action(move |action| {
        let Some(ui) = weak.upgrade() else {
            return FarmView::default();
        };
        if !ui.get_jokes_allowed() || ui.get_joke() != "farm" || tg().is_locked() {
            return FarmView::default();
        }
        update(&action).unwrap_or_default()
    });
}

pub fn clear(ui: &AppWindow) {
    if ui.get_joke() == "farm" {
        ui.invoke_clear_jokes();
    }
}

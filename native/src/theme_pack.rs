//! Session-only theme overrides. See tests::SAMPLE for the complete JSON format.
use serde::Deserialize;
use std::io::Read;

const LIMIT: u64 = 4096;

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Icons {
    Classic,
    Rounded,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pack {
    font_family: String,
    spacing_px: u8,
    transition_ms: u16,
    icons: Icons,
    #[serde(deserialize_with = "color")]
    accent: u32,
    #[serde(deserialize_with = "color")]
    surface_tint: u32,
}

fn color<'de, D: serde::Deserializer<'de>>(input: D) -> Result<u32, D::Error> {
    let value = String::deserialize(input)?;
    value
        .strip_prefix('#')
        .filter(|hex| hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
        .and_then(|hex| u32::from_str_radix(hex, 16).ok())
        .map(|rgb| 0xff000000 | rgb)
        .ok_or_else(|| serde::de::Error::custom("expected #RRGGBB"))
}

fn parse(input: impl Read) -> Option<Pack> {
    let mut bytes = Vec::new();
    if input.take(LIMIT + 1).read_to_end(&mut bytes).ok()? as u64 > LIMIT {
        return None;
    }
    let pack: Pack = serde_json::from_slice(&bytes).ok()?;
    let family = &pack.font_family;
    (!family.trim().is_empty()
        && family.len() <= 96
        && family
            .chars()
            .all(|c| c.is_alphanumeric() || " -_".contains(c))
        && (4..=24).contains(&pack.spacing_px)
        && pack.transition_ms <= 500)
        .then_some(pack)
}

pub(crate) fn wire(ui: &crate::AppWindow) {
    use crate::Theme;
    use slint::{Color, ComponentHandle};
    let weak = ui.as_weak();
    ui.global::<Theme>().on_pick_pack(move |reset| {
        let Some(ui) = weak.upgrade() else { return };
        let theme = ui.global::<Theme>();
        theme.set_pack_error(false);
        if reset {
            theme.set_pack_active(false);
            crate::settings::apply_look(&ui);
            return;
        }
        let Some(path) = rfd::FileDialog::new()
            .add_filter("JSON", &["json"])
            .pick_file()
        else {
            return;
        };
        let Some(pack) = path
            .is_file()
            .then(|| std::fs::File::open(path).ok())
            .flatten()
            .and_then(parse)
        else {
            theme.set_pack_error(true);
            return;
        };
        theme.set_pack_family(pack.font_family.into());
        theme.set_pack_accent(Color::from_argb_encoded(pack.accent));
        theme.set_pack_tint(Color::from_argb_encoded(pack.surface_tint));
        theme.set_pack_spacing(pack.spacing_px.into());
        theme.set_pack_transition(pack.transition_ms.into());
        theme.set_pack_rounded(matches!(pack.icons, Icons::Rounded));
        theme.set_pack_active(true);
        theme.set_family(theme.get_pack_family());
        theme.set_accent(theme.get_pack_accent());
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r##"{
        "font_family": "Open Sans",
        "spacing_px": 14,
        "transition_ms": 90,
        "icons": "rounded",
        "accent": "#4580C0",
        "surface_tint": "#336699"
    }"##;

    #[test]
    fn sample_pack() {
        let pack = parse(SAMPLE.as_bytes()).unwrap();
        assert_eq!(pack.accent, 0xff4580c0);
        assert_eq!(pack.surface_tint, 0xff336699);
        assert_eq!(pack.font_family, "Open Sans");
        assert!(matches!(pack.icons, Icons::Rounded));
    }

    #[test]
    fn rejects_unsafe_or_invalid_pack() {
        for (from, to) in [
            ("Open Sans", "../font"),
            ("Open Sans", " "),
            ("rounded", "http://host"),
            ("14", "25"),
            ("14", "0"),
            ("90", "501"),
            ("90", "-1"),
            ("#4580C0", "#+00000"),
            ("#336699", "#fff"),
            ("{", r#"{"script":"run","#),
            ("{", r#"{"spacing_px":8,"#),
        ] {
            assert!(parse(SAMPLE.replace(from, to).as_bytes()).is_none(), "{to}");
        }
        assert!(parse(format!("{SAMPLE}{}", " ".repeat(4096)).as_bytes()).is_none());
    }
}

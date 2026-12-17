use serde_json::Value;

// CPAL 0.16 exposes the WASAPI friendly name, not the endpoint ID.
pub fn resolve<'a>(
    name: &str,
    devices: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Option<Value> {
    let mut selected = None;
    for (label, metadata) in devices {
        if label != name {
            continue;
        }
        let mut data: Value = serde_json::from_str(metadata).ok()?;
        // NTgCalls 3.0.7 reserves 0/1 for console/communications regardless of uid.
        if i32::try_from(data["index"].as_u64()?).ok()? < 2 {
            continue;
        }
        let uid = data["uid"].as_str()?;
        if selected.is_some()
            || data["is_microphone"] != true
            || uid.is_empty()
            || uid.contains('\0')
        {
            return None;
        }
        // Restart on disconnect can switch a pinned device to the system default.
        data["automatic_restart"] = false.into();
        selected = Some(data);
    }
    selected
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_physical_input_not_default_alias_or_position() {
        let alias = r#"{"is_microphone":true,"index":1,"uid":"default","automatic_restart":true}"#;
        let real = r#"{"is_microphone":true,"index":7,"uid":"{0.0.1.00000000}.{abc}","automatic_restart":true}"#;
        let devices = [("USB", alias), ("USB", real), ("Other", real)];
        let input = resolve("USB", devices).unwrap();
        assert_eq!(input["index"], 7);
        assert_eq!(input["uid"], "{0.0.1.00000000}.{abc}");
        assert_eq!(input["automatic_restart"], false);
        assert!(resolve("Missing", devices).is_none());
        assert!(resolve("USB", [("USB", real); 2]).is_none());
        for invalid in [
            alias,
            "{}",
            "bad",
            &real.replace("true", "false"),
            &real.replace(":7", ":4294967296"),
            &real.replace("{0.0.1.00000000}.{abc}", ""),
        ] {
            assert!(resolve("USB", [("USB", invalid)]).is_none());
        }
    }
}

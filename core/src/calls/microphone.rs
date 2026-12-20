use serde_json::Value;

pub type Devices = Vec<(String, Value)>;

pub fn endpoints<'a>(
    input: bool,
    devices: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Devices {
    devices
        .into_iter()
        .filter_map(|(label, metadata)| {
            let mut data: Value = serde_json::from_str(metadata).ok()?;
            let uid = data["uid"].as_str()?;
            // NTgCalls 3.0.7 CoreAudio emits only uid and is_microphone; WASAPI reserves 0/1.
            if cfg!(windows) || data.get("index").is_some() {
                let index = i32::try_from(data["index"].as_u64()?).ok()?;
                if cfg!(windows) && index < 2 {
                    return None;
                }
            }
            if uid == "default"
                || data["is_microphone"] != input
                || label.is_empty()
                || uid.is_empty()
                || uid.contains('\0')
            {
                return None;
            }
            // Restart on disconnect can switch a pinned device to the system default.
            data["automatic_restart"] = false.into();
            Some((label.to_owned(), data))
        })
        .collect()
}

pub fn by_uid<'a>(devices: &'a Devices, uid: &str) -> Option<&'a Value> {
    devices
        .iter()
        .find(|(_, data)| data["uid"] == uid)
        .map(|(_, data)| data)
}

// CPAL exposes only the friendly name for the initial microphone preference.
pub fn resolve(name: &str, devices: Devices) -> Option<Value> {
    let mut matches = devices.into_iter().filter(|(label, _)| label == name);
    let (_, data) = matches.next()?;
    matches.next().is_none().then_some(data)
}

#[derive(Default)]
pub struct Speaker {
    pub uid: String,
    pub muted: bool,
}
impl Speaker {
    pub fn playback(&self) -> Option<&str> {
        (!self.muted).then_some(&self.uid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn core_audio_endpoints_have_no_index_but_wasapi_requires_one() {
        for input in [true, false] {
            let data = format!(r#"{{"is_microphone":{input},"uid":"BuiltIn"}}"#);
            let devices = endpoints(input, [("Built-in", data.as_str())]);
            assert_eq!(by_uid(&devices, "BuiltIn").is_some(), !cfg!(windows));
            assert!(endpoints(!input, [("Built-in", data.as_str())]).is_empty());
        }
    }

    #[test]
    fn physical_first_device_is_not_a_wasapi_alias_on_mac() {
        let data = r#"{"is_microphone":true,"index":0,"uid":"BuiltInMic"}"#;
        assert_eq!(endpoints(true, [("Mic", data)]).is_empty(), cfg!(windows));
    }

    #[test]
    fn changing_muted_speaker_does_not_open_playback_until_unmute() {
        let mut speaker = Speaker::default();
        speaker.muted = true;
        speaker.uid = "usb".into();
        assert_eq!(speaker.playback(), None);
        speaker.muted = false;
        assert_eq!(speaker.playback(), Some("usb"));
        assert_eq!(Speaker::default().playback(), Some(""));
    }

    #[test]
    fn speaker_is_pinned_by_uid_even_if_labels_repeat_or_indices_move() {
        let data = r#"{"is_microphone":false,"index":4,"uid":"a"}"#;
        let other = data.replace("\"a\"", "\"b\"");
        let devices = [("USB", data), ("USB", other.as_str())];
        let outputs = endpoints(false, devices);
        assert_eq!(outputs.len(), 2);
        assert!(endpoints(true, devices).is_empty());
        let moved = data.replace(":4", ":8");
        let current = endpoints(false, [("USB", moved.as_str())]);
        let selected = by_uid(&current, "a").unwrap();
        assert_eq!(selected["index"], 8);
        assert_eq!(selected["automatic_restart"], false);
        assert!(by_uid(&current, "b").is_none());
    }

    #[test]
    fn resolve_physical_input_not_default_alias_or_position() {
        let alias = r#"{"is_microphone":true,"index":1,"uid":"default","automatic_restart":true}"#;
        let real = r#"{"is_microphone":true,"index":7,"uid":"{0.0.1.00000000}.{abc}","automatic_restart":true}"#;
        let devices = [("USB", alias), ("USB", real), ("Other", real)];
        let devices = endpoints(true, devices);
        let input = resolve("USB", devices.clone()).unwrap();
        assert_eq!(input["index"], 7);
        assert_eq!(input["uid"], "{0.0.1.00000000}.{abc}");
        assert_eq!(input["automatic_restart"], false);
        assert!(resolve("Missing", devices).is_none());
        assert!(resolve("USB", endpoints(true, [("USB", real); 2])).is_none());
        for invalid in [
            alias,
            "{}",
            "bad",
            &real.replace("true", "false"),
            &real.replace(":7", ":4294967296"),
            &real.replace("{0.0.1.00000000}.{abc}", ""),
        ] {
            assert!(resolve("USB", endpoints(true, [("USB", invalid)])).is_none());
        }
    }
}

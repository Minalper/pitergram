// CPAL device order is not NTgCalls device order. Only unique names can be shared.
fn unique<T>(devices: impl IntoIterator<Item = (String, T)>) -> Vec<(String, T)> {
    let mut names = std::collections::BTreeMap::new();
    for (name, device) in devices {
        if !name.trim().is_empty() {
            names
                .entry(name)
                .and_modify(|v| *v = None)
                .or_insert(Some(device));
        }
    }
    names
        .into_iter()
        .filter_map(|(name, device)| Some((name, device?)))
        .collect()
}

#[cfg(windows)]
pub fn available() -> Vec<(String, cpal::Device)> {
    use cpal::traits::{DeviceTrait, HostTrait};
    let Ok(inputs) = cpal::default_host().input_devices() else {
        return Vec::new();
    };
    unique(inputs.filter_map(|device| Some((device.name().ok()?, device))))
}

#[test]
fn ambiguous_inputs_are_not_selectable() {
    let devices = unique(
        [("Mic", 1), ("Мікрофон", 2), ("Mic", 3), ("", 4), ("Mic", 5)]
            .map(|(name, id)| (name.to_owned(), id)),
    );
    assert_eq!(devices, [("Мікрофон".to_owned(), 2)]);
}

pub const ACCENTS: [(u32, u32); 6] = [
    (0x1768bd, 0x71baff),
    (0x6750bd, 0xb7a1ff),
    (0x00766a, 0x55dbbf),
    (0x427225, 0xa8d87b),
    (0xa34c10, 0xffb776),
    (0xb23263, 0xff94b7),
];

pub fn selected(index: i32) -> usize {
    if (index as usize) < ACCENTS.len() { index as usize } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(rgb: u32) -> f64 {
        let channel = |shift: u32| {
            let v = ((rgb >> shift) & 255) as f64 / 255.0;
            if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
    }

    #[test]
    fn accents_keep_button_text_readable() {
        for &(day, night) in &ACCENTS {
            assert!(1.05 / (0.05 + luminance(day)) >= 4.5);
            assert!((0.05 + luminance(night)) / (0.05 + luminance(0x06121f)) >= 4.5);
        }
        assert_eq!(selected(-1), 0);
        assert_eq!(selected(ACCENTS.len() as i32), 0);
    }
}

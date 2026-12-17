pub const PHOTO: usize = 2 * 1024 * 1024;
pub const VIDEO: usize = 12 * 1024 * 1024;

pub fn allowed(bytes: usize, video_size: Option<usize>) -> bool {
    bytes > 0
        && match video_size {
            Some(expected) => bytes == expected && bytes <= VIDEO,
            None => bytes <= PHOTO,
        }
}

#[test]
fn reject_oversized_and_truncated_media() {
    assert!(!allowed(0, None));
    assert!(allowed(300, None));
    assert!(!allowed(2_097_153, None));
    assert!(!allowed(300, Some(301)));
    assert!(allowed(300, Some(300)));
    assert!(!allowed(12_582_913, Some(12_582_913)));
}

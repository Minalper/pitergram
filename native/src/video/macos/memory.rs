//! Serve the downloaded MP4 directly to AVFoundation, without a file or server.
use super::{Options, Player, play_item};
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, ProtocolObject},
};
use objc2_av_foundation::{
    AVAssetReferenceRestrictions, AVAssetResourceLoader, AVAssetResourceLoaderDelegate,
    AVAssetResourceLoadingRequest, AVPlayerItem, AVURLAsset, AVURLAssetReferenceRestrictionsKey,
};
use objc2_foundation::{
    NSData, NSDictionary, NSNumber, NSObject, NSObjectProtocol, NSString, NSURL, NSUUID,
};

fn requested(bytes: &[u8], offset: i64, length: isize, to_end: bool) -> Option<&[u8]> {
    let rest = bytes.get(usize::try_from(offset).ok()?..)?;
    if to_end {
        Some(rest)
    } else {
        Some(&rest[..rest.len().min(usize::try_from(length).ok()?)])
    }
}

define_class!(
    #[unsafe(super = NSObject)]
    #[name = "PitergramStorySource"]
    #[ivars = Vec<u8>]
    pub(super) struct StorySource;

    unsafe impl NSObjectProtocol for StorySource {}
    unsafe impl AVAssetResourceLoaderDelegate for StorySource {
        #[unsafe(method(resourceLoader:shouldWaitForLoadingOfRequestedResource:))]
        fn load(&self, _: &AVAssetResourceLoader, request: &AVAssetResourceLoadingRequest) -> bool {
            let bytes = self.ivars();
            unsafe {
                if let Some(info) = request.contentInformationRequest() {
                    let mp4 = NSString::from_str("public.mpeg-4");
                    if info.allowedContentTypes().is_some_and(|types| !types.is_empty() && !types.containsObject(&mp4)) {
                        return false.into();
                    }
                    info.setContentType(Some(&mp4));
                    info.setContentLength(bytes.len() as i64);
                    info.setByteRangeAccessSupported(true);
                }
                if let Some(data) = request.dataRequest() {
                    let Some(slice) = requested(bytes, data.requestedOffset(), data.requestedLength(), data.requestsAllDataToEndOfResource()) else { return false.into() };
                    if !slice.is_empty() {
                        data.respondWithData(&NSData::with_bytes(slice));
                    }
                }
                request.finishLoading();
            }
            true
        }
    }
);

pub fn open_memory(bytes: Vec<u8>, options: Options) -> Result<Box<dyn Player>, String> {
    let mtm = MainThreadMarker::new().ok_or("video must be opened on the main thread")?;
    let name = format!(
        "pitergram-story://memory/{}.mp4",
        NSUUID::new().UUIDString()
    );
    let url = NSURL::URLWithString(&NSString::from_str(&name)).ok_or("invalid story URL")?;
    unsafe extern "C" {
        fn dispatch_get_global_queue(identifier: isize, flags: usize) -> *const std::ffi::c_void;
    }
    unsafe {
        let source = StorySource::alloc().set_ivars(bytes);
        let source: Retained<StorySource> = msg_send![super(source), init];
        let restrictions = NSNumber::new_usize(AVAssetReferenceRestrictions::ForbidAll.0);
        let attrs = NSDictionary::<NSString, AnyObject>::from_slices(
            &[AVURLAssetReferenceRestrictionsKey],
            &[&restrictions],
        );
        let asset = AVURLAsset::URLAssetWithURL_options(&url, Some(&attrs));
        // The system default queue is process-owned. Concurrent reads only borrow immutable bytes.
        let queue = std::ptr::NonNull::new(dispatch_get_global_queue(0, 0).cast_mut())
            .ok_or("no dispatch queue")?;
        asset.resourceLoader().setDelegate_queue(
            Some(ProtocolObject::from_ref(&*source)),
            Some(queue.cast().as_ref()),
        );
        let item = AVPlayerItem::playerItemWithAsset(&asset, mtm);
        Ok(play_item(item, Some(source), options, mtm))
    }
}

#[test]
fn handles_probe_seek_eof_and_invalid_ranges() {
    let bytes = b"012345";
    assert_eq!(requested(bytes, 0, 2, false), Some(&bytes[..2]));
    assert_eq!(requested(bytes, 3, 0, true), Some(&bytes[3..]));
    assert_eq!(requested(bytes, 5, isize::MAX, false), Some(&bytes[5..]));
    assert_eq!(requested(bytes, 6, 1, false), Some(&bytes[6..]));
    assert_eq!(requested(bytes, 7, 1, false), None);
    assert_eq!(requested(bytes, -1, 1, false), None);
    assert_eq!(requested(bytes, 0, -1, false), None);
}

use opus_pure::{Application, MAX_PACKET_BYTES, OggOpusWriter, OpusEncoder, OpusHead};

const RATE: usize = 16000;
const LIMIT: usize = 60;

struct Pcm {
    samples: Vec<f32>,
    phase: usize,
    sum: f32,
}

impl Pcm {
    fn new() -> Self {
        Self {
            samples: Vec::with_capacity(RATE * LIMIT),
            phase: 0,
            sum: 0.0,
        }
    }

    // Integrate each output sample across source frames, including split callbacks.
    fn push(&mut self, input: &[f32], channels: usize, rate: usize) {
        for frame in input.chunks_exact(channels) {
            let mono = frame.iter().sum::<f32>() / channels as f32;
            let mut remaining = RATE;
            while remaining > 0 {
                if self.samples.len() == RATE * LIMIT {
                    return;
                }
                let take = remaining.min(rate - self.phase);
                self.sum += mono * take as f32;
                self.phase += take;
                remaining -= take;
                if self.phase == rate {
                    self.samples.push((self.sum / rate as f32).clamp(-1.0, 1.0));
                    self.sum = 0.0;
                    self.phase = 0;
                }
            }
        }
    }
}

fn encode(samples: &[f32], cancelled: impl Fn() -> bool) -> Option<Vec<u8>> {
    let mut encoder = OpusEncoder::new(RATE as i32, 1, Application::Voip).ok()?;
    encoder.bitrate_bps = 24000;
    let head = OpusHead::for_encoder(&encoder, RATE as u32);
    // Ogg granules count 48 kHz samples, including the encoder's lookahead.
    let end = samples.len() * 3 + usize::from(head.pre_skip);
    let mut ogg = OggOpusWriter::new(Vec::new(), head).ok()?;
    let mut packet = vec![0; MAX_PACKET_BYTES];
    const FRAME: usize = RATE / 50;
    for start in (0..end).step_by(FRAME * 3) {
        if cancelled() {
            return None;
        }
        let mut block = [0.0; FRAME];
        let at = (start / 3).min(samples.len());
        let n = FRAME.min(samples.len() - at);
        block[..n].copy_from_slice(&samples[at..at + n]);
        let len = encoder.encode(&block, FRAME, &mut packet).ok()?;
        ogg.write_packet_with_duration(&packet[..len], (end - start).min(FRAME * 3) as u32)
            .ok()?;
    }
    ogg.finish().ok()
}

#[cfg(windows)]
use std::sync::{Arc, Mutex, mpsc};

#[cfg(windows)]
pub enum Event {
    Started,
    Encoding,
    Ready(Vec<u8>, u32),
    TooShort,
    Unavailable,
    EncodingFailed,
    Failed,
}

#[cfg(windows)]
pub fn record(
    stop: mpsc::Receiver<()>,
    events: &mpsc::Sender<Event>,
    microphone: &str,
) -> Option<Event> {
    use cpal::{
        Sample, SampleFormat,
        traits::{DeviceTrait, HostTrait, StreamTrait},
    };
    use std::time::{Duration, Instant};
    let device = if microphone.is_empty() {
        cpal::default_host().default_input_device()
    } else {
        super::inputs::available().into_iter()
            .find_map(|(name, device)| (name == microphone).then_some(device))
    };
    let Some(device) = device else { return Some(Event::Unavailable) };
    let config = device.default_input_config().ok()?;
    let format = config.sample_format();
    let channels = usize::from(config.channels());
    let rate = config.sample_rate().0 as usize;
    if channels == 0 || rate == 0 || stop.try_recv() != Err(mpsc::TryRecvError::Empty) {
        return None;
    }
    let pcm = Arc::new(Mutex::new(Pcm::new()));
    let data = pcm.clone();
    let (fail, error) = mpsc::channel();
    let mut converted = Vec::new();
    let stream = device
        .build_input_stream_raw(
            &config.config(),
            format,
            move |buf, _| {
                converted.clear();
                macro_rules! convert {
                    ($ty:ty) => {
                        converted.extend(
                            buf.as_slice::<$ty>()
                                .unwrap_or_default()
                                .iter()
                                .map(|s| s.to_sample::<f32>()),
                        )
                    };
                }
                match format {
                    SampleFormat::F32 => convert!(f32),
                    SampleFormat::I16 => convert!(i16),
                    SampleFormat::I32 => convert!(i32),
                    SampleFormat::U16 => convert!(u16),
                    _ => return,
                }
                if let Ok(mut pcm) = data.lock() {
                    pcm.push(&converted, channels, rate);
                }
            },
            move |_| {
                let _ = fail.send(());
            },
            None,
        )
        .ok()?;
    if !matches!(
        format,
        SampleFormat::F32 | SampleFormat::I16 | SampleFormat::I32 | SampleFormat::U16
    ) || stop.try_recv() != Err(mpsc::TryRecvError::Empty)
    {
        return None;
    }
    stream.play().ok()?;
    events.send(Event::Started).ok()?;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(LIMIT as u64) {
        if error.try_recv().is_ok() {
            return None;
        }
        match stop.recv_timeout(Duration::from_millis(40)) {
            Ok(()) => break,
            Err(mpsc::RecvTimeoutError::Disconnected) => return None,
            Err(mpsc::RecvTimeoutError::Timeout) => (),
        }
    }
    drop(stream);
    if error.try_recv().is_ok() {
        return None;
    }
    let pcm = pcm.lock().ok()?;
    if pcm.samples.is_empty() {
        return None;
    }
    if pcm.samples.len() < RATE / 2 {
        return Some(Event::TooShort);
    }
    events.send(Event::Encoding).ok()?;
    let Some(bytes) = encode(&pcm.samples, || {
        matches!(stop.try_recv(), Err(mpsc::TryRecvError::Disconnected))
    }) else {
        return Some(Event::EncodingFailed);
    };
    Some(Event::Ready(bytes, pcm.samples.len().div_ceil(RATE) as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stereo_fragments_become_bounded_mono_ogg_with_exact_end_trim() {
        let mut pcm = Pcm::new();
        for _ in 0..100 {
            pcm.push(&[0.5f32, 0.0].repeat(441), 2, 44100);
        }
        assert_eq!(pcm.samples.len(), 16000);
        assert!(pcm.samples.iter().all(|v| (v - 0.25).abs() < 0.001));
        pcm.samples.push(0.0);
        let data = encode(&pcm.samples, || false).unwrap();
        let mut reader = opus_pure::OggOpusReader::new(std::io::Cursor::new(data)).unwrap();
        assert_eq!(reader.head().channel_count, 1);
        let skip = reader.head().pre_skip;
        let last = reader.packets().last().unwrap().unwrap();
        assert_eq!(last.page_granule, 16001 * 3 + i64::from(skip));
        pcm.push(&vec![0.0; 16000 * 60], 1, 16000);
        assert_eq!(pcm.samples.len(), 16000 * 60);
        assert!(encode(&pcm.samples, || true).is_none());
    }
}

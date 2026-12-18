//! Host-side media: what Sages hands *into* a call.
//!
//! Capture is deliberately not this crate's job. Android needs CameraX
//! `YUV_420_888` packing and `AudioRecord`; desktop needs `cpal` or a
//! PipeWire portal; neither can be expressed as a portable Rust API. So the
//! host pushes frames in through [`LocalCaptureIngress`] and Rust routes them.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use miniter_audio::playback::{OutputFormat, OutputSample, StreamResampler};
use thiserror::Error;

use crate::frame::VideoFrame;

/// Interleaved PCM. `samples_per_channel * channels == data.len()`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PcmFrame {
    pub data: Vec<i16>,
    pub sample_rate: u32,
    pub channels: u16,
    pub samples_per_channel: u32,
}

impl PcmFrame {
    pub fn new(data: Vec<i16>, sample_rate: u32, channels: u16) -> Self {
        let samples_per_channel = if channels == 0 {
            0
        } else {
            (data.len() / channels as usize) as u32
        };
        Self {
            data,
            sample_rate,
            channels,
            samples_per_channel,
        }
    }

    pub fn duration(&self) -> std::time::Duration {
        if self.sample_rate == 0 {
            return std::time::Duration::ZERO;
        }
        std::time::Duration::from_secs_f64(
            self.samples_per_channel as f64 / self.sample_rate as f64,
        )
    }
}

#[derive(Debug, Error)]
pub enum CaptureError {
    #[error("no {0:?} publication is active")]
    NotPublishing(&'static str),
    #[error("capture device unavailable: {0}")]
    DeviceUnavailable(String),
    #[error("frame rejected: {0}")]
    Rejected(String),
    #[error("call is not joined")]
    NotJoined,
}

/// Which local stream a capture frame belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CaptureSource {
    Camera,
    ScreenShare,
    Microphone,
}

impl CaptureSource {
    pub fn label(self) -> &'static str {
        match self {
            Self::Camera => "camera",
            Self::ScreenShare => "screen share",
            Self::Microphone => "microphone",
        }
    }
}

/// A host that owns devices. Implemented in Kotlin or Rust; never derived from
/// the transport.
pub trait LocalCaptureIngress: Send + Sync {
    /// Push one captured camera frame. `frame.format` may be I420 or NV12 —
    /// NV12 is what most hardware decoders emit, and publishing it directly
    /// avoids a CPU conversion on the battery-critical path.
    fn push_camera(&self, frame: VideoFrame) -> Result<(), CaptureError>;

    fn push_screen_share(&self, frame: VideoFrame) -> Result<(), CaptureError>;

    /// Push captured microphone audio. The engine applies backpressure to audio
    /// publications, so a slow or absent consumer stalls the caller's mic
    /// rather than buffering without bound.
    fn push_microphone(&self, frame: PcmFrame) -> Result<(), CaptureError>;

    /// Stop the device. Called on leave, on mute, and when the app goes to the
    /// background with the call still up.
    fn stop(&self, source: CaptureSource) -> Result<(), CaptureError>;
}

/// One remote microphone stream, as handed to the mixer.
#[derive(Clone, Debug)]
pub struct RemoteAudio {
    pub member_id: String,
    pub frame: PcmFrame,
}

/// Where remote audio goes. Without an implementation of this a joined call is
/// **silent**: remote PCM crosses the transport by value and somebody has to
/// write it to a speaker.
///
/// Android: `AudioTrack` on `VOICE_COMMUNICATION`, low latency.
/// Desktop: `cpal`, or a PipeWire stream.
pub trait AudioSink: Send + Sync {
    /// The format the device wants. The mixer resamples and remixes to this.
    fn format(&self) -> SinkFormat;

    /// Write mixed audio. Called from the audio thread with a bounded buffer;
    /// implementations must not block for long.
    fn write(&self, samples: &[i16]) -> Result<(), CaptureError>;

    /// Route to the loudspeaker (or not — on a handset this means turning the
    /// earpiece off).
    fn set_speakerphone(&self, _on: bool) {}

    fn stop(&self) {}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SinkFormat {
    pub sample_rate: u32,
    pub channels: u16,
}

impl SinkFormat {
    /// The engine's default: 48 kHz mono.
    pub const DEFAULT: Self = Self {
        sample_rate: 48_000,
        channels: 1,
    };
}

/// A sink that discards audio. Used by tests and by `call-lab` with no device,
/// and it makes "no sink attached" an explicit state rather than silence by
/// accident.
pub struct NullAudioSink {
    format: SinkFormat,
    written: std::sync::atomic::AtomicU64,
}

impl NullAudioSink {
    pub fn new(format: SinkFormat) -> Self {
        Self {
            format,
            written: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// Total samples written, so a test can assert that audio actually moved.
    pub fn written(&self) -> u64 {
        self.written.load(std::sync::atomic::Ordering::Relaxed)
    }
}

impl Default for NullAudioSink {
    fn default() -> Self {
        Self::new(SinkFormat::DEFAULT)
    }
}

impl AudioSink for NullAudioSink {
    fn format(&self) -> SinkFormat {
        self.format
    }

    fn write(&self, samples: &[i16]) -> Result<(), CaptureError> {
        self.written
            .fetch_add(samples.len() as u64, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }
}

struct MemberStream {
    input: OutputFormat,
    converter: StreamResampler,
}

/// Mixes every subscribed remote microphone into one buffer for the sink.
///
/// Sums with a clamp, and resamples per member when its rate differs from the
/// sink's. A conference call has a handful of concurrent speakers, so this is
/// linear and cheap — the point is that it is on our own thread and cannot
/// stall a transport task.
pub struct AudioMixer {
    sink: Arc<dyn AudioSink>,
    format: SinkFormat,
    resamplers: HashMap<String, MemberStream>,
    /// Unmixed input, per member, in the sink's channel count.
    pending: HashMap<String, Vec<f32>>,
    gains: HashMap<String, f32>,
    muted: HashSet<String>,
}

impl AudioMixer {
    pub fn new(sink: Arc<dyn AudioSink>) -> Self {
        let format = sink.format();
        Self {
            sink,
            format,
            resamplers: HashMap::new(),
            pending: HashMap::new(),
            gains: HashMap::new(),
            muted: HashSet::new(),
        }
    }

    pub fn format(&self) -> SinkFormat {
        self.format
    }

    pub fn sink(&self) -> &Arc<dyn AudioSink> {
        &self.sink
    }

    /// Per-member playback gain ("mute for me" is gain 0 via `set_muted`).
    /// Clamped to 0.0..=1.0: louder-than-life requests are a caller bug.
    pub fn set_gain(&mut self, member_id: &str, gain: f32) {
        let gain = gain.clamp(0.0, 1.0);
        if gain >= 1.0 {
            self.gains.remove(member_id);
        } else {
            self.gains.insert(member_id.to_owned(), gain);
        }
    }

    pub fn set_muted(&mut self, member_id: &str, muted: bool) {
        if muted {
            self.muted.insert(member_id.to_owned());
        } else {
            self.muted.remove(member_id);
        }
    }

    pub fn gain(&self, member_id: &str) -> f32 {
        if self.muted.contains(member_id) {
            0.0
        } else {
            self.gains.get(member_id).copied().unwrap_or(1.0)
        }
    }

    /// Queue one member's audio. Frames may arrive interleaved and out of order
    /// across members; each keeps its own buffer.
    pub fn push(&mut self, member_id: &str, frame: &PcmFrame) {
        if frame.channels == 0 || frame.sample_rate == 0 || frame.data.is_empty() {
            return;
        }
        let input = OutputFormat::new(frame.channels, frame.sample_rate);
        let channels = usize::from(input.channels);
        if !frame.data.len().is_multiple_of(channels) {
            return;
        }
        let samples = frame.data.iter().map(|&s| f32::from(s) / 32768.0);
        if frame.sample_rate == self.format.sample_rate && frame.channels == self.format.channels {
            self.resamplers.remove(member_id);
            self.pending
                .entry(member_id.to_owned())
                .or_default()
                .extend(samples);
            return;
        }
        if self
            .resamplers
            .get(member_id)
            .is_none_or(|stream| stream.input != input)
        {
            let converter = match StreamResampler::new(
                input.sample_rate,
                self.format.sample_rate,
                self.format.channels as usize,
            ) {
                Ok(converter) => converter,
                Err(error) => {
                    tracing::warn!(%error, "unsupported call audio format");
                    return;
                }
            };
            self.resamplers
                .insert(member_id.to_owned(), MemberStream { input, converter });
        }
        let stream = self.resamplers.get_mut(member_id).unwrap();
        match stream
            .converter
            .process(&samples.collect::<Vec<_>>(), channels)
        {
            Ok(samples) => self
                .pending
                .entry(member_id.to_owned())
                .or_default()
                .extend(samples),
            Err(error) => tracing::warn!(%error, "call audio conversion failed"),
        }
    }

    /// Mix everything queued and hand it to the sink. Returns the number of
    /// samples written.
    ///
    /// Mixing happens here rather than per push so a member who talks over
    /// another is summed rather than overwriting them — a bug that is invisible
    /// in a two-party test and constant in a group call.
    pub fn flush(&mut self) -> Result<usize, CaptureError> {
        let len = self.pending.values().map(Vec::len).max().unwrap_or(0);
        let mut mixed = vec![0.0f32; len];
        for (member_id, samples) in std::mem::take(&mut self.pending) {
            let gain = self.gain(&member_id);
            if gain > 0.0 {
                for (dst, sample) in mixed.iter_mut().zip(samples) {
                    *dst += sample * gain;
                }
            }
        }
        if len == 0 {
            return Ok(0);
        }
        let out: Vec<_> = mixed.into_iter().map(i16::from_f32).collect();
        self.sink.write(&out)?;
        Ok(out.len())
    }

    /// Drop a member's buffered audio and resampling state. Call when their
    /// stream stops, or both tables grow for the lifetime of the process.
    pub fn forget(&mut self, member_id: &str) {
        self.pending.remove(member_id);
        self.resamplers.remove(member_id);
    }

    /// Discard everything. Used on leave: leftover audio from a previous call
    /// must not be played into the next one.
    pub fn reset(&mut self) {
        self.pending.clear();
        self.resamplers.clear();
        self.gains.clear();
        self.muted.clear();
    }

    pub fn pending_members(&self) -> usize {
        self.pending.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct CapturingSink {
        written: Mutex<Vec<i16>>,
    }

    impl AudioSink for CapturingSink {
        fn format(&self) -> SinkFormat {
            SinkFormat::DEFAULT
        }

        fn write(&self, samples: &[i16]) -> Result<(), CaptureError> {
            self.written.lock().unwrap().extend_from_slice(samples);
            Ok(())
        }
    }

    fn pcm(samples: &[i16]) -> PcmFrame {
        PcmFrame::new(samples.to_vec(), 48_000, 1)
    }

    #[test]
    fn muted_member_is_excluded_from_the_mix() {
        let sink = Arc::new(CapturingSink::default());
        let mut mixer = AudioMixer::new(sink.clone());
        mixer.push("alice", &pcm(&[100, 100]));
        mixer.push("bob", &pcm(&[900, 900]));
        mixer.set_muted("bob", true);
        mixer.flush().unwrap();
        assert_eq!(*sink.written.lock().unwrap(), vec![100, 100]);
    }

    #[test]
    fn gain_scales_one_member_only() {
        let sink = Arc::new(CapturingSink::default());
        let mut mixer = AudioMixer::new(sink.clone());
        mixer.push("alice", &pcm(&[1000]));
        mixer.push("bob", &pcm(&[1000]));
        mixer.set_gain("bob", 0.5);
        mixer.flush().unwrap();
        assert_eq!(*sink.written.lock().unwrap(), vec![1500]);
    }

    #[test]
    fn forget_keeps_per_member_overrides() {
        let sink = Arc::new(CapturingSink::default());
        let mut mixer = AudioMixer::new(sink.clone());
        mixer.set_gain("bob", 0.25);
        mixer.set_muted("bob", true);
        mixer.forget("bob");
        assert_eq!(mixer.gain("bob"), 0.0, "mute survives a stream restart");
        mixer.push("bob", &pcm(&[400]));
        mixer.flush().unwrap();
        assert_eq!(*sink.written.lock().unwrap(), vec![0]);
        mixer.set_muted("bob", false);
        assert_eq!(mixer.gain("bob"), 0.25);
    }
}

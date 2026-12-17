//! The audio path, because "the call joined and I can hear nothing" is a
//! complete milestone failure and nothing about it shows up in the roster.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use sages_call::capture::{
    AudioMixer, AudioSink, CaptureError, CaptureSource, PcmFrame, SinkFormat,
};
use sages_call::{CallError, PcmFrame as PublicPcm};

fn pcm(samples: Vec<i16>, rate: u32, channels: u16) -> PcmFrame {
    PcmFrame::new(samples, rate, channels)
}

/// A sink that records what it was given.
struct Recorder {
    format: SinkFormat,
    written: std::sync::Mutex<Vec<Vec<i16>>>,
    speaker: AtomicBool,
}

impl Recorder {
    fn new(format: SinkFormat) -> Self {
        Self {
            format,
            written: std::sync::Mutex::new(Vec::new()),
            speaker: AtomicBool::new(false),
        }
    }

    fn writes(&self) -> Vec<Vec<i16>> {
        self.written.lock().expect("recorder").clone()
    }
}

impl AudioSink for Recorder {
    fn format(&self) -> SinkFormat {
        self.format
    }

    fn write(&self, samples: &[i16]) -> Result<(), CaptureError> {
        self.written
            .lock()
            .expect("recorder")
            .push(samples.to_vec());
        Ok(())
    }

    fn set_speakerphone(&self, on: bool) {
        self.speaker.store(on, Ordering::Relaxed);
    }
}

/// A sink whose device has gone away, as a disconnected headphone does.
struct DeadSink;

impl AudioSink for DeadSink {
    fn format(&self) -> SinkFormat {
        SinkFormat::DEFAULT
    }

    fn write(&self, _samples: &[i16]) -> Result<(), CaptureError> {
        Err(CaptureError::DeviceUnavailable("no output device".into()))
    }
}

#[test]
fn a_frame_reports_its_own_length_and_duration() {
    // `samples_per_channel` is what the engine needs to size its buffers; getting
    // it wrong is a resampling bug that only shows up as wrong pitch.
    let frame = pcm(vec![0; 480], 48_000, 1);
    assert_eq!(frame.samples_per_channel, 480);
    assert_eq!(frame.duration().as_millis(), 10);

    let stereo = pcm(vec![0; 960], 48_000, 2);
    assert_eq!(stereo.samples_per_channel, 480, "interleaved pairs");
}

#[test]
fn a_zero_channel_frame_is_not_a_division_by_zero() {
    let frame = pcm(vec![1, 2, 3], 48_000, 0);
    assert_eq!(frame.samples_per_channel, 0);
    assert_eq!(frame.duration(), std::time::Duration::ZERO);
}

#[test]
fn a_call_with_no_sink_is_explicit_rather_than_silent() {
    // `NullAudioSink` is what `call-lab` uses with no device. Counting the
    // samples means a test can assert audio actually moved instead of trusting
    // that the pump ran.
    let sink = Arc::new(sages_call::capture::NullAudioSink::new(SinkFormat::DEFAULT));
    let mut mixer = AudioMixer::new(sink.clone());

    mixer.push("!a:example.org", &pcm(vec![1000; 480], 48_000, 1));
    assert_eq!(mixer.flush().expect("write"), 480);
    assert_eq!(sink.written(), 480);
}

#[test]
fn a_mixed_speaker_is_summed_not_overwritten() {
    // Two people talking at once must add. Overwriting is invisible in a
    // two-party test and constant in a group call.
    let sink = Arc::new(Recorder::new(SinkFormat::DEFAULT));
    let mut mixer = AudioMixer::new(sink.clone());

    mixer.push("!a:example.org", &pcm(vec![100; 4], 48_000, 1));
    mixer.push("!b:example.org", &pcm(vec![200; 4], 48_000, 1));
    assert_eq!(mixer.flush().expect("write"), 4);

    let writes = sink.writes();
    assert_eq!(writes.len(), 1, "one mixdown, not two writes");
    assert_eq!(writes[0], vec![300, 300, 300, 300]);
}

#[test]
fn the_mix_is_clamped_once_at_the_end() {
    // Two loud members must sum to full scale. Clamping per member would cap it
    // at one member's level, which sounds like half the call went quiet.
    let sink = Arc::new(Recorder::new(SinkFormat::DEFAULT));
    let mut mixer = AudioMixer::new(sink.clone());

    mixer.push("!a:example.org", &pcm(vec![30_000; 2], 48_000, 1));
    mixer.push("!b:example.org", &pcm(vec![30_000; 2], 48_000, 1));
    mixer.flush().expect("write");

    let writes = sink.writes();
    assert_eq!(writes[0], vec![i16::MAX, i16::MAX]);
}

#[test]
fn a_silent_member_does_not_shorten_the_mixdown() {
    // The longest buffered stream sets the length, so one talker is not clipped
    // by another's shorter frame.
    let sink = Arc::new(Recorder::new(SinkFormat::DEFAULT));
    let mut mixer = AudioMixer::new(sink.clone());

    mixer.push("!long:example.org", &pcm(vec![10; 8], 48_000, 1));
    mixer.push("!short:example.org", &pcm(vec![20; 2], 48_000, 1));
    mixer.flush().expect("write");

    let writes = sink.writes();
    assert_eq!(writes[0].len(), 8);
    assert_eq!(writes[0][0], 30, "the short member sums into the long one");
    assert_eq!(writes[0][7], 10, "and does not extend past it");
}

#[test]
fn flushing_an_empty_mixer_writes_nothing() {
    // A pump that flushes on a timer must not spam the device with empty buffers.
    let sink = Arc::new(Recorder::new(SinkFormat::DEFAULT));
    let mut mixer = AudioMixer::new(sink.clone());
    assert_eq!(mixer.flush().expect("write"), 0);
    assert!(sink.writes().is_empty());
}

#[test]
fn flushing_drains_what_was_pushed() {
    let sink = Arc::new(Recorder::new(SinkFormat::DEFAULT));
    let mut mixer = AudioMixer::new(sink.clone());

    mixer.push("!a:example.org", &pcm(vec![1; 4], 48_000, 1));
    mixer.flush().expect("write");
    assert_eq!(
        mixer.flush().expect("write"),
        0,
        "audio already written is not written again"
    );
}

#[test]
fn a_mono_stream_reaches_a_stereo_sink() {
    // Android's voice path is mono; a stereo device must get both channels rather
    // than half-rate audio or silence on one side.
    let sink = Arc::new(Recorder::new(SinkFormat {
        sample_rate: 48_000,
        channels: 2,
    }));
    let mut mixer = AudioMixer::new(sink.clone());

    mixer.push("!a:example.org", &pcm(vec![7, 8], 48_000, 1));
    mixer.flush().expect("write");
    assert_eq!(sink.writes()[0], vec![7, 7, 8, 8]);
}

#[test]
fn a_stereo_stream_reaches_a_mono_sink_by_summing() {
    let sink = Arc::new(Recorder::new(SinkFormat {
        sample_rate: 48_000,
        channels: 1,
    }));
    let mut mixer = AudioMixer::new(sink.clone());

    mixer.push("!a:example.org", &pcm(vec![100, 200, 300, 400], 48_000, 2));
    mixer.flush().expect("write");
    assert_eq!(
        sink.writes()[0],
        vec![150, 350],
        "each pair becomes one sample"
    );
}

#[test]
fn a_rate_mismatch_is_resampled_to_the_sink() {
    // `AudioRecord` on some devices hands back 16 kHz while the engine publishes
    // 48 kHz. Without resampling the result is a chipmunk.
    let sink = Arc::new(Recorder::new(SinkFormat {
        sample_rate: 16_000,
        channels: 1,
    }));
    let mut mixer = AudioMixer::new(sink.clone());

    mixer.push("!a:example.org", &pcm(vec![0; 480], 48_000, 1));
    mixer.flush().expect("write");

    let writes = sink.writes();
    assert!(
        writes[0].len() < 480,
        "48 kHz into a 16 kHz sink produces fewer samples, got {}",
        writes[0].len()
    );
    assert!(writes[0].len() > 100, "but not so few that it is silent");
}

#[test]
fn resampling_is_continuous_across_chunks() {
    // The interesting bug: resampling each chunk independently drops or repeats
    // samples at every boundary, which sounds like a click on every 10 ms.
    let format = SinkFormat {
        sample_rate: 24_000,
        channels: 1,
    };
    let sink = Arc::new(Recorder::new(format));
    let mut mixer = AudioMixer::new(sink.clone());

    // A ramp, so a discontinuity is visible in the output.
    let ramp: Vec<i16> = (0..480).map(|n| n as i16).collect();
    for chunk in ramp.chunks(48) {
        mixer.push("!a:example.org", &pcm(chunk.to_vec(), 48_000, 1));
        mixer.flush().expect("chunk");
    }

    let chunked: Vec<i16> = sink.writes().concat();
    assert!(!chunked.is_empty(), "the resampler must produce audio");

    // Cutting the same stream into chunks must not change a single sample,
    // apart from the tail the block resampler has not emitted yet.
    let whole_sink = Arc::new(Recorder::new(format));
    let mut whole = AudioMixer::new(whole_sink.clone());
    whole.push("!a:example.org", &pcm(ramp, 48_000, 1));
    whole.flush().expect("whole");
    let one_shot: Vec<i16> = whole_sink.writes().concat();
    assert!(one_shot.len() >= chunked.len());
    assert_eq!(chunked, one_shot[..chunked.len()]);

    let jumps = chunked
        .windows(2)
        .filter(|pair| pair[1] < pair[0] - 100)
        .count();
    assert_eq!(jumps, 0, "resampling must not reset between chunks");
}

#[test]
fn rate_and_layout_changes_take_effect_within_a_mix() {
    let sink = Arc::new(Recorder::new(SinkFormat {
        sample_rate: 48_000,
        channels: 2,
    }));
    let mut mixer = AudioMixer::new(sink.clone());
    mixer.push("a", &pcm(vec![1_000; 240], 24_000, 1));
    mixer.push("a", &pcm(vec![30_000, 32_000, -30_000, -32_000], 48_000, 2));
    mixer.push("a", &pcm(vec![32, 64], 48_000, 1));
    mixer.flush().unwrap();
    let writes = sink.writes();
    assert!(writes[0].len() >= 8);
    assert!(
        writes[0].windows(2).any(|pair| pair == [30_000, 32_000]),
        "the stereo frame must survive the rate change"
    );
    assert!(
        writes[0].ends_with(&[32, 32, 64, 64]),
        "mono after stereo is spread across the sink's channels"
    );
}

#[test]
fn forgetting_a_member_drops_their_buffered_audio_and_state() {
    // Otherwise a caller who leaves keeps contributing a tail of their last
    // words, and both tables grow for the life of the process.
    let sink = Arc::new(Recorder::new(SinkFormat::DEFAULT));
    let mut mixer = AudioMixer::new(sink.clone());

    mixer.push("!a:example.org", &pcm(vec![100; 8], 48_000, 1));
    mixer.push("!b:example.org", &pcm(vec![200; 8], 48_000, 1));
    assert_eq!(mixer.pending_members(), 2);

    mixer.forget("!a:example.org");
    assert_eq!(mixer.pending_members(), 1);

    mixer.flush().expect("write");
    assert_eq!(
        sink.writes()[0][0],
        200,
        "the forgotten member contributed nothing"
    );
}

#[test]
fn resetting_the_mixer_drops_everything() {
    // On leave, leftover audio must not be played into the next call.
    let sink = Arc::new(Recorder::new(SinkFormat::DEFAULT));
    let mut mixer = AudioMixer::new(sink.clone());

    mixer.push("!a:example.org", &pcm(vec![100; 8], 48_000, 1));
    mixer.reset();
    assert_eq!(mixer.pending_members(), 0);
    assert_eq!(mixer.flush().expect("write"), 0);
}

#[test]
fn a_missing_output_device_is_reported_not_hidden() {
    // The pump keeps consuming either way, so the transport does not stall, but
    // the failure has to be visible to whoever adds a diagnostics panel.
    let mut mixer = AudioMixer::new(Arc::new(DeadSink));
    mixer.push("!a:example.org", &pcm(vec![100; 4], 48_000, 1));

    let error = mixer.flush().expect_err("a dead device is an error");
    assert!(matches!(error, CaptureError::DeviceUnavailable(_)));
    assert!(error.to_string().contains("no output device"));
}

#[test]
fn the_sink_format_is_read_once_not_per_frame() {
    let sink = Arc::new(Recorder::new(SinkFormat {
        sample_rate: 44_100,
        channels: 1,
    }));
    let mixer = AudioMixer::new(sink);
    assert_eq!(mixer.format().sample_rate, 44_100);
}

#[test]
fn a_speakerphone_route_is_a_sink_concern_not_a_call_one() {
    // Android's earpiece-to-loudspeaker toggle has nothing to do with signalling.
    let sink = Arc::new(Recorder::new(SinkFormat::DEFAULT));
    sink.set_speakerphone(true);
    assert!(sink.speaker.load(Ordering::Relaxed));
}

#[test]
fn an_empty_frame_is_ignored_rather_than_writing_nothing() {
    let sink = Arc::new(Recorder::new(SinkFormat::DEFAULT));
    let mut mixer = AudioMixer::new(sink.clone());

    mixer.push("!a:example.org", &pcm(vec![], 48_000, 1));
    assert_eq!(
        mixer.pending_members(),
        0,
        "an empty frame must not create a buffer to flush"
    );
    assert_eq!(mixer.flush().expect("write"), 0);

    mixer.push("!a:example.org", &pcm(vec![1; 4], 48_000, 0));
    assert_eq!(
        mixer.pending_members(),
        0,
        "a frame with no channels carries no samples"
    );

    // A real frame after them still works.
    mixer.push("!a:example.org", &pcm(vec![9; 4], 48_000, 1));
    assert_eq!(mixer.flush().expect("write"), 4);
    assert_eq!(sink.writes()[0], vec![9, 9, 9, 9]);
}

#[test]
fn the_public_pcm_type_is_the_capture_one() {
    // One type across the public surface and the capture seam, so a host cannot
    // end up pushing frames the engine will not accept.
    let frame = PublicPcm::new(vec![0; 480], 48_000, 1);
    assert_eq!(frame.samples_per_channel, 480);
}

#[test]
fn a_capture_error_names_the_stream_that_failed() {
    let error = CaptureError::NotPublishing("camera");
    assert!(error.to_string().contains("camera"));
    assert_eq!(CaptureSource::Microphone.label(), "microphone");
}

#[test]
fn a_pcm_frame_converts_to_the_engine_without_reordering() {
    use sages_call::media;
    let frame = pcm(vec![1, -1, 2, -2], 44_100, 2);
    let converted = media::to_audio_frame(&frame);

    assert_eq!(converted.sample_rate, 44_100);
    assert_eq!(converted.num_channels, 2);
    assert_eq!(converted.samples_per_channel, 2);
    assert_eq!(
        converted.data, frame.data,
        "interleaving must survive the conversion untouched"
    );
}

#[test]
fn an_engine_audio_frame_converts_back_without_reordering() {
    use sages_call::media;
    let engine = matrix_rtc_media::AudioFrame {
        data: vec![5, -5, 6, -6],
        sample_rate: 48_000,
        num_channels: 1,
        samples_per_channel: 4,
    };
    let ours = media::from_audio_frame(engine);

    assert_eq!(ours.data, vec![5, -5, 6, -6]);
    assert_eq!(ours.channels, 1);
    assert_eq!(ours.samples_per_channel, 4);
}

#[test]
fn a_capture_error_becomes_a_diagnostic_a_ui_can_name() {
    let diagnostic =
        CallError::from(CaptureError::DeviceUnavailable("mic in use".into())).diagnostic();
    assert_eq!(diagnostic.kind, sages_call::DiagnosticKind::MediaDevice);
    assert_eq!(diagnostic.severity, sages_call::state::Severity::Warning);
    assert!(diagnostic.message.contains("mic in use"));
}

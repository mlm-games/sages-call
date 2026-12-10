//! A fake call: fake members, I420 colour bars, and a clock you can watch.
//!
//! This exists so the renderer, the layout, the tile ranking and the constraint
//! path can be developed and tested with no Matrix server, no SFU and no C++
//! toolchain. It implements the same [`CallBackend`] the LiveKit transport does,
//! and ranks its roster with the engine's own
//! [`matrix_rtc_media::derive_tiles`] — so a UI bug found here is a real UI bug,
//! not an artefact of a second, simpler state machine.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use async_trait::async_trait;
use matrix_rtc_media::{
    AudioFrame, CallEvent, LocalTrackHandle, MediaConstraints, MediaStreamKind, Participant,
    PublishOptions, RemoteTrackHandle, StreamState, TileRoster, VideoFrame,
};
use std::sync::Mutex;

use tokio::sync::{broadcast, watch};

use matrix_rtc_media::event::SpeakingMember;

use crate::backend::{CallBackend, ConnectRequest};
use crate::errors::CallError;
use crate::state::{ConnectionState, SessionLifecycle, TileId, TileKind};

/// How the fake call should behave.
#[derive(Clone, Debug)]
pub struct FakeConfig {
    pub members: usize,
    /// One member also shares a screen, so a two-tiles-per-person layout is
    /// exercised by default.
    pub screen_sharer: bool,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// Start with our own camera on, so the local publication path runs.
    pub publish_camera: bool,
}

impl Default for FakeConfig {
    fn default() -> Self {
        Self {
            members: 4,
            screen_sharer: true,
            width: 640,
            height: 360,
            fps: 30,
            publish_camera: true,
        }
    }
}

pub struct FakeBackend {
    config: FakeConfig,
    joined: bool,
    participants: Vec<Participant>,
    own_member: String,
    events: broadcast::Sender<CallEvent>,
    tiles: watch::Sender<TileRoster>,
    tiles_rx: watch::Receiver<TileRoster>,
    /// Interior mutability: the trait's read methods take `&self`, and the real
    /// transport serialises its own writes the same way.
    constraints: Mutex<Vec<(String, MediaStreamKind, MediaConstraints)>>,
    published: Mutex<HashMap<MediaStreamKind, Arc<FakeLocalTrack>>>,
    lifecycle: Mutex<SessionLifecycle>,
}

impl FakeBackend {
    pub fn new(config: FakeConfig) -> Self {
        let (participants, own_member) = roster(&config);
        let tiles = crate::media::derive_tiles(&participants, &HashSet::new(), &HashSet::new());
        let (events, _) = broadcast::channel(256);
        let (tiles, tiles_rx) = watch::channel(crate::media::roster_from(&tiles, &participants));
        Self {
            config,
            joined: false,
            participants,
            own_member,
            events,
            tiles,
            tiles_rx,
            constraints: Mutex::new(Vec::new()),
            published: Mutex::new(HashMap::new()),
            lifecycle: Mutex::new(SessionLifecycle::default()),
        }
    }

    pub fn own_member(&self) -> &str {
        &self.own_member
    }

    pub fn config(&self) -> &FakeConfig {
        &self.config
    }

    /// Every constraint applied so far, oldest first.
    pub fn applied_constraints(&self) -> Vec<(String, MediaStreamKind, MediaConstraints)> {
        self.constraints.lock().expect("constraints").clone()
    }

    /// Which local streams are published right now.
    pub fn published_streams(&self) -> Vec<MediaStreamKind> {
        let mut kinds: Vec<MediaStreamKind> = self
            .published
            .lock()
            .expect("published")
            .keys()
            .copied()
            .collect();
        kinds.sort();
        kinds
    }

    /// Whether a local stream is muted, as the engine would report it.
    pub fn is_muted(&self, kind: MediaStreamKind) -> Option<bool> {
        self.published
            .lock()
            .expect("published")
            .get(&kind)
            .map(|track| track.muted())
    }

    /// Every local video frame the actor has pushed, oldest first. Proves the
    /// publish path ran, which the roster cannot tell you.
    pub fn captured_video(&self, kind: MediaStreamKind) -> Vec<VideoFrame> {
        self.published
            .lock()
            .expect("published")
            .get(&kind)
            .map(|track| track.video())
            .unwrap_or_default()
    }

    pub fn captured_audio(&self) -> Vec<AudioFrame> {
        self.published
            .lock()
            .expect("published")
            .get(&MediaStreamKind::Microphone)
            .map(|track| track.audio())
            .unwrap_or_default()
    }

    /// Which streams were explicitly retracted, as opposed to muted. The
    /// screen-share rule lives in this distinction.
    pub fn unpublished(&self) -> Vec<MediaStreamKind> {
        self.published
            .lock()
            .expect("published")
            .values()
            .filter(|track| track.was_unpublished())
            .map(|track| track.kind())
            .collect()
    }

    /// The lifecycle the host last reported.
    pub fn lifecycle(&self) -> SessionLifecycle {
        self.lifecycle.lock().expect("lifecycle").clone()
    }

    /// Drive one frame of fake life: re-rank on a rotating speaker, publish a
    /// frame per remote stream, and report audio levels.
    pub fn tick(&mut self, elapsed_ms: u64) {
        if !self.joined {
            return;
        }
        let speaker_index = ((elapsed_ms / 3000) as usize) % self.config.members.max(1);
        let speaker = format!("!fake:{speaker_index}");
        let speaking: HashSet<String> = [speaker].into_iter().collect();

        let tiles = crate::media::derive_tiles(&self.participants, &speaking, &speaking);
        let _ = self
            .tiles
            .send_replace(crate::media::roster_from(&tiles, &self.participants));

        if !speaking.is_empty() {
            let levels: Vec<SpeakingMember> = speaking
                .iter()
                .map(|member_id| SpeakingMember {
                    member_id: member_id.clone(),
                    level: 0.8,
                })
                .collect();
            let _ = self
                .events
                .send(CallEvent::ActiveSpeakers { speakers: levels });
        }
    }

    /// Simulate the engine reporting that frame encryption failed for a member.
    /// Without this, the black-video diagnostic path is untestable.
    pub fn report_encryption_failure(&self, member_id: &str) {
        let _ = self.events.send(CallEvent::FrameEncryptionState {
            member_id: member_id.to_owned(),
            state: matrix_rtc_media::FrameEncryptionState::MissingKey,
            diagnostic: matrix_rtc_media::FrameEncryptionDiagnostic::NoKeyInstalled,
        });
    }

    /// Simulate the engine reporting a refused media key.
    pub fn report_refused_key(&self, member_id: &str) {
        let _ = self.events.send(CallEvent::KeyDiscarded {
            member_id: member_id.to_owned(),
            key_index: Some(0),
            sender_user_id: Some("@fake0:example.org".to_owned()),
            sender_device_id: Some("FAKE0".to_owned()),
            reason: matrix_rtc_core::KeyRejection::SenderNotConfirmed,
        });
    }

    fn rebuild_tiles(&mut self) {
        let tiles =
            crate::media::derive_tiles(&self.participants, &HashSet::new(), &HashSet::new());
        let _ = self
            .tiles
            .send_replace(crate::media::roster_from(&tiles, &self.participants));
    }
}

#[async_trait(?Send)]
impl CallBackend for FakeBackend {
    async fn connect(&mut self, _request: ConnectRequest) -> Result<(), CallError> {
        if self.joined {
            return Err(CallError::AlreadyJoined);
        }
        self.joined = true;
        self.rebuild_tiles();
        Ok(())
    }

    async fn leave(&mut self) -> Result<(), CallError> {
        self.joined = false;
        self.constraints.lock().expect("constraints").clear();
        self.published.lock().expect("published").clear();
        let _ = self.tiles.send_replace(TileRoster::default());
        Ok(())
    }

    fn take_call_events(&mut self) -> Option<broadcast::Receiver<CallEvent>> {
        Some(self.events.subscribe())
    }

    fn take_tiles(&mut self) -> Option<watch::Receiver<TileRoster>> {
        Some(self.tiles_rx.clone())
    }

    fn participants(&self) -> Vec<Participant> {
        self.participants.clone()
    }

    fn tiles(&self) -> TileRoster {
        self.tiles.borrow().clone()
    }

    fn remote_track(
        &self,
        member_id: &str,
        kind: MediaStreamKind,
    ) -> Option<Arc<dyn RemoteTrackHandle>> {
        let member = self
            .participants
            .iter()
            .find(|p| p.member_id == member_id)?;
        // A member publishing no such stream is in the roster but has no track.
        // This is the normal "they have their camera off" case, not an error.
        if !member.streams.iter().any(|s| s.kind == kind) {
            return None;
        }
        Some(Arc::new(FakeTrack {
            kind,
            member: member_id.to_owned(),
            backend: events_of(self),
        }))
    }

    async fn publish(
        &self,
        options: PublishOptions,
    ) -> Result<Arc<dyn LocalTrackHandle>, CallError> {
        if !self.joined {
            return Err(CallError::NotJoined);
        }
        let track = Arc::new(FakeLocalTrack {
            kind: options.kind,
            state: Mutex::new(FakeTrackState {
                muted: options.muted,
                unpublished: false,
                video: Vec::new(),
                audio: Vec::new(),
            }),
        });
        self.published
            .lock()
            .expect("published")
            .insert(options.kind, track.clone());
        Ok(track)
    }

    async fn unpublish(&self, handle: Arc<dyn LocalTrackHandle>) -> Result<(), CallError> {
        if !self.joined {
            return Err(CallError::NotJoined);
        }
        handle
            .unpublish()
            .await
            .map_err(|e| CallError::classify_engine_error(&e.to_string()))
    }

    fn mute(&self, handle: &Arc<dyn LocalTrackHandle>, muted: bool) -> Result<(), CallError> {
        if !self.joined {
            return Err(CallError::NotJoined);
        }
        handle
            .set_muted(muted)
            .map_err(|e| CallError::classify_engine_error(&e.to_string()))
    }

    fn set_constraints(
        &self,
        member_id: &str,
        kind: MediaStreamKind,
        constraints: MediaConstraints,
    ) {
        self.constraints.lock().expect("constraints").push((
            member_id.to_owned(),
            kind,
            constraints,
        ));
    }

    fn set_lifecycle(&self, lifecycle: &SessionLifecycle) {
        *self.lifecycle.lock().expect("lifecycle") = lifecycle.clone();
    }

    fn is_connected(&self) -> bool {
        self.joined
    }
}

impl FakeBackend {
    /// Record a captured frame, as the transport would on `capture_video`.
    pub fn record_video(&self, kind: MediaStreamKind, frame: VideoFrame) {
        if let Some(track) = self.published.lock().expect("published").get(&kind) {
            track.push_video(frame);
        }
    }

    /// Record a captured audio frame.
    pub fn record_audio(&self, frame: AudioFrame) {
        let guard = self.published.lock().expect("published");
        if let Some(track) = guard.get(&MediaStreamKind::Microphone) {
            track.push_audio(frame);
        }
    }

    /// Mute a publication, as `set_muted` would.
    pub fn set_local_muted(&self, kind: MediaStreamKind, muted: bool) -> Result<(), CallError> {
        let guard = self.published.lock().expect("published");
        let track = guard.get(&kind).ok_or(CallError::NotJoined)?;
        track.set_muted_state(muted);
        Ok(())
    }

    /// Retract a publication, as `unpublish` would. Distinct from muting: the
    /// screen-share rule lives in this difference.
    pub async fn retract_local(&self, kind: MediaStreamKind) -> Result<(), CallError> {
        let guard = self.published.lock().expect("published");
        let track = guard.get(&kind).ok_or(CallError::NotJoined)?;
        track.unpublish_state();
        Ok(())
    }
}

fn events_of(backend: &FakeBackend) -> broadcast::Sender<CallEvent> {
    backend.events.clone()
}

struct FakeTrack {
    kind: MediaStreamKind,
    member: String,
    backend: broadcast::Sender<CallEvent>,
}

// The transport traits are `?Send` on wasm32 — the browser has one thread for
// the window, so a future that must be `Send` cannot exist there. The impl has
// to declare the same bound or the generated signatures do not match.
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
impl RemoteTrackHandle for FakeTrack {
    fn kind(&self) -> MediaStreamKind {
        self.kind
    }

    fn video_frames(
        &self,
    ) -> Option<matrix_rtc_media::transport::FrameStream<'static, VideoFrame>> {
        if self.kind == MediaStreamKind::Microphone {
            return None;
        }
        // Deliberately paced. A stream that is always `Ready` never returns
        // `Pending`, so the consuming task never yields — and a task that never
        // yields cannot be aborted, and pins a core. A real transport awaits its
        // socket; the fake has to await a timer for the same reason.
        // A never-ending stream of generated frames, with the member's id encoded
        // in the luma so a test can prove the right bytes reached the right slot.
        let member = self.member.clone();
        let kind = self.kind;
        let backend = self.backend.clone();
        Some(Box::pin(futures_util::stream::unfold(
            (0u64, member, kind, backend),
            |(n, member, kind, backend)| async move {
                // See above: yield, so the pump is cancellable and does not spin.
                tokio::time::sleep(std::time::Duration::from_millis(33)).await;
                if n == 1 {
                    // Announce the stream exactly as the real transport does, so
                    // the actor's event path is exercised too.
                    let _ = backend.send(CallEvent::StreamStarted {
                        member_id: member.clone(),
                        kind,
                    });
                }
                let tag = member.bytes().fold(0u8, |a, b| a.wrapping_add(b));
                let width = 64u32;
                let height = 36u32;
                let cw = width.div_ceil(2) as usize;
                let chh = height.div_ceil(2) as usize;
                Some((
                    VideoFrame {
                        buffer: matrix_rtc_media::I420Buffer {
                            width,
                            height,
                            data_y: vec![tag.wrapping_add(n as u8); (width * height) as usize],
                            stride_y: width,
                            data_u: vec![128; cw * chh],
                            stride_u: cw as u32,
                            data_v: vec![128; cw * chh],
                            stride_v: cw as u32,
                        },
                        rotation: matrix_rtc_media::VideoRotation::Deg0,
                        timestamp_us: n as i64 * 33_000,
                    },
                    (n + 1, member, kind, backend),
                ))
            },
        )))
    }

    fn audio_frames(
        &self,
    ) -> Option<matrix_rtc_media::transport::FrameStream<'static, AudioFrame>> {
        if self.kind != MediaStreamKind::Microphone {
            return None;
        }
        // 10 ms of 48 kHz mono: 20 ms would be the usual chunk size.
        Some(Box::pin(futures_util::stream::unfold(
            0u64,
            |n| async move {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                Some((
                    AudioFrame {
                        data: vec![0; 480],
                        sample_rate: 48_000,
                        num_channels: 1,
                        samples_per_channel: 480,
                    },
                    n + 1,
                ))
            },
        )))
    }
}

struct FakeTrackState {
    muted: bool,
    unpublished: bool,
    video: Vec<VideoFrame>,
    audio: Vec<AudioFrame>,
}

struct FakeLocalTrack {
    kind: MediaStreamKind,
    state: Mutex<FakeTrackState>,
}

impl FakeLocalTrack {
    fn muted(&self) -> bool {
        self.state.lock().expect("fake track").muted
    }

    fn was_unpublished(&self) -> bool {
        self.state.lock().expect("fake track").unpublished
    }

    fn video(&self) -> Vec<VideoFrame> {
        self.state.lock().expect("fake track").video.clone()
    }

    fn audio(&self) -> Vec<AudioFrame> {
        self.state.lock().expect("fake track").audio.clone()
    }

    fn set_muted_state(&self, muted: bool) {
        self.state.lock().expect("fake track").muted = muted;
    }

    fn unpublish_state(&self) {
        self.state.lock().expect("fake track").unpublished = true;
    }

    fn push_video(&self, frame: VideoFrame) {
        self.state.lock().expect("fake track").video.push(frame);
    }

    fn push_audio(&self, frame: AudioFrame) {
        self.state.lock().expect("fake track").audio.push(frame);
    }
}

#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
impl LocalTrackHandle for FakeLocalTrack {
    fn kind(&self) -> MediaStreamKind {
        self.kind
    }

    fn set_muted(&self, muted: bool) -> Result<(), matrix_rtc_media::TransportError> {
        self.set_muted_state(muted);
        Ok(())
    }

    async fn unpublish(&self) -> Result<(), matrix_rtc_media::TransportError> {
        self.unpublish_state();
        Ok(())
    }

    async fn capture_audio(
        &self,
        frame: AudioFrame,
    ) -> Result<(), matrix_rtc_media::TransportError> {
        self.push_audio(frame);
        Ok(())
    }

    fn capture_video(&self, frame: VideoFrame) -> Result<(), matrix_rtc_media::TransportError> {
        self.push_video(frame);
        Ok(())
    }
}

/// Colour bars with a scrolling band, so a stalled pump, a wrong stride and a
/// wrong aspect fit are all *visible* rather than merely plausible.
pub fn colour_bars(width: u32, height: u32, elapsed_ms: u64, seed: u8) -> VideoFrame {
    use crate::frame::PixelFormat;

    let w = width as usize;
    let h = height as usize;
    let cw = PixelFormat::chroma_width(width) as usize;
    let ch = PixelFormat::chroma_height(height) as usize;

    let mut luma = vec![0u8; w * h];
    let mut cb = vec![128u8; cw * ch];
    let mut cr = vec![128u8; cw * ch];

    // A distinct luma bias per member, so a mis-keyed tile — one member's video
    // drawn in another's slot — is obvious at a glance.
    let bias = 16u8.wrapping_add((seed % 7) * 12);
    let band = ((elapsed_ms / 33) as usize) % h.max(1);
    for row in 0..h {
        for col in 0..w {
            let bar = col * 8 / w.max(1);
            luma[row * w + col] = bias.saturating_add((bar as u8).saturating_mul(26));
        }
    }
    for row in band..h.min(band + 4) {
        for col in 0..w {
            luma[row * w + col] = 235;
        }
    }
    for row in 0..ch {
        for col in 0..cw {
            let bar = col * 6 / cw.max(1);
            cb[row * cw + col] = 96u8.saturating_add((bar as u8).saturating_mul(14));
            cr[row * cw + col] = 240u8.saturating_sub((bar as u8).saturating_mul(18));
        }
    }

    VideoFrame {
        buffer: matrix_rtc_media::I420Buffer {
            width,
            height,
            data_y: luma,
            stride_y: width,
            data_u: cb,
            stride_u: width.div_ceil(2),
            data_v: cr,
            stride_v: width.div_ceil(2),
        },
        rotation: matrix_rtc_media::VideoRotation::Deg0,
        timestamp_us: (elapsed_ms * 1000) as i64,
    }
}

/// A standalone colour-bar frame in Sages' own type, for renderer tests that do
/// not want the engine's `VideoFrame` at all.
pub fn colour_bar_frame(
    width: u32,
    height: u32,
    elapsed_ms: u64,
    seed: u8,
) -> crate::frame::VideoFrame {
    let engine = colour_bars(width, height, elapsed_ms, seed);
    crate::media::video_frame(engine.buffer, engine.rotation, engine.timestamp_us)
}

/// The roster: our own membership, then N fake members. One has no camera (so the
/// avatar path is covered), one is muted, one raises a hand (so the hero ranking
/// is exercised), and one shares a screen.
fn roster(config: &FakeConfig) -> (Vec<Participant>, String) {
    let mut participants = Vec::with_capacity(config.members + 1);
    let own = "!fake:local".to_owned();
    participants.push(Participant {
        member_id: own.clone(),
        user_id: "@you:example.org".to_owned(),
        device_id: Some("FAKEDEVICE".to_owned()),
        is_local: true,
        connection: matrix_rtc_media::ConnectionState::Connected,
        unable_to_decrypt: None,
        streams: vec![
            StreamState {
                kind: MediaStreamKind::Microphone,
                muted: false,
            },
            StreamState {
                kind: MediaStreamKind::Camera,
                muted: !config.publish_camera,
            },
        ],
        hand_raised_at_ms: None,
        hand_raised_position: None,
        joined_at_ms: Some(0),
    });
    for index in 0..config.members {
        let mut streams = vec![
            StreamState {
                kind: MediaStreamKind::Microphone,
                muted: index % 3 == 2,
            },
            StreamState {
                kind: MediaStreamKind::Camera,
                muted: index % 3 == 1,
            },
        ];
        if config.screen_sharer && index == 0 {
            streams.push(StreamState {
                kind: MediaStreamKind::ScreenShare,
                muted: false,
            });
        }
        participants.push(Participant {
            member_id: format!("!fake:{index}"),
            user_id: format!("@fake{index}:example.org"),
            device_id: Some(format!("FAKE{index}")),
            is_local: false,
            connection: matrix_rtc_media::ConnectionState::Connected,
            streams,
            hand_raised_at_ms: (index == 1).then_some(1_000),
            hand_raised_position: (index == 1).then_some(1),
            unable_to_decrypt: None,
            joined_at_ms: Some(1_000 + index as u64),
        });
    }
    (participants, own)
}

/// A person tile and a share tile for one member, for tests of the
/// two-tiles-per-person layout.
pub fn both_tiles_for(member_id: &str) -> [TileId; 2] {
    [
        TileId::new(member_id, TileKind::Person),
        TileId::new(member_id, TileKind::ScreenShare),
    ]
}

/// The connection state a connected fake call reports.
pub const FAKE_CONNECTION: ConnectionState = ConnectionState::Connected;

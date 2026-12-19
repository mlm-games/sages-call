//! The UniFFI surface: flat records for what crosses the boundary, plus the
//! object and traits a host drives a call through.
//!
//! Everything lives in this one module and this one crate, and that is not an
//! accident. `#[derive(uniffi::…)]` expands to `crate::UniFfiTag`, a tag only
//! `setup_scaffolding!()` declares — so a type here cannot be lifted and
//! lowered against a tag declared in the cdylib that links us. Splitting types
//! from objects would mean two tags, and a value that one side raises and the
//! other cannot read.
//!
//! What is *not* here, and deliberately: a platform abstraction for
//! permissions, foreground services, audio routing or PiP. Those have no
//! portable Rust expression, Kotlin and desktop already own them, and pretending
//! otherwise moves the problem rather than solving it.

use std::pin::Pin;
use std::sync::Arc;

use matrix_rtc_media::MediaStreamKind;

use crate::actor::{CallHandle, CallIntent as RustCallIntent};
use crate::errors::CallError;
use crate::frame::{PixelFormat, Plane, Rotation, VideoFrame};
use crate::state::{
    CallState, ConnectionState, Diagnostic, DiagnosticKind, LocalMediaState, Severity, Tile,
    TileKind,
};

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum FfiPixelFormat {
    I420,
    Nv12,
}

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum FfiRotation {
    Deg0,
    Deg90,
    Deg180,
    Deg270,
}

impl From<Rotation> for FfiRotation {
    fn from(value: Rotation) -> Self {
        match value {
            Rotation::Deg0 => Self::Deg0,
            Rotation::Deg90 => Self::Deg90,
            Rotation::Deg180 => Self::Deg180,
            Rotation::Deg270 => Self::Deg270,
        }
    }
}

impl From<FfiRotation> for Rotation {
    fn from(value: FfiRotation) -> Self {
        match value {
            FfiRotation::Deg0 => Self::Deg0,
            FfiRotation::Deg90 => Self::Deg90,
            FfiRotation::Deg180 => Self::Deg180,
            FfiRotation::Deg270 => Self::Deg270,
        }
    }
}

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum FfiTileKind {
    Person,
    ScreenShare,
}

impl From<TileKind> for FfiTileKind {
    fn from(value: TileKind) -> Self {
        match value {
            TileKind::Person => Self::Person,
            TileKind::ScreenShare => Self::ScreenShare,
        }
    }
}

#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct FfiPlane {
    /// Row-major samples. May be longer than `stride * height` when the producer
    /// padded the buffer; the extra bytes are never read.
    pub data: Vec<u8>,
    /// Bytes per row. May exceed the visible width, so it is carried rather than
    /// derived.
    pub stride: u32,
}

#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct FfiVideoFrame {
    pub format: FfiPixelFormat,
    pub width: u32,
    pub height: u32,
    /// I420: `[Y, U, V]`. NV12: `[Y, UV]`.
    pub planes: Vec<FfiPlane>,
    /// Capture time in microseconds. Local capture should use a monotonic clock;
    /// the transport's own clock arrives with remote frames and is never
    /// subtracted from a local one.
    pub timestamp_us: i64,
    pub rotation: FfiRotation,
}

impl FfiVideoFrame {
    /// Convert into the internal frame. Fails on a plane count or dimension the
    /// format cannot have, which is the cheap place to catch a host handing over
    /// a buffer it mis-sized.
    pub fn into_rust(self) -> Result<VideoFrame, crate::frame::FrameError> {
        let frame = VideoFrame {
            format: match self.format {
                FfiPixelFormat::I420 => PixelFormat::I420,
                FfiPixelFormat::Nv12 => PixelFormat::Nv12,
            },
            width: self.width,
            height: self.height,
            planes: self
                .planes
                .into_iter()
                .map(|plane| Plane::new(plane.data, plane.stride))
                .collect(),
            timestamp_us: self.timestamp_us,
            rotation: self.rotation.into(),
            received_at: std::time::Instant::now(),
        };
        frame.validate()?;
        Ok(frame)
    }
}

#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct FfiPcmFrame {
    /// Interleaved little-endian `i16` samples: `samples_per_channel * channels
    /// * 2` bytes, an odd trailing byte ignored.
    ///
    /// Bytes rather than a short array because that is what `AudioRecord.read`
    /// already hands a Kotlin caller, and because the only sequence type a
    /// UniFFI binding gives back for integers is a boxed `List<Short>` — which
    /// would allocate ~192k objects a second at 48 kHz, in the one path that
    /// cannot afford a collection.
    pub data: Vec<u8>,
    pub sample_rate: u32,
    pub channels: u16,
    pub samples_per_channel: u32,
}

fn pcm_from_bytes(data: &[u8]) -> Vec<i16> {
    data.chunks_exact(2)
        .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
        .collect()
}

fn pcm_to_bytes(samples: &[i16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len() * 2);
    for sample in samples {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

impl From<FfiPcmFrame> for crate::capture::PcmFrame {
    fn from(value: FfiPcmFrame) -> Self {
        Self {
            data: pcm_from_bytes(&value.data),
            sample_rate: value.sample_rate,
            channels: value.channels,
            samples_per_channel: value.samples_per_channel,
        }
    }
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct FfiTile {
    /// The MatrixRTC membership ID, **not** a user ID: one user on two devices
    /// is two memberships, so keying a UI by user ID merges two live streams.
    pub member_id: String,
    pub user_id: String,
    pub kind: FfiTileKind,
    pub has_video: bool,
    pub microphone_muted: bool,
    pub speaking: bool,
    pub hero: bool,
    pub is_local: bool,
    pub reachable: bool,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct FfiDiagnostic {
    pub kind: FfiDiagnosticKind,
    /// `warning`, `error` or `fatal`.
    pub severity: String,
    pub message: String,
    pub member_id: Option<String>,
}

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum FfiDiagnosticKind {
    TransportUnavailable,
    AuthServiceUnreachable,
    SfuUnreachable,
    Signalling,
    Encryption,
    NoMedia,
    PermissionDenied,
    MediaDevice,
    NetworkLost,
    Internal,
}

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum FfiConnectionState {
    Idle,
    Connecting,
    Connected,
    Reconnecting,
    Failed,
    Ended,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct FfiLocalMediaState {
    pub microphone_enabled: bool,
    pub camera_enabled: bool,
    pub screen_share_enabled: bool,
    /// A screen-share publication is up **and unmuted**. Distinct from
    /// `screen_share_enabled`, because a share that is published-but-stopped
    /// looks enabled and shows nothing.
    pub is_screen_sharing: bool,
    /// "front" or "back": which way the local camera faces.
    pub camera_facing: String,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct FfiPlayback {
    pub member_id: String,
    pub muted: bool,
    pub volume: f32,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct FfiCallState {
    pub connection: FfiConnectionState,
    /// Ranked, index 0 first. Render in this order; re-sorting by speaking
    /// undoes the engine's damping.
    pub tiles: Vec<FfiTile>,
    pub local: FfiLocalMediaState,
    pub diagnostics: Vec<FfiDiagnostic>,
    /// Audio level 0.0..=1.0 per membership. Empty when the engine reports no
    /// level, which is not the same as silence.
    pub audio_levels: Vec<FfiAudioLevel>,
    /// Per-member playback overrides ("mute for me" / volume), only where
    /// they differ from the defaults.
    pub playback: Vec<FfiPlayback>,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct FfiAudioLevel {
    pub member_id: String,
    pub level: f32,
    pub active: bool,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct FfiMembership {
    pub member_id: String,
    pub user_id: String,
    pub is_local: bool,
    pub reachable: bool,
    /// Streams this membership is publishing, in its own order.
    pub streams: Vec<FfiStreamState>,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct FfiStreamState {
    pub kind: FfiStreamKind,
    pub muted: bool,
}

/// Which stream in a membership this is. An enum rather than a string so a host
/// cannot match on a typo, and so a kind added upstream is a compile error here
/// instead of a silently-empty roster.
#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum FfiStreamKind {
    Microphone,
    Camera,
    ScreenShare,
    ScreenShareAudio,
    Data,
}

fn stream_kind(kind: MediaStreamKind) -> FfiStreamKind {
    match kind {
        MediaStreamKind::Microphone => FfiStreamKind::Microphone,
        MediaStreamKind::Camera => FfiStreamKind::Camera,
        MediaStreamKind::ScreenShare => FfiStreamKind::ScreenShare,
        MediaStreamKind::ScreenShareAudio => FfiStreamKind::ScreenShareAudio,
        MediaStreamKind::Data => FfiStreamKind::Data,
    }
}

/// Pixels for one tile, converted to the layout a 2D UI uploads directly.
///
/// The conversion happens here rather than in the host because the host is a
/// Compose `ImageBitmap`, which wants RGBA, and a per-frame YUV loop written in
/// Kotlin is the difference between a call that holds its frame rate and one
/// that does not.
///
/// Rotation is **baked into the returned pixels**, so `width` and `height` are
/// already swapped for a transposed frame. The renderer never rotates: a shader
/// that forgets is how a portrait stream ends up side-lying.
#[derive(uniffi::Record, Clone, Debug)]
pub struct FfiFrameSnapshot {
    /// Advances once per published frame. Unchanged means "nothing to upload".
    pub generation: u64,
    /// Dimensions of `rgba`, after rotation.
    pub width: u32,
    pub height: u32,
    /// RGBA8888, `stride == width * 4`. Empty when the tile has no frame yet.
    pub rgba: Vec<u8>,
    /// Milliseconds since the frame arrived locally. Measured on our clock, not
    /// the transport's.
    pub age_ms: u64,
    /// True when the tile is up but nothing has arrived recently — the state a
    /// UI must show as "no media" rather than draw as a frozen picture.
    pub stale: bool,
}

fn sample(plane: &Plane, stride: usize, x: usize, y: usize) -> u8 {
    let row = y * stride;
    plane.data.get(row + x).copied().unwrap_or(0)
}

/// Limited-range BT.709, the matrix and range a MatrixRTC stream carries.
///
/// Stated explicitly because it is a choice and not a fact: the range and matrix
/// come from the sender's capture path and are never negotiated, and a decoder
/// that assumes BT.601 on a BT.709 stream shows washed-out reds.
fn yuv_to_rgb(y: u8, cb: u8, cr: u8) -> (u8, u8, u8) {
    let y = (y as f32 - 16.0) * (255.0 / 219.0);
    let cb = cb as f32 - 128.0;
    let cr = cr as f32 - 128.0;
    let r = y + 1.7927410 * cr;
    let g = y - 0.2132486 * cb - 0.5329093 * cr;
    let b = y + 2.1124018 * cb;
    (
        r.round().clamp(0.0, 255.0) as u8,
        g.round().clamp(0.0, 255.0) as u8,
        b.round().clamp(0.0, 255.0) as u8,
    )
}

/// Convert a frame to upright RGBA8888.
///
/// Reads chroma through the plane's own stride and chroma dimensions, so a
/// padded decoder buffer or an odd frame size does not skew every row after the
/// first.
pub fn frame_to_rgba(frame: &VideoFrame) -> Result<Vec<u8>, crate::frame::FrameError> {
    frame.validate()?;
    let chroma_w = PixelFormat::chroma_width(frame.width) as usize;
    let chroma_h = PixelFormat::chroma_height(frame.height) as usize;
    let width = frame.width as usize;
    let height = frame.height as usize;

    let (y_plane, uv_planes): (Option<&Plane>, Vec<&Plane>) = match frame.format {
        PixelFormat::I420 => (
            frame.planes.first(),
            frame.planes.iter().skip(1).take(2).collect(),
        ),
        PixelFormat::Nv12 => (
            frame.planes.first(),
            frame.planes.iter().skip(1).take(1).collect(),
        ),
    };
    let y_plane = y_plane.expect("validated above");

    let transposed = frame.rotation.is_transposed();
    let out_w = if transposed { height } else { width };
    let out_h = if transposed { width } else { height };
    let mut out = vec![0u8; out_w * out_h * 4];

    for out_y in 0..out_h {
        for out_x in 0..out_w {
            let (x, y) = match frame.rotation {
                Rotation::Deg0 => (out_x, out_y),
                Rotation::Deg90 => (out_y, height.saturating_sub(1).saturating_sub(out_x)),
                Rotation::Deg180 => (
                    out_w.saturating_sub(1).saturating_sub(out_x),
                    out_h.saturating_sub(1).saturating_sub(out_y),
                ),
                Rotation::Deg270 => (width.saturating_sub(1).saturating_sub(out_y), out_x),
            };

            let luma = sample(
                y_plane,
                y_plane.stride as usize,
                x.min(width - 1),
                y.min(height - 1),
            );
            let (cb, cr) = match frame.format {
                PixelFormat::I420 => (
                    sample(
                        uv_planes[0],
                        uv_planes[0].stride as usize,
                        (x / 2).min(chroma_w - 1),
                        (y / 2).min(chroma_h - 1),
                    ),
                    sample(
                        uv_planes[1],
                        uv_planes[1].stride as usize,
                        (x / 2).min(chroma_w - 1),
                        (y / 2).min(chroma_h - 1),
                    ),
                ),
                PixelFormat::Nv12 => {
                    let plane = uv_planes[0];
                    let stride = plane.stride as usize;
                    let base = (y / 2).min(chroma_h - 1) * stride + (x / 2).min(chroma_w - 1) * 2;
                    (
                        plane.data.get(base).copied().unwrap_or(0),
                        plane.data.get(base + 1).copied().unwrap_or(0),
                    )
                }
            };

            let (r, g, b) = yuv_to_rgb(luma, cb, cr);
            let at = (out_y * out_w + out_x) * 4;
            out[at] = r;
            out[at + 1] = g;
            out[at + 2] = b;
            out[at + 3] = 255;
        }
    }
    Ok(out)
}

fn severity_text(severity: Severity) -> String {
    match severity {
        Severity::Warning => "warning",
        Severity::Error => "error",
        Severity::Fatal => "fatal",
    }
    .to_owned()
}

fn diagnostic_kind(kind: DiagnosticKind) -> FfiDiagnosticKind {
    match kind {
        DiagnosticKind::TransportUnavailable => FfiDiagnosticKind::TransportUnavailable,
        DiagnosticKind::AuthServiceUnreachable => FfiDiagnosticKind::AuthServiceUnreachable,
        DiagnosticKind::SfuUnreachable => FfiDiagnosticKind::SfuUnreachable,
        DiagnosticKind::Signalling => FfiDiagnosticKind::Signalling,
        DiagnosticKind::Encryption => FfiDiagnosticKind::Encryption,
        DiagnosticKind::NoMedia => FfiDiagnosticKind::NoMedia,
        DiagnosticKind::PermissionDenied => FfiDiagnosticKind::PermissionDenied,
        DiagnosticKind::MediaDevice => FfiDiagnosticKind::MediaDevice,
        DiagnosticKind::NetworkLost => FfiDiagnosticKind::NetworkLost,
        DiagnosticKind::Internal => FfiDiagnosticKind::Internal,
    }
}

fn connection_state(state: ConnectionState) -> FfiConnectionState {
    match state {
        ConnectionState::Idle => FfiConnectionState::Idle,
        ConnectionState::OpeningSlot | ConnectionState::Joining => FfiConnectionState::Connecting,
        ConnectionState::Connected => FfiConnectionState::Connected,
        ConnectionState::Reconnecting => FfiConnectionState::Reconnecting,
        ConnectionState::Failed => FfiConnectionState::Failed,
        ConnectionState::Ended => FfiConnectionState::Ended,
    }
}

fn to_ffi_tile(tile: &Tile) -> FfiTile {
    FfiTile {
        member_id: tile.id.member_id.clone(),
        user_id: tile.user_id.clone(),
        kind: tile.id.kind.into(),
        has_video: tile.has_video,
        microphone_muted: tile.microphone_muted,
        speaking: tile.speaking,
        hero: tile.hero,
        is_local: tile.is_local,
        reachable: tile.reachable,
    }
}

fn to_ffi_diagnostic(diagnostic: &Diagnostic) -> FfiDiagnostic {
    FfiDiagnostic {
        kind: diagnostic_kind(diagnostic.kind),
        severity: severity_text(diagnostic.severity),
        message: diagnostic.message.clone(),
        member_id: diagnostic.member_id.clone(),
    }
}

fn local_media(state: &LocalMediaState) -> FfiLocalMediaState {
    FfiLocalMediaState {
        microphone_enabled: state.microphone_enabled,
        camera_enabled: state.camera_enabled,
        screen_share_enabled: state.screen_share_enabled,
        is_screen_sharing: state.is_screen_sharing,
        camera_facing: match state.camera_facing {
            crate::state::CameraFacing::Front => "front".into(),
            crate::state::CameraFacing::Back => "back".into(),
        },
    }
}

pub fn to_ffi_state(state: &CallState) -> FfiCallState {
    FfiCallState {
        connection: connection_state(state.connection),
        tiles: state.tiles.iter().map(to_ffi_tile).collect(),
        local: local_media(&state.local),
        diagnostics: state.diagnostics.iter().map(to_ffi_diagnostic).collect(),
        audio_levels: state
            .audio_levels
            .iter()
            .map(|(member_id, level)| FfiAudioLevel {
                member_id: member_id.clone(),
                level: *level,
                active: state.active_speakers.contains(member_id),
            })
            .collect(),
        playback: {
            let ids: std::collections::HashSet<&str> = state
                .playback_muted
                .keys()
                .chain(state.playback_volumes.keys())
                .map(|id| id.as_str())
                .collect();
            let mut playback: Vec<FfiPlayback> = ids
                .into_iter()
                .map(|member_id| FfiPlayback {
                    member_id: member_id.to_owned(),
                    muted: state.playback_muted(member_id),
                    volume: state.playback_volume(member_id),
                })
                .collect();
            playback.sort_by(|a, b| a.member_id.cmp(&b.member_id));
            playback
        },
    }
}

pub fn to_ffi_members(state: &CallState) -> Vec<FfiMembership> {
    state
        .members
        .iter()
        .map(|member| FfiMembership {
            member_id: member.member_id.clone(),
            user_id: member.user_id.clone(),
            is_local: member.is_local,
            reachable: member.reachable,
            streams: member
                .streams
                .iter()
                .map(|stream| FfiStreamState {
                    kind: stream_kind(stream.kind),
                    muted: stream.muted,
                })
                .collect(),
        })
        .collect()
}

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum FfiCallIntent {
    /// Open a slot and ring the room.
    StartCall,
    /// Open a slot and ring the room for a voice-only DM call.
    StartCallVoiceDm,
    /// Join an existing call. Never opens a slot, never rings.
    JoinExisting,
    /// Join an existing voice DM call. Never opens a slot, never rings.
    JoinExistingVoiceDm,
}

impl FfiCallIntent {
    fn into_rust(self) -> crate::actor::CallIntent {
        match self {
            Self::StartCall => crate::actor::CallIntent::StartCall,
            Self::StartCallVoiceDm => crate::actor::CallIntent::StartCallVoiceDm,
            Self::JoinExisting => crate::actor::CallIntent::JoinExisting,
            Self::JoinExistingVoiceDm => crate::actor::CallIntent::JoinExistingVoiceDm,
        }
    }
}

#[derive(uniffi::Error, Debug, thiserror::Error)]
pub enum FfiCallError {
    #[error("{0}")]
    Failed(String),
    /// A failure classified by the engine, so the host can branch on the
    /// reason instead of matching strings.
    #[error("{message}")]
    Classified {
        kind: FfiDiagnosticKind,
        message: String,
    },
}

impl From<crate::errors::CallError> for FfiCallError {
    fn from(error: crate::errors::CallError) -> Self {
        let diagnostic = error.diagnostic();
        Self::Classified {
            kind: diagnostic_kind(diagnostic.kind),
            message: error.to_string(),
        }
    }
}

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum FfiElementCallCompat {
    /// Current MSC4143 and MSC4354 only. The default, and the only mode a
    /// spec-current peer can read.
    Off,
    /// Element Call's former `matrix_2_0` mode. matrix-rust-rtc v0.5 no longer
    /// writes that dialect: the real backend warns and joins spec-current.
    StickyEvents,
    /// The `compatibility` mode — membership as pre-MSC4354 room state, and the
    /// default in both Element Call implementations. Nothing about such a call
    /// is visible to a spec-current peer.
    StateEvents,
}

/// Everything the host decides about how a call joins, in one value.
///
/// Passed rather than read from a global because these are per-join decisions:
/// the same install interoperates with Element Call in one room and with a
/// spec-current peer in another.
#[derive(uniffi::Record, Clone)]
pub struct FfiCallConfig {
    /// `None` uses the engine default, `m.call#ROOM`.
    pub slot_id: Option<String>,
    /// An explicit SFU WebSocket URL that overrides `/rtc/transports`
    /// discovery. `None` leaves discovery to the engine.
    pub livekit_service_url_fallback: Option<String>,
    pub element_call_compat: FfiElementCallCompat,
    /// Whether a peer's device must be cross-signed before its media key is
    /// trusted. `false` accepts keys from any device in the call — needed only
    /// where cross-signing is not set up, since the default discards those keys
    /// and leaves the call permanently silent.
    pub require_cross_signed_sender: bool,
}

impl FfiCallConfig {
    pub fn into_rust(self) -> crate::actor::StartRequest {
        crate::actor::StartRequest {
            slot_id: self.slot_id.filter(|value| !value.is_empty()),
            livekit_service_url_fallback: self
                .livekit_service_url_fallback
                .filter(|value| !value.is_empty()),
            element_call_compat: match self.element_call_compat {
                FfiElementCallCompat::Off => crate::backend::ElementCallCompat::Off,
                FfiElementCallCompat::StickyEvents => {
                    crate::backend::ElementCallCompat::StickyEvents
                }
                FfiElementCallCompat::StateEvents => crate::backend::ElementCallCompat::StateEvents,
            },
            sender_verification: if self.require_cross_signed_sender {
                crate::backend::SenderVerification::RequireCrossSigned
            } else {
                crate::backend::SenderVerification::AllowUnverified
            },
            ..Default::default()
        }
    }
}

/// State changes, pushed rather than polled.
///
/// The observer runs on Sages' runtime and never on a UI thread, so a host must
/// hand the value to its own dispatcher rather than mutating Compose state inline.
#[uniffi::export(with_foreign)]
pub trait FfiCallObserver: Send + Sync {
    fn on_state_changed(&self, state: FfiCallState);
}

/// "Something changed, repaint." Separate from the state observer because a
/// frame arriving is not a state change, and coalescing the two would make video
/// wait on roster updates.
#[uniffi::export(with_foreign)]
pub trait FfiRedraw: Send + Sync {
    fn request_redraw(&self);
}

/// Playback, owned by the host.
///
/// The mixer already resamples and remixes to whatever this reports, so the host
/// states the format its device wants rather than adapting to the engine's.
/// Android writes to `AudioTrack` on `VOICE_COMMUNICATION`; desktop to `cpal`.
#[uniffi::export(with_foreign)]
pub trait FfiAudioSink: Send + Sync {
    fn sample_rate(&self) -> u32;
    fn channels(&self) -> u16;
    /// Interleaved little-endian `i16`, the same shape [`FfiPcmFrame::data`]
    /// travels in — `AudioTrack.write` takes it as-is.
    fn write(&self, data: Vec<u8>);
    fn set_speakerphone(&self, on: bool);
    fn stop(&self);
}

/// Adapts the host's sink to the internal trait.
///
/// `write` copies, which for a 10 ms mono chunk is ~2 kB — cheaper by far than
/// the alternative of handing the engine a buffer the host might reclaim.
pub struct ForeignAudioSink {
    inner: Arc<dyn FfiAudioSink>,
}

impl ForeignAudioSink {
    pub fn new(inner: Arc<dyn FfiAudioSink>) -> Self {
        Self { inner }
    }
}

impl crate::capture::AudioSink for ForeignAudioSink {
    fn format(&self) -> crate::capture::SinkFormat {
        crate::capture::SinkFormat {
            sample_rate: self.inner.sample_rate(),
            channels: self.inner.channels(),
        }
    }

    fn write(&self, samples: &[i16]) -> Result<(), crate::capture::CaptureError> {
        self.inner.write(pcm_to_bytes(samples));
        Ok(())
    }

    fn set_speakerphone(&self, on: bool) {
        self.inner.set_speakerphone(on);
    }

    fn stop(&self) {
        self.inner.stop();
    }
}

/// How to turn a room ID into a joined call.
///
/// Implemented by Sages, not here. Sages owns the `Client`, the `SyncService` and
/// the account registry, and none of that crosses a UniFFI boundary — so Sages
/// installs a factory once at startup and this crate never learns what a
/// `matrix_sdk::Room` is.
///
/// A factory rather than a constructor argument, because a UniFFI object must be
/// constructible from the host and the host cannot hand Rust an SDK room.
pub trait CallFactory: Send + Sync + 'static {
    /// Open a call in `room_id`, on Sages' own runtime, playing into `sink`.
    /// The implementation already holds that runtime; nothing crosses.
    ///
    /// `request` carries what the host decided about this join — slot, SFU
    /// fallback, dialect, key policy — so the factory passes them through rather
    /// than deciding them itself.
    fn open(
        &self,
        room_id: String,
        intent: RustCallIntent,
        request: crate::actor::StartRequest,
        sink: Arc<dyn FfiAudioSink>,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<CallHandle, CallError>> + Send>>;
}

static FACTORY: std::sync::OnceLock<Arc<dyn CallFactory>> = std::sync::OnceLock::new();
static RUNTIME: std::sync::OnceLock<tokio::runtime::Handle> = std::sync::OnceLock::new();

/// Install Sages' factory and runtime. Called once, from Sages' own startup,
/// before any host code touches a call.
///
/// Both are install-once. Silently replacing either would leave the first call's
/// actor talking to a runtime the second one does not know about — a call that
/// joins and then goes silent, which is close to undiagnosable from the host.
///
/// Returns `false` if either was already installed.
pub fn install(factory: Arc<dyn CallFactory>, rt: tokio::runtime::Handle) -> bool {
    let runtime = RUNTIME.set(rt).is_ok();
    let factory = FACTORY.set(factory).is_ok();
    runtime && factory
}

/// Whether the factory and runtime are installed, for a startup check that wants
/// to fail loudly rather than on the first join.
pub fn is_installed() -> bool {
    FACTORY.get().is_some() && RUNTIME.get().is_some()
}

/// How long without a frame before a tile is reported as showing nothing.
///
/// The actor's own [`crate::actor::NO_MEDIA_THRESHOLD`]: one number for "this
/// tile has no media", so a UI and a diagnostic cannot disagree about a call
/// that is merely busy.
const STALE_AFTER: std::time::Duration = crate::actor::NO_MEDIA_THRESHOLD;

/// A call, from the host's point of view.
#[derive(uniffi::Object)]
pub struct FfiCall {
    inner: CallHandle,
    /// Resolved tile slots, filled by [`Self::observe`] and [`Self::ensure_tile`].
    /// Cached here so the render loop can poll pixels synchronously instead of
    /// scheduling a future per frame.
    slots: Arc<
        std::sync::Mutex<std::collections::HashMap<crate::state::TileId, crate::frame::FrameSlot>>,
    >,
    /// Last converted frame per tile, keyed by its generation.
    snapshots: std::sync::Mutex<
        std::collections::HashMap<crate::state::TileId, (usize, u64, FfiFrameSnapshot)>,
    >,
    /// The last lifecycle reported, so a foreground toggle keeps its fields.
    lifecycle: std::sync::Mutex<crate::state::SessionLifecycle>,
    /// Observation tasks, aborted when the host drops the call.
    tasks: std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl Drop for FfiCall {
    fn drop(&mut self) {
        let tasks = std::mem::take(
            &mut *self
                .tasks
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
        );
        for task in tasks {
            task.abort();
        }
    }
}

fn empty_snapshot() -> FfiFrameSnapshot {
    FfiFrameSnapshot {
        generation: 0,
        width: 0,
        height: 0,
        rgba: Vec::new(),
        age_ms: 0,
        stale: true,
    }
}

fn snapshot_of(slot: &crate::frame::FrameSlot) -> FfiFrameSnapshot {
    let Some((frame, generation)) = slot.latest() else {
        return empty_snapshot();
    };
    let rgba = match crate::ffi::frame_to_rgba(&frame) {
        Ok(rgba) => rgba,
        // A frame the converter rejects must not take the render loop with it.
        Err(_) => return empty_snapshot(),
    };
    let age = slot.last_frame_age().unwrap_or_default();
    FfiFrameSnapshot {
        generation,
        width: if frame.rotation.is_transposed() {
            frame.height
        } else {
            frame.width
        },
        height: if frame.rotation.is_transposed() {
            frame.width
        } else {
            frame.height
        },
        rgba,
        age_ms: age.as_millis() as u64,
        stale: age > STALE_AFTER,
    }
}

/// Open a call in a room the host is already in, already joined.
///
/// A free function rather than a constructor, because UniFFI has no async
/// constructors and a *sync* one would have to either block on the join or
/// return a call that is not yet in a room. Both are worse than a name that says
/// it opens something.
///
/// `intent` is an argument rather than a later method because opening a slot and
/// ringing a room are part of *joining* the transport — a caller that got this
/// wrong would summon the room twice. `config` is one for the same reason: it
/// decides what goes on the wire, so reading it after the fact would let a call
/// start under one policy and continue under another.
///
/// `sink` comes in here rather than at `install`, because playback is per-call:
/// a second call after the first released its device must get a fresh one.
#[uniffi::export]
pub async fn open_call(
    room_id: String,
    intent: FfiCallIntent,
    config: FfiCallConfig,
    sink: Arc<dyn FfiAudioSink>,
) -> Result<Arc<FfiCall>, FfiCallError> {
    let factory = FACTORY
        .get()
        .ok_or_else(|| FfiCallError::Failed("the call factory has not been installed".into()))?;
    if room_id.trim().is_empty() {
        return Err(FfiCallError::Failed("room id is empty".into()));
    }
    let intent = intent.into_rust();
    let mut request = config.into_rust();
    // A start rings the room; the config has no ring field of its own.
    request.ring = intent.is_start();
    let handle = factory
        .open(room_id, intent, request, sink)
        .await
        .map_err(FfiCallError::from)?;
    Ok(Arc::new(FfiCall {
        inner: handle,
        slots: Default::default(),
        snapshots: Default::default(),
        lifecycle: std::sync::Mutex::new(crate::state::SessionLifecycle::default()),
        tasks: Default::default(),
    }))
}

#[uniffi::export]
impl FfiCall {
    /// Leave. Sends the Matrix leave and releases every publication.
    pub async fn leave(&self) -> Result<(), FfiCallError> {
        self.inner.leave().await.map_err(FfiCallError::from)
    }

    pub async fn set_microphone_enabled(&self, enabled: bool) -> Result<(), FfiCallError> {
        self.inner
            .set_microphone_enabled(enabled)
            .await
            .map_err(FfiCallError::from)
    }

    pub async fn set_camera_enabled(&self, enabled: bool) -> Result<(), FfiCallError> {
        self.inner
            .set_camera_enabled(enabled)
            .await
            .map_err(FfiCallError::from)
    }

    /// Publish, or retract. Retract rather than mute: a muted share leaves peers
    /// rendering an empty tile until it times out, which reads as a broken call
    /// rather than a finished one.
    pub async fn set_screen_share_enabled(&self, enabled: bool) -> Result<(), FfiCallError> {
        self.inner
            .set_screen_share_enabled(enabled)
            .await
            .map_err(FfiCallError::from)
    }

    pub async fn set_hand_raised(&self, raised: bool) -> Result<(), FfiCallError> {
        self.inner
            .set_hand_raised(raised)
            .await
            .map_err(FfiCallError::from)
    }

    pub async fn send_reaction(&self, emoji: String, name: String) -> Result<(), FfiCallError> {
        self.inner
            .send_reaction(&emoji, &name)
            .await
            .map_err(FfiCallError::from)
    }

    pub async fn set_member_playback_muted(
        &self,
        member_id: String,
        muted: bool,
    ) -> Result<(), FfiCallError> {
        self.inner
            .set_member_playback_muted(&member_id, muted)
            .await
            .map_err(FfiCallError::from)
    }

    pub async fn set_member_playback_volume(
        &self,
        member_id: String,
        volume: f32,
    ) -> Result<(), FfiCallError> {
        if !volume.is_finite() {
            return Err(FfiCallError::Failed("volume is not a number".into()));
        }
        self.inner
            .set_member_playback_volume(&member_id, volume.clamp(0.0, 1.0))
            .await
            .map_err(FfiCallError::from)
    }

    pub async fn switch_camera(&self) -> Result<(), FfiCallError> {
        self.inner.switch_camera().await.map_err(FfiCallError::from)
    }

    /// Hand a captured camera frame to the call. The host owns the camera; this
    /// crate only routes what it is given.
    pub fn push_camera_frame(&self, frame: FfiVideoFrame) -> Result<(), FfiCallError> {
        let frame = frame
            .into_rust()
            .map_err(|e| FfiCallError::Failed(e.to_string()))?;
        self.inner.push_camera_frame(frame);
        Ok(())
    }

    /// Hand captured screen pixels to the call. Android reaches these through
    /// `MediaProjection`, desktop through a PipeWire portal.
    pub fn push_screen_frame(&self, frame: FfiVideoFrame) -> Result<(), FfiCallError> {
        let frame = frame
            .into_rust()
            .map_err(|e| FfiCallError::Failed(e.to_string()))?;
        self.inner.push_screen_frame(frame);
        Ok(())
    }

    pub fn push_microphone_frame(&self, frame: FfiPcmFrame) -> Result<(), FfiCallError> {
        let expected = frame.samples_per_channel as usize * frame.channels as usize * 2;
        if frame.channels == 0
            || frame.sample_rate == 0
            || frame.data.len() < expected
            || frame.data.len() > expected + 1
        {
            return Err(FfiCallError::Failed(
                "invalid microphone frame: data does not match its declared shape".into(),
            ));
        }
        self.inner.push_microphone_frame(frame.into());
        Ok(())
    }

    /// Tell the engine how a tile is being rendered, so an off-screen one is
    /// paused rather than decoded for nobody. Physical pixels, not dp.
    pub fn set_render_hint(
        &self,
        member_id: String,
        kind: FfiTileKind,
        visible: bool,
        width_px: u32,
        height_px: u32,
        low_bandwidth: bool,
    ) {
        self.inner.set_render_hint(
            crate::state::TileId::new(member_id, tile_kind(kind)),
            crate::state::RenderHint {
                visible,
                width_px,
                height_px,
                low_bandwidth,
            },
        );
    }

    /// Resolve a tile's pixel slot. Idempotent, and already done for every
    /// observed tile — call it when a tile appears without a state notification.
    pub async fn ensure_tile(&self, member_id: String, kind: FfiTileKind) {
        let id = crate::state::TileId::new(member_id, tile_kind(kind));
        if self.has_slot(&id) {
            return;
        }
        let video = self.inner.video_for(id.clone()).await;
        self.store_slot(id, video.slot);
    }

    /// The tile's current pixels, or an empty snapshot when there are none.
    ///
    /// Synchronous on purpose: the render loop calls this once per frame, and
    /// making it a future would push a poll across FFI at frame rate for a value
    /// that is already in memory.
    pub fn latest_frame(&self, member_id: String, kind: FfiTileKind) -> FfiFrameSnapshot {
        let id = crate::state::TileId::new(member_id, tile_kind(kind));
        let Some(slot) = self.slot(&id) else {
            return empty_snapshot();
        };
        let identity = slot.identity();
        let generation = slot.generation();
        {
            let cache = self
                .snapshots
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if let Some((cached_slot, cached_generation, snapshot)) = cache.get(&id)
                && *cached_slot == identity
                && *cached_generation == generation
            {
                return snapshot.clone();
            }
        }
        let snapshot = snapshot_of(&slot);
        let mut cache = self
            .snapshots
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        {
            let slots = self.slots.lock().unwrap_or_else(|error| error.into_inner());
            cache.retain(|id, _| slots.contains_key(id));
        }
        cache.insert(id, (identity, generation, snapshot.clone()));
        snapshot
    }

    /// Report app lifecycle. Backgrounding pauses video decoding without ending
    /// the call, which is the difference between a call that survives being
    /// pocketed and one the SFU tears down.
    pub fn set_app_in_foreground(&self, foreground: bool) {
        let mut lifecycle = self
            .lifecycle
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        lifecycle.app_in_foreground = foreground;
        self.inner.set_lifecycle(lifecycle.clone());
    }

    pub fn current_state(&self) -> FfiCallState {
        to_ffi_state(&self.inner.state())
    }

    pub fn members(&self) -> Vec<FfiMembership> {
        to_ffi_members(&self.inner.state())
    }

    /// Push state changes and resolve the tiles they introduce.
    pub fn observe(&self, observer: Arc<dyn FfiCallObserver>) {
        self.spawn_observation(Some(observer), None);
    }

    /// Push repaint requests only, for a host that reads state by polling.
    pub fn observe_redraw(&self, redraw: Arc<dyn FfiRedraw>) {
        self.spawn_observation(None, Some(redraw));
    }
}

impl FfiCall {
    fn has_slot(&self, id: &crate::state::TileId) -> bool {
        self.slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(id)
    }

    fn slot(&self, id: &crate::state::TileId) -> Option<crate::frame::FrameSlot> {
        self.slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .cloned()
    }

    fn store_slot(&self, id: crate::state::TileId, slot: crate::frame::FrameSlot) {
        self.slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, slot);
    }

    fn spawn_observation(
        &self,
        observer: Option<Arc<dyn FfiCallObserver>>,
        redraw: Option<Arc<dyn FfiRedraw>>,
    ) {
        let Some(rt) = RUNTIME.get().cloned() else {
            return;
        };
        let handle = self.inner.clone();
        let slots = self.slots.clone();
        let task = rt.spawn(async move {
            let mut receiver = handle.subscribe();
            loop {
                // Clone before any `.await`: a `watch::Ref` borrows the channel,
                // and holding it across a yield stalls every writer.
                let state = receiver.borrow().clone();
                let mut live = Vec::with_capacity(state.tiles.len());
                for tile in &state.tiles {
                    let id = tile.id.clone();
                    let slots = slots.clone();
                    let video = handle.video_for(id.clone()).await;
                    slots
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(id.clone(), video.slot);
                    live.push(id);
                }
                slots
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .retain(|id, _| live.contains(id));
                if let Some(observer) = observer.as_ref() {
                    observer.on_state_changed(to_ffi_state(&state));
                }
                if let Some(redraw) = redraw.as_ref() {
                    redraw.request_redraw();
                }
                if receiver.changed().await.is_err() {
                    break;
                }
            }
        });
        self.tasks
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(task);
    }
}

fn tile_kind(kind: FfiTileKind) -> TileKind {
    match kind {
        FfiTileKind::Person => TileKind::Person,
        FfiTileKind::ScreenShare => TileKind::ScreenShare,
    }
}

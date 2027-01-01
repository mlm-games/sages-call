//! Call state as the UI renders it.
//!
//! Everything here is Sages-owned on purpose: `TileId`, `TileKind`,
//! `Participant` and the snapshot types are ours, and `media.rs` is the only
//! place that converts them to and from `matrix_rtc_media`'s equivalents. That
//! containment is what lets the whole crate compile — and be tested — without
//! `matrix-rtc-livekit`, and it means a roster change upstream is a change in
//! one file instead of across the app.

use std::collections::HashMap;

use matrix_rtc_media::{Dimensions, MediaStreamKind, VideoDetail};

/// Identity of one renderable stream: the pair `(member_id, kind)`.
///
/// `member_id` is the per-join MatrixRTC membership ID, **not** a Matrix user
/// ID. One user with two devices in the call is two memberships, and one
/// membership can publish a camera and a screen share at once — so keying
/// anything by user ID alone merges or drops live streams.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TileId {
    pub member_id: String,
    pub kind: TileKind,
}

impl TileId {
    pub fn new(member_id: impl Into<String>, kind: TileKind) -> Self {
        Self {
            member_id: member_id.into(),
            kind,
        }
    }

    /// The transport stream this tile draws. A microphone is never a tile.
    pub fn video_stream(&self) -> MediaStreamKind {
        self.kind.video_stream()
    }
}

/// What a tile is: a person, or a screen they are sharing.
///
/// Deliberately not a [`MediaStreamKind`]: a person tile carries its
/// microphone state and draws the member's camera, and a microphone can never
/// be mistaken for a tile.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum TileKind {
    Person,
    ScreenShare,
}

impl TileKind {
    pub fn video_stream(self) -> MediaStreamKind {
        match self {
            Self::Person => MediaStreamKind::Camera,
            Self::ScreenShare => MediaStreamKind::ScreenShare,
        }
    }

    /// Every kind that draws video, in stable order.
    pub const ALL: [Self; 2] = [Self::Person, Self::ScreenShare];
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ConnectionState {
    #[default]
    Idle,
    /// The slot is being opened, if this client is the one starting the call.
    OpeningSlot,
    Joining,
    Connected,
    /// Transport dropped; the engine is redialling.
    Reconnecting,
    /// The call ended in a way that is not a clean local leave.
    Failed,
    Ended,
}

/// Which stage of establishing a call the engine is in. Hosts can surface this
/// while `open_call` is still awaiting the homeserver and the SFU.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum ConnectingPhase {
    #[default]
    Preparing,
    LoadingRoom,
    OpeningSlot,
    Joining,
}

/// One renderable stream of one membership, with what a tile needs to draw and
/// decorate itself.
#[derive(Clone, Debug, PartialEq)]
pub struct Tile {
    pub id: TileId,
    pub user_id: String,
    pub device_id: Option<String>,
    /// Sorts above everything else — a screen share, or a pin.
    pub hero: bool,
    /// Whether the stream this tile draws is currently published and unmuted.
    pub has_video: bool,
    pub microphone_muted: bool,
    pub speaking: bool,
    pub hand_raised_at_ms: Option<u64>,
    pub is_local: bool,
    /// Whether any transport can reach this member's media. A member
    /// publishing only unsupported transports stays in the roster (signalling
    /// is the truth) but never gets frames.
    pub reachable: bool,
}

/// One MatrixRTC membership. Separate from [`Tile`] because a membership may
/// publish no video at all — an audio-only caller still needs a person tile,
/// and a caller who stops their share is still in the call.
#[derive(Clone, Debug, PartialEq)]
pub struct Member {
    pub member_id: String,
    pub user_id: String,
    pub device_id: Option<String>,
    pub is_local: bool,
    pub reachable: bool,
    pub hand_raised_at_ms: Option<u64>,
    pub joined_at_ms: Option<u64>,
    /// Published streams and their mute flags, keyed by kind.
    pub streams: Vec<StreamState>,
}

impl Member {
    pub fn stream(&self, kind: MediaStreamKind) -> Option<&StreamState> {
        self.streams.iter().find(|s| s.kind == kind)
    }

    pub fn is_muted(&self, kind: MediaStreamKind) -> bool {
        self.stream(kind).map(|s| s.muted).unwrap_or(true)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamState {
    pub kind: MediaStreamKind,
    pub muted: bool,
}

/// Which way the local camera faces. The capture host owns the actual lens;
/// this is the switch intent the UI and the host both read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CameraFacing {
    #[default]
    Front,
    Back,
}

impl CameraFacing {
    pub fn toggled(self) -> Self {
        match self {
            Self::Front => Self::Back,
            Self::Back => Self::Front,
        }
    }
}

/// Our own publication state. Publication state, not intent: it goes false
/// however the publication ended.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LocalMediaState {
    pub microphone_enabled: bool,
    pub camera_enabled: bool,
    pub screen_share_enabled: bool,
    /// A screen-share publication is up *and unmuted*.
    pub is_screen_sharing: bool,
    pub camera_facing: CameraFacing,
}

impl LocalMediaState {
    pub fn any_enabled(&self) -> bool {
        self.microphone_enabled || self.camera_enabled || self.screen_share_enabled
    }
}

/// What the UI asked the engine for, for one tile. This is a media
/// subscription hint and nothing else: `visible: false` pauses an off-screen
/// stream server-side, and the dimensions drive simulcast layer selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RenderHint {
    pub visible: bool,
    /// **Physical** pixels, not dp. Convert through the Repose
    /// `pixels_per_point` before setting this.
    pub width_px: u32,
    pub height_px: u32,
    /// Bandwidth-saver: pause this member's video, keep their audio.
    pub low_bandwidth: bool,
}

impl RenderHint {
    pub fn visible(width_px: u32, height_px: u32) -> Self {
        Self {
            visible: true,
            width_px,
            height_px,
            low_bandwidth: false,
        }
    }

    /// Not rendered: pause the stream rather than decoding what nobody sees.
    pub const HIDDEN: Self = Self {
        visible: false,
        width_px: 0,
        height_px: 0,
        low_bandwidth: false,
    };

    /// How this hint becomes an engine constraint. An off-screen or
    /// bandwidth-saver tile asks for no detail, which is what makes the engine
    /// pick the cheapest layer it can.
    pub fn constraints(self) -> matrix_rtc_media::MediaConstraints {
        let detail =
            if self.visible && !self.low_bandwidth && self.width_px > 0 && self.height_px > 0 {
                VideoDetail::Dimensions(Dimensions {
                    width: self.width_px,
                    height: self.height_px,
                })
            } else {
                VideoDetail::Auto
            };
        matrix_rtc_media::MediaConstraints {
            enabled: true,
            visible: self.visible && !self.low_bandwidth,
            detail,
            low_bandwidth: self.low_bandwidth,
        }
    }
}

/// A snapshot the UI renders. Cheap to clone; pixels travel through
/// [`crate::frame::FrameSlot`], never through this.
#[derive(Clone, Default, PartialEq)]
pub struct CallState {
    pub connection: ConnectionState,
    /// Ranked, index 0 first. This order is the engine's, damped so tiles do
    /// not flicker: hero, then raised hand, speaking, has video, join time.
    /// **Never** re-sort it, and never put it in a `BTreeMap` keyed by member —
    /// that sorts by ID and destroys the ranking.
    pub tiles: Vec<Tile>,
    /// Every membership, in arrival order.
    pub members: Vec<Member>,
    pub local: LocalMediaState,
    /// Audio level 0.0..=1.0 per membership, from the engine's speaking
    /// events. Drives tile borders; absent when the engine reports no level.
    pub audio_levels: HashMap<String, f32>,
    pub active_speakers: Vec<String>,
    pub reactions: HashMap<String, String>,
    /// Per-member playback mute ("mute for me"), keyed by membership ID.
    /// Only non-default entries are present.
    pub playback_muted: HashMap<String, bool>,
    /// Per-member playback gain 0.0..=1.0, keyed by membership ID.
    /// Only non-default entries are present.
    pub playback_volumes: HashMap<String, f32>,
    pub diagnostics: Vec<Diagnostic>,
}

impl CallState {
    pub fn tile(&self, id: &TileId) -> Option<&Tile> {
        self.tiles.iter().find(|t| &t.id == id)
    }

    pub fn member(&self, member_id: &str) -> Option<&Member> {
        self.members.iter().find(|m| m.member_id == member_id)
    }

    /// Our own tile, beside the ranked list rather than in it.
    pub fn own_tile(&self) -> Option<&Tile> {
        self.tiles.iter().find(|t| t.is_local)
    }

    pub fn playback_muted(&self, member_id: &str) -> bool {
        self.playback_muted.get(member_id).copied().unwrap_or(false)
    }

    pub fn playback_volume(&self, member_id: &str) -> f32 {
        self.playback_volumes.get(member_id).copied().unwrap_or(1.0)
    }

    pub fn clear_problems(&mut self) {
        self.diagnostics
            .retain(|d| d.kind != DiagnosticKind::Internal);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Warning,
    Error,
    Fatal,
}

/// Why something is wrong, in terms a Sages "Call diagnostics" panel can
/// act on. These map to the ways MatrixRTC actually fails in the field, and
/// they are deliberately more specific than the engine's error strings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagnosticKind {
    /// The homeserver advertises no MatrixRTC transport (`GET /rtc/transports`
    /// empty) and no fallback URL is configured.
    TransportUnavailable,
    /// The authorisation service was unreachable or rejected the token request.
    AuthServiceUnreachable,
    /// The SFU connection failed or dropped.
    SfuUnreachable,
    /// Membership or encryption-key signalling failed.
    Signalling,
    /// Frames arrive but cannot be decrypted: a key was missing, refused or
    /// the switch never completed.
    Encryption,
    /// Joined, but no frame has arrived for a remote stream. The engine's
    /// receive stats distinguish missing RTP from frames that failed to decode.
    NoMedia,
    PermissionDenied,
    MediaDevice,
    NetworkLost,
    Internal,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Diagnostic {
    pub severity: Severity,
    pub kind: DiagnosticKind,
    pub message: String,
    /// The membership this concerns, when it concerns one.
    pub member_id: Option<String>,
}

impl Diagnostic {
    pub fn new(severity: Severity, kind: DiagnosticKind, message: impl Into<String>) -> Self {
        Self {
            severity,
            kind,
            message: message.into(),
            member_id: None,
        }
    }

    pub fn warning(kind: DiagnosticKind, message: impl Into<String>) -> Self {
        Self::new(Severity::Warning, kind, message)
    }

    pub fn error(kind: DiagnosticKind, message: impl Into<String>) -> Self {
        Self::new(Severity::Error, kind, message)
    }

    pub fn for_member(mut self, member_id: impl Into<String>) -> Self {
        self.member_id = Some(member_id.into());
        self
    }
}

/// What a host must be able to do to keep a call alive across an Android
/// process death, a desktop sleep or a Wi-Fi handover. Implemented in Kotlin or
/// Rust, never inferred from the transport.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionLifecycle {
    /// The foreground service / CallKit provider should be running.
    pub foreground_service: bool,
    /// The UI is visible, so it is worth rendering frames.
    pub app_in_foreground: bool,
    /// Screen is off or the window is occluded; the engine can pause rendering
    /// but must keep audio.
    pub screen_off: bool,
    /// The network changed identity (Wi-Fi to cellular, VPN on).
    pub network_changed: bool,
}

impl Default for SessionLifecycle {
    fn default() -> Self {
        Self {
            foreground_service: false,
            app_in_foreground: true,
            screen_off: false,
            network_changed: false,
        }
    }
}

impl SessionLifecycle {
    /// Whether video frames should be decoded at all right now.
    pub fn wants_video(&self) -> bool {
        self.app_in_foreground && !self.screen_off
    }
}

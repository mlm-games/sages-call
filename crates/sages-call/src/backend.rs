//! The one seam between the actor and a media engine.
//!
//! Two implementations exist and they are interchangeable:
//!
//! * [`crate::matrixrtc`] — the real MSC4195 LiveKit transport, behind the
//!   `matrixrtc` feature.
//! * [`crate::fake`] — colour bars and a local roster, behind the `fake`
//!   feature, so the renderer, layout, ranking and constraint paths can be built
//!   and tested with no server and no C++ toolchain.
//!
//! The trait is deliberately **not** a public SDK surface. It is internal, not
//! exported, and it exists so swapping engines is a constructor change rather
//! than a rewrite: the actor above it is the same code in both cases.
//!
//! Deliberately no `Send` bound. A backend lives inside the actor, on the
//! actor's own `LocalSet` thread, because `Call::join`'s internals are `!Send`
//! (the core's command sender is `?Send`) and it panics outside a `LocalSet`.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use matrix_rtc_media::{
    CallEvent, CallStatus, LocalTrackHandle, MediaConstraints, MediaStreamKind, Participant,
    PublishOptions, RemoteTrackHandle, TileRoster,
};
use tokio::sync::{broadcast, watch};

use crate::errors::CallError;
use crate::frame::FrameSlot;
use crate::state::{RenderHint, SessionLifecycle, TileId};

/// Which membership dialect to put on the wire.
///
/// [`StateEvents`](Self::StateEvents) — Element Call's `compatibility` mode —
/// is the default, the same default Element Call and Element X ship: matrix.org
/// and every lk-jwt-service homeserver advertise only the legacy `livekit` +
/// `livekit_service_url` transport, which the spec-current dialect cannot use.
/// Joining in that mode is what makes a Sages call work against matrix.org
/// with today's Element X.
///
/// [`Off`](Self::Off) is current MSC4143 and MSC4354 only, the one mode that
/// interoperates with a spec-current peer on a homeserver advertising
/// `m.livekit`. [`StickyEvents`](Self::StickyEvents) is kept only as a warned
/// no-op that joins in the spec-current format.
///
/// A [`StateEvents`](Self::StateEvents) call is not visible to spec-current
/// peers at all. [`StickyEvents`](Self::StickyEvents) no longer changes the
/// wire format; the real backend logs a warning and joins spec-current.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ElementCallCompat {
    Off,
    StickyEvents,
    #[default]
    StateEvents,
}

/// What a peer's device must prove before its media key is trusted.
///
/// Not a security preference so much as a deployment fact: MSC4153 says clients
/// that exclude insecure devices elsewhere SHOULD also exclude them as key
/// sources, so the engine's default discards any key from a device that is not
/// cross-signed.
///
/// The failure this creates is quiet. Membership, roster and tiles all render —
/// only the media is undecryptable, which presents as a call that connects and
/// then never makes a sound.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SenderVerification {
    /// Discard keys from devices that are not cross-signed. The right choice
    /// wherever users verify sessions.
    #[default]
    RequireCrossSigned,
    /// Accept a key from any device in the call. For deployments where
    /// cross-signing is not set up at all, or nothing decrypts.
    AllowUnverified,
}

/// How to reach a room, and whether this client is the one starting the call.
///
/// `Clone` because the actor hands it to the backend factory and to `connect`,
/// and it must not be possible for the two to disagree about whether this is a
/// start.
#[derive(Clone, Debug)]
pub struct ConnectRequest {
    pub intent: crate::actor::CallIntent,
    /// The MatrixRTC slot. `None` uses the engine default, `m.call#ROOM`.
    pub slot_id: Option<String>,
    /// Only honoured for `StartCall`: ask the homeserver to notify the room.
    pub ring: bool,
    /// An explicit SFU WebSocket URL that overrides `/rtc/transports`
    /// discovery. `None` leaves discovery to the engine; there is no
    /// `.well-known` fallback.
    pub livekit_service_url_fallback: Option<String>,
    pub element_call_compat: ElementCallCompat,
    pub sender_verification: SenderVerification,
    /// Live connection-stage updates for the connecting UI.
    pub progress: Option<tokio::sync::watch::Sender<crate::state::ConnectingPhase>>,
}

/// A joined call.
///
/// `connect`, `leave` and the two `take_*` take `&mut self`, so the actor can
/// hold one `Option<Box<dyn CallBackend>>` and so `leave` can be `&mut self`
/// too: the engine's `Call::leave` **consumes** the `Call`, and the
/// implementation absorbs that by moving it out of its own `Option`. Without it
/// the actor would need a `Mutex` around every read to satisfy the consuming
/// signature, and every roster read would become a lock. The rest take `&self`
/// because they only read, and a backend's state lives behind its own cell.
#[async_trait(?Send)]
pub trait CallBackend {
    async fn connect(&mut self, request: ConnectRequest) -> Result<(), CallError>;

    /// Leave, sending the Matrix leave event. Idempotent.
    async fn leave(&mut self) -> Result<(), CallError>;

    /// Subscribe to the unified call event stream. Hands the receiver over
    /// rather than cloning it — a `broadcast::Receiver` is not `Clone`, and a
    /// second one on the same channel would silently lose the events this one
    /// has not read yet.
    fn take_call_events(&mut self) -> Option<broadcast::Receiver<CallEvent>>;

    /// Watch the ranked tile roster, handed over for the same reason.
    fn take_tiles(&mut self) -> Option<watch::Receiver<TileRoster>>;

    /// Watch the join lifecycle. v0.5 reports end reasons and degraded media
    /// here rather than on the event stream; a backend without a lifecycle
    /// (the fake one) leaves this as `None`.
    fn take_status(&mut self) -> Option<watch::Receiver<CallStatus>> {
        None
    }

    fn participants(&self) -> Vec<Participant>;

    fn tiles(&self) -> TileRoster;

    /// A remote track, if it is subscribed. `None` for a member whose transport
    /// cannot be reached, or whose stream has not started — normal, not an error.
    fn remote_track(
        &self,
        member_id: &str,
        kind: MediaStreamKind,
    ) -> Option<Arc<dyn RemoteTrackHandle>>;

    /// Publish a local stream. The returned handle **is** the publication:
    /// dropping it does not retract, so the actor holds it and calls
    /// `unpublish` or `set_muted` explicitly.
    async fn publish(
        &self,
        options: PublishOptions,
    ) -> Result<Arc<dyn LocalTrackHandle>, CallError>;

    /// Retract a publication. Distinct from dropping the handle: a publication
    /// persists until it is explicitly retracted or the connection ends, so a
    /// screen share that is merely *muted* leaves peers rendering an empty tile.
    async fn unpublish(&self, handle: Arc<dyn LocalTrackHandle>) -> Result<(), CallError>;

    /// Mute or unmute a publication. Synchronous at the transport, so this is
    /// too: a mute must not be able to fail halfway and leave the UI showing one
    /// thing while peers see another.
    fn mute(&self, handle: &Arc<dyn LocalTrackHandle>, muted: bool) -> Result<(), CallError>;

    fn set_constraints(
        &self,
        member_id: &str,
        kind: MediaStreamKind,
        constraints: MediaConstraints,
    );

    /// Tell the engine the host's lifecycle, so it can pause detail while the
    /// app is backgrounded without the call ending.
    fn set_lifecycle(&self, lifecycle: &SessionLifecycle);

    fn is_connected(&self) -> bool;

    async fn set_hand_raised(&self, _raised: bool) -> Result<(), CallError> {
        Err(CallError::Signalling("Raised hands are unavailable".into()))
    }

    async fn send_reaction(&self, _emoji: &str, _name: &str) -> Result<(), CallError> {
        Err(CallError::Signalling("Reactions are unavailable".into()))
    }
}

/// Allocate, or fetch, the pixel slot for a tile.
pub async fn slot_for(
    slots: &Arc<tokio::sync::Mutex<HashMap<TileId, FrameSlot>>>,
    tile: &TileId,
) -> FrameSlot {
    slots
        .lock()
        .await
        .entry(tile.clone())
        .or_insert_with(FrameSlot::new)
        .clone()
}

/// Every remote stream the actor should have a pump for, keyed by
/// `(member_id, kind)`.
///
/// Derived from **members**, not from tiles, and that distinction is load-bearing.
/// A person with their camera off has a person tile that reports no video, but
/// their microphone is still live — iterating tiles would leave every audio-only
/// participant silent, which is invisible in a two-party test and constant in a
/// group call.
pub fn wanted_streams(state: &crate::state::CallState) -> Vec<(String, MediaStreamKind)> {
    let mut wanted: Vec<(String, MediaStreamKind)> = Vec::new();
    for member in state.members.iter().filter(|m| !m.is_local) {
        for stream in &member.streams {
            if is_renderable(stream.kind) {
                wanted.push((member.member_id.clone(), stream.kind));
            }
        }
    }
    wanted.sort();
    wanted.dedup();
    wanted
}

/// Whether the actor renders this stream kind at all. Screen-share audio and data
/// are deliberately excluded: nobody has a tile for them.
pub fn is_renderable(kind: MediaStreamKind) -> bool {
    matches!(
        kind,
        MediaStreamKind::Microphone | MediaStreamKind::Camera | MediaStreamKind::ScreenShare
    )
}

/// Whether a stream produces video frames.
pub fn is_video(kind: MediaStreamKind) -> bool {
    matches!(kind, MediaStreamKind::Camera | MediaStreamKind::ScreenShare)
}

/// The constraint to apply to a tile, given what the UI last reported and what
/// the host's lifecycle now allows. Backgrounding wins over the UI: an
/// on-screen hint must not keep video decoding into a window nobody can see.
pub fn constraint_for(hint: RenderHint, lifecycle: &SessionLifecycle) -> MediaConstraints {
    if lifecycle.wants_video() {
        hint.constraints()
    } else {
        RenderHint::HIDDEN.constraints()
    }
}

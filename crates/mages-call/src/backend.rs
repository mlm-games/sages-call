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
    CallEvent, LocalTrackHandle, MediaConstraints, MediaStreamKind, Participant, PublishOptions,
    RemoteTrackHandle, TileRoster,
};
use tokio::sync::{broadcast, watch};

use crate::errors::CallError;
use crate::frame::FrameSlot;
use crate::state::{RenderHint, SessionLifecycle, TileId};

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
    /// A hand-configured SFU endpoint, for a homeserver that advertises none.
    pub livekit_service_url_fallback: Option<String>,
}

/// A joined call.
///
/// Every method takes `&mut self` so the actor can hold one
/// `Option<Box<dyn CallBackend>>` and so `leave` can be `&mut self` too: the
/// engine's `Call::leave` **consumes** the `Call`, and the implementation
/// absorbs that by moving it out of its own `Option`. Without this the actor
/// would need a `Mutex` around every read to satisfy the consuming signature,
/// and every roster read would become a lock.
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
    async fn unpublish(
        &self,
        handle: Arc<dyn LocalTrackHandle>,
    ) -> Result<(), CallError>;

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
pub fn wanted_streams(
    state: &crate::state::CallState,
) -> Vec<(String, MediaStreamKind)> {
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
    matches!(
        kind,
        MediaStreamKind::Camera | MediaStreamKind::ScreenShare
    )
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
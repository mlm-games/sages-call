//! The MSC4195 LiveKit transport. The only file that knows `matrix-rust-rtc`.
//!
//! Three upstream facts shape this, and all three are load-bearing:
//!
//! * `Call::join` **must** run inside a `tokio::task::LocalSet` — it panics
//!   outside one, because the core's command sender is `?Send`. The actor thread
//!   provides it; [`Livekit::connect`] must not be called from anywhere else.
//! * `Call::leave` **consumes** the `Call`. It is moved out of the `Option` here,
//!   so the actor keeps a `&mut self` backend and this stays the only place that
//!   satisfies the consuming signature — and the only place that sends the Matrix
//!   leave event. A dropped `Call` does not.
//! * The SDK the engine was built against is a pinned git revision, not
//!   crates.io. Mages must resolve `matrix-sdk` to that same source, or
//!   `Call::join` will not accept Mages' `Room`. See the workspace manifest.

use std::cell::RefCell;
use std::sync::Arc;

use async_trait::async_trait;
use matrix_rtc_core::{EncryptionConfig, SlotEncryption};
use matrix_rtc_media::{
    CallEvent, LocalTrackHandle, MediaConstraints, MediaStreamKind, Participant, PublishOptions,
    RemoteTrackHandle, TileRoster,
};
use tokio::sync::{broadcast, watch};

use crate::actor::CallIntent;
use crate::backend::{CallBackend, ConnectRequest, ElementCallCompat, SenderVerification};
use crate::errors::CallError;
use crate::state::SessionLifecycle;

/// Capture resolution for the camera publication. `PublishOptions::camera`
/// enables simulcast, so the engine picks layers per receiver.
pub const CAMERA_WIDTH: u32 = 1280;
pub const CAMERA_HEIGHT: u32 = 720;
pub const SCREEN_WIDTH: u32 = 1920;
pub const SCREEN_HEIGHT: u32 = 1080;

/// The room a call happens in. A clone of the SDK's `Room`, which is itself a
/// handle onto the live `Client` — so holding one does not pin a session, and
/// `Call::join` sees the same client Mages is already syncing with.
///
/// The `matrix-sdk` here must be the same source `matrix-rust-rtc` pins. Two
/// copies of the crate means two unrelated `Room` types, and `Call::join` takes
/// the engine's. That is the one thing this crate cannot work around.
#[derive(Clone)]
pub struct CallTarget {
    room: matrix_sdk::Room,
}

impl CallTarget {
    pub fn new(room: matrix_sdk::Room) -> Self {
        Self { room }
    }

    pub fn room(&self) -> &matrix_sdk::Room {
        &self.room
    }
}

pub struct Livekit {
    target: Option<CallTarget>,
    /// A `RefCell`, not a `tokio::sync::Mutex`: the actor drives this from
    /// inside `Runtime::block_on`, where `blocking_lock` **panics**, and its
    /// reads are synchronous on the `CallBackend` trait so they cannot await a
    /// lock either. Safe because the backend never leaves the actor's thread.
    call: RefCell<Option<matrix_rtc_livekit::Call>>,
    events: Option<broadcast::Receiver<CallEvent>>,
    tiles: Option<watch::Receiver<TileRoster>>,
}

impl Livekit {
    pub fn new(target: CallTarget) -> Self {
        Self {
            target: Some(target),
            call: RefCell::new(None),
            events: None,
            tiles: None,
        }
    }

    /// Run `f` with the joined call, if there is one.
    ///
    /// The borrow is held for the duration of `f`: several engine read methods
    /// take `&self` on the `Call`, and the `Call` is owned by this cell
    /// precisely so `leave` can consume it. Every reader is short, non-blocking
    /// and not on a latency path, and nothing can re-enter while `f` runs — the
    /// actor awaits one backend call at a time.
    fn with_call<R>(&self, f: impl FnOnce(&matrix_rtc_livekit::Call) -> R) -> Option<R> {
        self.call.borrow().as_ref().map(f)
    }

    fn is_joined(&self) -> bool {
        self.call.borrow().is_some()
    }
}

#[async_trait(?Send)]
impl CallBackend for Livekit {
    async fn connect(&mut self, request: ConnectRequest) -> Result<(), CallError> {
        if self.is_joined() {
            return Err(CallError::AlreadyJoined);
        }
        let Some(target) = self.target.take() else {
            return Err(CallError::Internal("call target already consumed".into()));
        };
        let room = target.room;

        let mut options = matrix_rtc_livekit::CallOptions::default();
        if let Some(slot) = request.slot_id.as_deref() {
            options.slot_id = slot.to_owned();
        }
        if let Some(url) = request.livekit_service_url_fallback.as_deref() {
            options.livekit_service_url_fallback = Some(url.to_owned());
        } else if let Some(url) = well_known_livekit_url(&room).await {
            // Only when the host named none: an explicit URL is a deployment
            // decision and wins over whatever `.well-known` happens to say.
            // Without this, a homeserver whose `/rtc/transports` answers `200 {}`
            // — the default when `matrix_rtc.transports` is unset — leaves the
            // engine with nowhere to go, because it does not read `.well-known`
            // itself.
            options.livekit_service_url_fallback = Some(url);
        }
        options.element_call_compat = match request.element_call_compat {
            ElementCallCompat::Off => matrix_rtc_livekit::compat::ElementCallCompat::Off,
            ElementCallCompat::StickyEvents => {
                matrix_rtc_livekit::compat::ElementCallCompat::StickyEvents
            }
            ElementCallCompat::StateEvents => {
                matrix_rtc_livekit::compat::ElementCallCompat::StateEvents
            }
        };
        // Always set, so the policy is one value the host chose rather than
        // whatever the engine's default happens to be on this version.
        options.encryption_config = Some(EncryptionConfig {
            require_cross_signed_sender: request.sender_verification
                == SenderVerification::RequireCrossSigned,
            ..EncryptionConfig::default()
        });
        // Only a start may ring. Joining quietly is what joining someone else's
        // call means; `notify` on a join would summon the room a second time.
        options.notify = (request.intent == CallIntent::StartCall && request.ring)
            .then(matrix_rtc_core::NotifyConfig::ring);

        if request.intent == CallIntent::StartCall {
            open_slot(&room, &options).await?;
        }

        let engine = matrix_rtc_livekit::Call::join(&room, options)
            .await
            .map_err(classify)?;

        *self.call.borrow_mut() = Some(engine);
        // Subscribe before anything can await a gap. The engine's channel is
        // buffered, and the actor re-reads the roster on every event regardless,
        // so a late subscriber cannot miss a state change.
        self.events = self.with_call(|call| call.subscribe_call_events());
        self.tiles = self.with_call(|call| call.engine().subscribe_tiles());
        Ok(())
    }

    async fn leave(&mut self) -> Result<(), CallError> {
        // Move the call out so `leave` can consume it. Idempotent: a second call
        // finds `None` and succeeds without touching the network.
        let taken = self.call.borrow_mut().take();
        self.events = None;
        self.tiles = None;
        match taken {
            Some(call) => call.leave().await.map_err(classify),
            None => Ok(()),
        }
    }

    fn take_call_events(&mut self) -> Option<broadcast::Receiver<CallEvent>> {
        if self.events.is_none() {
            self.events = self.with_call(|call| call.subscribe_call_events());
        }
        self.events.take()
    }

    fn take_tiles(&mut self) -> Option<watch::Receiver<TileRoster>> {
        if self.tiles.is_none() {
            self.tiles = self.with_call(|call| call.engine().subscribe_tiles());
        }
        self.tiles.take()
    }

    fn participants(&self) -> Vec<Participant> {
        self.with_call(|call| call.participants()).unwrap_or_default()
    }

    fn tiles(&self) -> TileRoster {
        self.with_call(|call| call.engine().tiles()).unwrap_or_default()
    }

    fn remote_track(
        &self,
        member_id: &str,
        kind: MediaStreamKind,
    ) -> Option<Arc<dyn RemoteTrackHandle>> {
        self.with_call(|call| call.remote_track(member_id, kind))
            .flatten()
    }

    async fn publish(
        &self,
        options: PublishOptions,
    ) -> Result<Arc<dyn LocalTrackHandle>, CallError> {
        let joined = self.call.borrow();
        let call = joined.as_ref().ok_or(CallError::NotJoined)?;
        call.publish(options).await.map_err(classify)
    }

    async fn unpublish(
        &self,
        handle: Arc<dyn LocalTrackHandle>,
    ) -> Result<(), CallError> {
        handle
            .unpublish()
            .await
            .map_err(|e| classify_text(&e.to_string()))
    }

    fn mute(&self, handle: &Arc<dyn LocalTrackHandle>, muted: bool) -> Result<(), CallError> {
        handle
            .set_muted(muted)
            .map_err(|e| classify_text(&e.to_string()))
    }

    fn set_constraints(
        &self,
        member_id: &str,
        kind: MediaStreamKind,
        constraints: MediaConstraints,
    ) {
        self.with_call(|call| call.set_constraints(member_id, kind, constraints));
    }

    /// The engine has no lifecycle input of its own. Lifecycle reaches it as
    /// constraints, which is what the transport actually consumes.
    fn set_lifecycle(&self, _lifecycle: &SessionLifecycle) {}

    fn is_connected(&self) -> bool {
        self.is_joined()
    }
}

/// Open the slot, but only for a start.
///
/// `m.per_member` in an encrypted room, matching the upstream example: a shared
/// slot key would leak across memberships. `Unknown` counts as encrypted, because
/// opening an unencrypted slot in an encrypted room is the failure that leaks
/// media keys — that costs one retry, the other way round costs the call.
async fn open_slot(
    room: &matrix_sdk::Room,
    options: &matrix_rtc_livekit::CallOptions,
) -> Result<(), CallError> {
    // `EncryptionState` has no `PartialEq`, so match. `Unknown` counts as
    // encrypted on purpose: see above.
    let encrypted = !matches!(
        room.encryption_state(),
        matrix_sdk::EncryptionState::NotEncrypted
    );
    let encryption = encrypted.then(|| SlotEncryption {
        encryption_type: "m.per_member".to_owned(),
        extra: Default::default(),
    });
    matrix_rtc_livekit::open_slot(
        &room.client(),
        room.room_id().as_str(),
        &options.slot_id,
        &options.application,
        encryption,
    )
    .await
    .map_err(classify)
}

/// The LiveKit service URL the homeserver advertises in `.well-known`, if any.
///
/// Read only when the host configured no fallback. The engine's own discovery
/// asks `/rtc/transports` and then falls back to `livekit_service_url_fallback`,
/// and it does not read `.well-known` at all — so a deployment that publishes
/// `org.matrix.msc4143.rtc_foci` and leaves `matrix_rtc.transports` unset (which
/// Synapse answers with `200 {}`, not a 404) would otherwise be unreachable.
async fn well_known_livekit_url(room: &matrix_sdk::Room) -> Option<String> {
    let transports = room.client().well_known_rtc_transports().await.ok()?;
    transports.into_iter().find_map(|transport| match transport {
        matrix_sdk::ruma::api::client::rtc::RtcTransport::LiveKit(livekit) => {
            Some(livekit.service_url)
        }
        _ => None,
    })
}

fn classify(error: matrix_rtc_livekit::CallError) -> CallError {
    classify_text(&error.to_string())
}

/// A transport-level error, which is not a `CallError` and has no room to be.
fn classify_text(message: &str) -> CallError {
    CallError::classify_engine_error(message)
}
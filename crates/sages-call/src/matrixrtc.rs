//! The MSC4195 LiveKit transport. The only file that knows `matrix-rust-rtc`.
//!
//! v0.5 moved token acquisition into the host's `MatrixBackend`: the SDK-backed
//! backend sends the homeserver's `/rtc/livekit/get_token` request, so this
//! adapter only supplies the join options and the optional SFU URL override.
//! `LiveKitCall::join` publishes the membership, arms the delayed leave, and
//! reports lifecycle changes through `subscribe_status`, which the actor drains.
//!
//! `LiveKitCall::leave` consumes the call, so it is moved out of the `Option`
//! here and this stays the only place that sends the Matrix leave event.

use std::cell::RefCell;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use matrix_rtc_call::{CallKind, GroupNotify, RingConfig};
use matrix_rtc_core::{
    EncryptionConfig, LiveKitTransport, SlotEncryption, compat::MembershipFormat,
};
use matrix_rtc_media::{
    CallEvent, CallStatus, LocalTrackHandle, MediaConstraints, MediaStreamKind, Participant,
    PublishOptions, RemoteTrackHandle, TileRoster,
};
use tokio::sync::{broadcast, watch};

use crate::actor::CallIntent;
use crate::backend::{CallBackend, ConnectRequest, ElementCallCompat, SenderVerification};
use crate::errors::CallError;
use crate::state::{ConnectingPhase, SessionLifecycle};

/// A room whose state never seeds must not leave the connecting UI up forever.
/// `LiveKitCall::join` awaits the room feeder's `seeded()` without its own
/// deadline, so a homeserver that fails `/state` or `/members` (401, DNS,
/// offline) hangs it indefinitely. These bounds turn that hang into an error
/// the host can show and act on.
const OPEN_SLOT_TIMEOUT: Duration = Duration::from_secs(15);
const JOIN_TIMEOUT: Duration = Duration::from_secs(35);

fn timed_out(step: &str) -> CallError {
    CallError::classify_engine_error(&format!("Timed out {step}. Try the call again."))
}

/// Both `aws-lc-rs` and `ring` end up enabled in the process, so Rustls cannot
/// pick a process-level `CryptoProvider` on its own. LiveKit's signaling
/// WebSocket builds a TLS config through the default provider and panics inside
/// a Tokio worker without one, leaving the join hanging forever.
fn install_crypto_provider() {
    static INSTALLED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    INSTALLED.get_or_init(|| {
        let _ = rustls::crypto::CryptoProvider::install_default(
            rustls::crypto::aws_lc_rs::default_provider(),
        );
    });
}

/// Capture resolution for the camera publication. `PublishOptions::camera`
/// enables simulcast, so the engine picks layers per receiver.
pub const CAMERA_WIDTH: u32 = 1280;
pub const CAMERA_HEIGHT: u32 = 720;
pub const SCREEN_WIDTH: u32 = 1920;
pub const SCREEN_HEIGHT: u32 = 1080;

/// The room a call happens in. A clone of the SDK's `Room`, which is itself a
/// handle onto the live `Client` — so holding one does not pin a session, and
/// `LiveKitCall::join` sees the same client Sages is already syncing with.
///
/// The `matrix-sdk` here resolves to Sages' fork through this workspace's
/// `[patch]` tables. Two copies of the crate would mean two unrelated `Room`
/// types, and the engine's facade takes only its own.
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
    call: RefCell<Option<matrix_rtc_call_sdk::LiveKitCall>>,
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
    fn with_call<R>(&self, f: impl FnOnce(&matrix_rtc_call_sdk::LiveKitCall) -> R) -> Option<R> {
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
        install_crypto_provider();
        let Some(target) = self.target.as_ref() else {
            return Err(CallError::Internal("call target already consumed".into()));
        };
        let room = target.room.clone();

        let mut options = matrix_rtc_call_sdk::LiveKitCallOptions::default();
        if let Some(slot) = request.slot_id.as_deref() {
            options.slot_id = slot.to_owned();
        }
        // v0.5 discovers `/rtc/transports` itself and asks the **homeserver**'
        // MSC4195 `get_token` endpoint for the SFU JWT through its SDK backend.
        // An explicit URL is a deployment decision: it overrides discovery and
        // is an SFU WebSocket URL (`url`), so the same CS-API token flow applies.
        // Do not read `.well-known` here: overriding discovery with a stale
        // entry would break a deployment that `/rtc/transports` serves fine.
        if let Some(url) = request.livekit_service_url_fallback.as_deref() {
            options.livekit_transport = Some(LiveKitTransport::sfu(url));
        }
        if request.element_call_compat == ElementCallCompat::StickyEvents {
            tracing::warn!(
                "StickyEvents compatibility is no longer an outbound dialect in matrix-rust-rtc v0.5; joining in the spec-current format"
            );
        }
        options.format = match request.element_call_compat {
            ElementCallCompat::Off | ElementCallCompat::StickyEvents => MembershipFormat::Msc,
            ElementCallCompat::StateEvents => MembershipFormat::RoomState,
        };
        // Always set, so the policy is one value the host chose rather than
        // whatever the engine's default happens to be on this version.
        options.encryption_config = Some(EncryptionConfig {
            require_confirmed_sender: request.sender_verification
                == SenderVerification::RequireCrossSigned,
            ..EncryptionConfig::default()
        });
        // Only a start may ring or notify. Joining quietly is what joining
        // someone else's call means; a notification on a join would summon the
        // room a second time.
        let calling = request.intent.is_start();
        options.kind = if room.is_dm() {
            CallKind::Direct {
                ring: (calling && request.ring).then(RingConfig::default),
            }
        } else {
            CallKind::Group {
                notify: (calling && request.ring).then(GroupNotify::default),
            }
        };

        let report = |phase: ConnectingPhase| {
            if let Some(progress) = &request.progress {
                let _ = progress.send(phase);
            }
        };
        report(ConnectingPhase::LoadingRoom);

        if calling && options.format != MembershipFormat::RoomState {
            report(ConnectingPhase::OpeningSlot);
            tokio::time::timeout(OPEN_SLOT_TIMEOUT, open_slot(&room, &options))
                .await
                .map_err(|_| timed_out("opening the call slot"))??;
        }

        report(ConnectingPhase::Joining);
        let engine = tokio::time::timeout(
            JOIN_TIMEOUT,
            matrix_rtc_call_sdk::LiveKitCall::join(&room, options),
        )
        .await
        .map_err(|_| timed_out("joining the call"))?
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

    fn take_status(&mut self) -> Option<watch::Receiver<CallStatus>> {
        self.with_call(|call| call.subscribe_status())
    }

    fn participants(&self) -> Vec<Participant> {
        self.with_call(|call| call.participants())
            .unwrap_or_default()
    }

    fn tiles(&self) -> TileRoster {
        self.with_call(|call| call.engine().tiles())
            .unwrap_or_default()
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

    async fn unpublish(&self, handle: Arc<dyn LocalTrackHandle>) -> Result<(), CallError> {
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

    async fn set_hand_raised(&self, raised: bool) -> Result<(), CallError> {
        let joined = self.call.borrow();
        let call = joined.as_ref().ok_or(CallError::NotJoined)?;
        if raised {
            call.raise_hand().await
        } else {
            call.lower_hand().await
        }
        .map_err(classify)
    }

    async fn send_reaction(&self, emoji: &str, name: &str) -> Result<(), CallError> {
        let joined = self.call.borrow();
        let call = joined.as_ref().ok_or(CallError::NotJoined)?;
        call.send_reaction(emoji, name)
            .await
            .map(drop)
            .map_err(classify)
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
    options: &matrix_rtc_call_sdk::LiveKitCallOptions,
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
    matrix_rtc_call_sdk::open_slot(
        &room.client(),
        room.room_id().as_str(),
        &options.slot_id,
        &options.application,
        encryption,
    )
    .await
    .map_err(classify)
}

fn classify(error: matrix_rtc_call_sdk::LiveKitCallError) -> CallError {
    classify_text(&error.to_string())
}

/// A transport-level error, which is not a `CallError` and has no room to be.
fn classify_text(message: &str) -> CallError {
    CallError::classify_engine_error(message)
}

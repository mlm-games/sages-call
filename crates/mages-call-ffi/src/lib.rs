//! The UniFFI surface Mages' Kotlin side drives a native call through.
//!
//! This is deliberately **not** a second FFI entry point for Mages. Mages already
//! has one `mages_ffi` crate with one `Client` object and one Tokio runtime, and a
//! second runtime would give the SDK two independent timer contexts — which is
//! exactly the class of bug that shows up as a call that joins and then goes
//! silent. The shape below is therefore the shape to fold into Mages' existing
//! `native_call` module, not a crate to ship alongside it.
//!
//! What is deliberately *not* here, and why:
//!
//! * No `PlatformDelegate` abstraction. Permissions, a foreground service, audio
//!   routing, PiP and ringing are Android and desktop concerns with no portable
//!   Rust expression. Kotlin owns them; pretending otherwise moves the problem and
//!   hides it.
//! * No frame delivery across FFI. Video goes to the GPU, not through a UniFFI
//!   boundary. What crosses is state, and a `watch` channel on the Rust side.
//! * No standalone runtime. Everything uses Mages' `Handle`.

use std::pin::Pin;
use std::sync::Arc;

use mages_call::{
    CallError, CallHandle, CallState, ConnectionState, DiagnosticKind, SessionLifecycle,
};

uniffi::setup_scaffolding!();

#[derive(uniffi::Enum, Clone, Copy, PartialEq, Eq)]
pub enum FfiCallIntent {
    /// Open a slot and ring the room.
    StartCall,
    /// Join an existing call. Never opens a slot, never rings.
    JoinExisting,
}

impl FfiCallIntent {
    fn into_rust(self) -> mages_call::CallIntent {
        match self {
            Self::StartCall => mages_call::CallIntent::StartCall,
            Self::JoinExisting => mages_call::CallIntent::JoinExisting,
        }
    }
}

#[derive(uniffi::Enum, Clone, Copy, PartialEq, Eq)]
pub enum FfiConnectionState {
    Idle,
    Connecting,
    Connected,
    Reconnecting,
    Failed,
    Ended,
}

#[derive(uniffi::Enum, Clone, Copy, PartialEq, Eq)]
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

#[derive(uniffi::Record, Clone)]
pub struct FfiDiagnostic {
    pub kind: FfiDiagnosticKind,
    /// `warning`, `error` or `fatal`.
    pub severity: String,
    pub message: String,
    pub member_id: Option<String>,
}

#[derive(uniffi::Record, Clone)]
pub struct FfiTile {
    /// The MatrixRTC membership ID. **Not** a user ID: one user on two devices is
    /// two memberships, so keying a UI by user ID merges two live streams.
    pub member_id: String,
    pub user_id: String,
    /// `person` or `screen_share`.
    pub kind: String,
    pub has_video: bool,
    pub microphone_muted: bool,
    pub speaking: bool,
    pub hero: bool,
}

#[derive(uniffi::Record, Clone)]
pub struct FfiCallState {
    pub connection: FfiConnectionState,
    /// Ranked, index 0 first. Render in this order; re-sorting by speaking undoes
    /// the engine's damping.
    pub tiles: Vec<FfiTile>,
    pub microphone_enabled: bool,
    pub camera_enabled: bool,
    pub screen_share_enabled: bool,
    pub diagnostics: Vec<FfiDiagnostic>,
}

#[derive(uniffi::Error, Debug, thiserror::Error)]
pub enum FfiCallError {
    #[error("{0}")]
    Failed(String),
}

impl From<CallError> for FfiCallError {
    fn from(error: CallError) -> Self {
        Self::Failed(error.to_string())
    }
}

/// State changes, pushed rather than polled.
///
/// Kotlin implements this; there is no cross-host contract here, because there is
/// only one host.
#[uniffi::export(with_foreign)]
pub trait FfiCallObserver: Send + Sync {
    fn on_state_changed(&self, state: FfiCallState);
}

fn to_ffi(state: &CallState) -> FfiCallState {
    FfiCallState {
        connection: match state.connection {
            ConnectionState::Idle => FfiConnectionState::Idle,
            ConnectionState::OpeningSlot | ConnectionState::Joining => {
                FfiConnectionState::Connecting
            }
            ConnectionState::Connected => FfiConnectionState::Connected,
            ConnectionState::Reconnecting => FfiConnectionState::Reconnecting,
            ConnectionState::Failed => FfiConnectionState::Failed,
            ConnectionState::Ended => FfiConnectionState::Ended,
        },
        tiles: state
            .tiles
            .iter()
            .map(|tile| FfiTile {
                member_id: tile.id.member_id.clone(),
                user_id: tile.user_id.clone(),
                kind: match tile.id.kind {
                    mages_call::TileKind::Person => "person",
                    mages_call::TileKind::ScreenShare => "screen_share",
                }
                .to_owned(),
                has_video: tile.has_video,
                microphone_muted: tile.microphone_muted,
                speaking: tile.speaking,
                hero: tile.hero,
            })
            .collect(),
        microphone_enabled: state.local.microphone_enabled,
        camera_enabled: state.local.camera_enabled,
        screen_share_enabled: state.local.screen_share_enabled,
        diagnostics: state
            .diagnostics
            .iter()
            .map(|diagnostic| FfiDiagnostic {
                kind: match diagnostic.kind {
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
                },
                severity: match diagnostic.severity {
                    mages_call::state::Severity::Warning => "warning",
                    mages_call::state::Severity::Error => "error",
                    mages_call::state::Severity::Fatal => "fatal",
                }
                .to_owned(),
                message: diagnostic.message.clone(),
                member_id: diagnostic.member_id.clone(),
            })
            .collect(),
    }
}

/// How to turn a room ID into a joined call.
///
/// Implemented by Mages, not here. Mages owns the `Client`, the `SyncService` and
/// the account registry, and none of that can cross a UniFFI boundary — so Mages
/// installs a factory once at startup and this crate never learns what a
/// `matrix_sdk::Room` is.
///
/// A factory rather than a constructor argument, because a UniFFI object must be
/// constructible from Kotlin and Kotlin cannot hand Rust an SDK room.
pub trait CallFactory: Send + Sync + 'static {
    /// Open a call in `room_id`, on Mages' own runtime. The implementation
    /// already holds that runtime; nothing crosses the boundary.
    fn open(
        &self,
        room_id: String,
        intent: mages_call::CallIntent,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<CallHandle, CallError>> + Send>>;
}

static FACTORY: std::sync::OnceLock<Arc<dyn CallFactory>> = std::sync::OnceLock::new();
static RUNTIME: std::sync::OnceLock<tokio::runtime::Handle> = std::sync::OnceLock::new();

/// Install Mages' factory and runtime. Called once, from Mages' own startup,
/// before any Kotlin code touches a call.
///
/// Both are install-once. Silently replacing either would leave the first call's
/// actor talking to a runtime the second one does not know about — a call that
/// joins and then goes silent, which is close to undiagnosable from Kotlin.
///
/// Returns `false` if either was already installed.
pub fn install(factory: Arc<dyn CallFactory>, rt: tokio::runtime::Handle) -> bool {
    RUNTIME.set(rt).is_ok() && FACTORY.set(factory).is_ok()
}

/// A call, from Kotlin's point of view.
///
/// Constructed from Mages' installed factory, so the room comes from the session
/// that is already logged in and the runtime is the one already driving sync.
#[derive(uniffi::Object)]
pub struct FfiCall {
    inner: CallHandle,
}

#[uniffi::export]
impl FfiCall {
    /// Open a call in a room Mages is already in, already joined.
    ///
    /// `intent` is the constructor's argument rather than a separate method,
    /// because opening a slot and ringing a room are part of *joining* the
    /// transport — a caller that got this wrong would summon the room twice, and
    /// one that tried it later would have a call it is not in.
    ///
    /// Takes the room ID, not a `Room`: the lookup is Mages' business, and the
    /// factory installed at startup is what has one.
    #[uniffi::constructor]
    pub async fn new(room_id: String, intent: FfiCallIntent) -> Result<Arc<Self>, FfiCallError> {
        let factory = FACTORY.get().ok_or_else(|| {
            FfiCallError::Failed("the call factory has not been installed".into())
        })?;
        let handle = factory
            .clone()
            .open(room_id, intent.into_rust())
            .await
            .map_err(FfiCallError::from)?;
        Ok(Arc::new(Self { inner: handle }))
    }

    /// Leave. Sends the Matrix leave and releases every publication.
    pub async fn leave(&self) -> Result<(), FfiCallError> {
        self.inner.leave().await.map_err(FfiCallError::from)
    }

    pub async fn set_microphone_enabled(&self, enabled: bool) -> Result<(), FfiCallError> {
        self.inner.set_microphone_enabled(enabled).await.map_err(FfiCallError::from)
    }

    pub async fn set_camera_enabled(&self, enabled: bool) -> Result<(), FfiCallError> {
        self.inner.set_camera_enabled(enabled).await.map_err(FfiCallError::from)
    }

    pub async fn set_screen_share_enabled(&self, enabled: bool) -> Result<(), FfiCallError> {
        self.inner.set_screen_share_enabled(enabled).await.map_err(FfiCallError::from)
    }

    /// Report app lifecycle. Backgrounding pauses video decoding without ending
    /// the call, which is the difference between a call that survives being
    /// pocketed and one the SFU tears down.
    pub fn set_app_in_foreground(&self, foreground: bool) {
        self.inner.set_lifecycle(SessionLifecycle {
            foreground_service: true,
            app_in_foreground: foreground,
            screen_off: false,
            network_changed: false,
        });
    }

    pub fn current_state(&self) -> FfiCallState {
        to_ffi(&self.inner.state())
    }

    /// Push state changes. The observer is called on Mages' runtime, never on a
    /// UI thread, so the host must hand work to its own dispatcher rather than
    /// touching Compose state inline.
    pub fn observe(&self, observer: Arc<dyn FfiCallObserver>) {
        let Some(rt) = RUNTIME.get().cloned() else { return };
        let mut receiver = self.inner.subscribe();
        rt.spawn(async move {
            while receiver.changed().await.is_ok() {
                observer.on_state_changed(to_ffi(&receiver.borrow()));
            }
        });
    }
}

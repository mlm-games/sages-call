//! Sages' native call component: call state, media routing, and the host shims
//! that keep a MatrixRTC call alive.
//!
//! Four layers, and the boundaries are the point:
//!
//! * [`state`], [`frame`], [`capture`], [`media`] — Sages-owned types and the
//!   conversions to and from `matrix_rtc_media`. Pure Rust: no SDK, no
//!   libwebrtc, buildable for wasm, and unit-testable on its own.
//! * [`actor`] — one owned call, on its own thread, driven by a `LocalSet` over
//!   Sages' existing runtime. Everything else talks to it through channels.
//! * [`backend`] — the internal seam over a media engine. [`matrixrtc`] is the
//!   real MSC4195 transport; [`fake`] is colour bars and a local roster.
//!
//! Two upstream constraints decide the shape of [`actor`], and neither is
//! optional: `matrix_rtc_livekit::Call::join` panics outside a
//! `tokio::task::LocalSet`, and `Call::leave` consumes the `Call`.
//!
//! The engine's SDK is a pinned `matrix-rust-sdk` git revision, not crates.io.
//! A consuming workspace must resolve `matrix-sdk` to that same source — see the
//! workspace `Cargo.toml` — or `Call::join` will not accept Sages' `Room`.

pub mod actor;
pub mod backend;
pub mod capture;
pub mod errors;
pub mod frame;
pub mod media;
pub mod state;

pub use state::ConnectingPhase;

#[cfg(feature = "fake")]
pub mod fake;

#[cfg(feature = "ffi")]
pub mod ffi;

#[cfg(all(feature = "matrixrtc", target_family = "wasm"))]
compile_error!(
    "the matrixrtc transport needs libwebrtc and tokio networking, neither of which builds for wasm32-unknown-unknown; use a native target or the fake backend there"
);

#[cfg(feature = "matrixrtc")]
pub mod matrixrtc;

// Defines `crate::UniFfiTag`, which every `#[derive(uniffi::…)]` in this crate
// expands to. It has to be *this* crate's: the derive hardcodes
// `crate::UniFfiTag`, so a type here cannot be lifted and lowered against a tag
// declared in the cdylib that links us.
//
// The `#[no_mangle]` scaffolding this emits is per-namespace and is retained by
// `uniffi_reexport_scaffolding!()` in the cdylib — the documented way to carry
// UniFFI components through a library dependency.
#[cfg(feature = "ffi")]
uniffi::setup_scaffolding!();

pub use actor::{CallHandle, CallIntent, StartRequest};
pub use backend::{CallBackend, ConnectRequest, ElementCallCompat, SenderVerification};
pub use capture::{
    AudioMixer, AudioSink, CaptureError, CaptureSource, LocalCaptureIngress, NullAudioSink,
    PcmFrame, SinkFormat,
};
pub use errors::CallError;
pub use frame::{FrameSlot, PixelFormat, Plane, Rotation, TileVideo, VideoFrame};
pub use state::{
    CallState, CameraFacing, ConnectionState, Diagnostic, DiagnosticKind, LocalMediaState, Member,
    RenderHint, SessionLifecycle, Tile, TileId, TileKind,
};

#[cfg(feature = "fake")]
pub use fake::{FakeBackend, FakeConfig};

// Deliberately not re-exported at the root: `ffi::open_call` shares a name with
// the [`open_call`] below, and only one of them may be named `open_call`. The
// FFI one is reached as `ffi::open_call` (or through a cdylib's re-export) and
// the embedding one as `open_call`.
#[cfg(feature = "ffi")]
pub use ffi::{
    CallFactory, FfiAudioSink, FfiCall, FfiCallConfig, FfiCallError, FfiCallIntent,
    FfiCallObserver, FfiElementCallCompat, FfiRedraw, ForeignAudioSink, install, is_installed,
};

/// Open a real MatrixRTC call in a Sages room, and start it.
///
/// `rt` must be the runtime Sages already runs its sync on — see the note on
/// [`actor::spawn`]. `intent` decides whether a slot is opened and whether the
/// room is rung; a join must do neither.
#[cfg(feature = "matrixrtc")]
pub async fn open_call(
    rt: tokio::runtime::Handle,
    target: matrixrtc::CallTarget,
    intent: CallIntent,
    request: StartRequest,
    sink: std::sync::Arc<dyn AudioSink>,
) -> Result<CallHandle, CallError> {
    let handle = actor::spawn(rt, sink);
    let started = handle
        .start(
            move |_request| Box::new(matrixrtc::Livekit::new(target)),
            intent,
            request,
        )
        .await;
    // `spawn` already put the actor on its thread; a failed join leaves that
    // thread idle, so shut it down rather than leaking it.
    match started {
        Ok(()) => Ok(handle),
        Err(error) => {
            // The actor is already running; stop it rather than leaking a thread
            // for a call that never joined.
            handle.shutdown().await;
            Err(error)
        }
    }
}

/// Open a fake call for `call-lab` and tests: no server, no SFU, no C++ toolchain,
/// and the same actor code, so a UI bug found here is a real one.
#[cfg(feature = "fake")]
pub async fn open_fake_call(
    rt: tokio::runtime::Handle,
    config: FakeConfig,
    sink: std::sync::Arc<dyn AudioSink>,
) -> Result<CallHandle, CallError> {
    let config = std::sync::Arc::new(config);
    let handle = actor::spawn(rt, sink);
    let started = handle
        .start(
            move |_request| Box::new(FakeBackend::new(config.as_ref().clone())),
            CallIntent::JoinExisting,
            StartRequest::default(),
        )
        .await;
    match started {
        Ok(()) => Ok(handle),
        Err(error) => {
            handle.shutdown().await;
            Err(error)
        }
    }
}

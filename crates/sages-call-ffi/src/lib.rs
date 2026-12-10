//! A standalone cdylib over the call, for exercising the shape without Sages.
//!
//! Everything of substance — the records, the object, the traits, the factory
//! seam — lives in [`sages_call::ffi`], because `#[derive(uniffi::…)]` expands to
//! `crate::UniFfiTag` and a tag can only be declared in one crate. This crate
//! exists so `cargo build -p sages-call-ffi` can produce a library on its own and
//! a consumer can see which names cross the boundary.
//!
//! It is **not** a second entry point for Sages. Sages already has one
//! `mages_ffi` crate with one `Client` object and one Tokio runtime, and a second
//! runtime would give the SDK two independent timer contexts — exactly the class
//! of bug that shows up as a call that joins and then goes silent. Sages' Kotlin
//! side consumes `sages_call::ffi` through its own `mages_ffi` cdylib, which is
//! why the scaffolding is re-exported below rather than set up twice.

// Force this cdylib to keep `sages-call`'s scaffolding symbols. Without it a
// linker that garbage-collects unreferenced sections drops the namespace, and
// the bindings load a library with no `UNIFFI_META_NAMESPACE_SAGES_CALL`.
sages_call::uniffi_reexport_scaffolding!();

pub use sages_call::ffi::{
    CallFactory, FfiAudioLevel, FfiAudioSink, FfiCall, FfiCallConfig, FfiCallError, FfiCallIntent,
    FfiCallObserver, FfiCallState, FfiConnectionState, FfiDiagnostic, FfiDiagnosticKind,
    FfiElementCallCompat, FfiFrameSnapshot, FfiLocalMediaState, FfiMembership, FfiPcmFrame,
    FfiPixelFormat, FfiPlane, FfiRedraw, FfiRotation, FfiStreamKind, FfiStreamState, FfiTile,
    FfiTileKind, FfiVideoFrame, ForeignAudioSink, frame_to_rgba, install, is_installed, open_call,
    to_ffi_members, to_ffi_state,
};

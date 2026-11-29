//! Names the media types under their pre-v0.5 paths.
//!
//! matrix-rust-rtc v0.5 split `matrix-rtc-media` into `matrix-rtc-transport`
//! (frames, tracks, constraints) and `matrix-rtc-call-sdk` (participants, events,
//! tiles). Mages' actor, fake backend and UI conversions are written against
//! the old single crate, so this shim keeps those call sites readable while the
//! engine underneath uses the v0.5 host backend and the SDK's direct LiveKit
//! token endpoint.

pub use matrix_rtc_call::{CallEnd, CallStatus};
pub use matrix_rtc_call_sdk::{
    CallEvent, FrameEncryptionDiagnostic, LocalState, Participant, StreamState, TileId, TileKind,
    TileRef, TileRoster, Tiles, derive_tiles,
};
pub use matrix_rtc_call_sdk::{CallTile, event, tile};
pub use matrix_rtc_core::KeyRejection;
pub use matrix_rtc_transport::{
    AudioFrame, ConnectionState, Dimensions, FrameEncryptionState, I420Buffer, LocalTrackHandle, MediaConstraints,
    MediaStreamKind, PublishOptions, RemoteTrackHandle, TransportError, VideoDetail, VideoFrame,
    VideoRotation, VideoSourceConfig,
};
pub use matrix_rtc_transport as transport;

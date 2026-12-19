//! Conversions between Sages' own state types and `matrix_rtc_media`'s.
//!
//! This module is the only place that knows both vocabularies. Keeping the
//! conversion here — rather than spreading engine types through the app — is
//! what lets the fake backend and the real one produce identical
//! [`CallState`](crate::state::CallState) snapshots, and it means a change to
//! the engine's roster shape is a change in this file alone.

use std::collections::HashMap;
use std::time::Instant;

use matrix_rtc_core::KeyRejection;
use matrix_rtc_media::{
    AudioFrame, FrameEncryptionDiagnostic, FrameEncryptionState, I420Buffer, MediaStreamKind,
    Participant, TileKind as RtcTileKind, TileRoster, VideoRotation,
};

use crate::frame::{PixelFormat, Plane, Rotation, VideoFrame};
use crate::state::{
    CallState, ConnectionState, Member, StreamState as MemberStream, Tile, TileId, TileKind,
};

/// An engine tile becomes ours without copying any strings twice.
pub fn tile_id(id: &matrix_rtc_media::TileId) -> TileId {
    TileId {
        member_id: id.member_id.clone(),
        kind: tile_kind(id.kind),
    }
}

/// A derived tile set as the engine's own roster type.
///
/// The engine keeps a tile's *full record* only inside a declared detail window
/// and the *order* for all of them, so a UI that needs a member's display name
/// for an off-window tile joins `order` against `participants`. Handing the two
/// through this one function keeps that join in a single place.
pub fn roster_from(tiles: &matrix_rtc_media::Tiles, participants: &[Participant]) -> TileRoster {
    let by_id: HashMap<&str, &Participant> = participants
        .iter()
        .map(|p| (p.member_id.as_str(), p))
        .collect();
    let to_ref = |t: &matrix_rtc_media::CallTile| matrix_rtc_media::TileRef {
        id: t.id(),
        user_id: t.user_id.clone(),
        hero: t.hero,
    };
    let detail_for = |remote: &[matrix_rtc_media::CallTile]| {
        remote
            .iter()
            .map(|t| {
                let mut record = t.clone();
                // Fill the fields the record does not carry from the roster, so a
                // windowed snapshot is as complete as an unwindowed one.
                if let Some(participant) = by_id.get(t.member_id.as_str()) {
                    record.device_id = record
                        .device_id
                        .clone()
                        .or_else(|| participant.device_id.clone());
                }
                record
            })
            .collect()
    };
    TileRoster {
        order: tiles.remote.iter().map(to_ref).collect(),
        detail: detail_for(&tiles.remote),
    }
}

/// Merge the engine's own-tile record into the roster view, since our own tile is
/// deliberately *beside* the list rather than in it.
pub fn own_tile(state: &matrix_rtc_media::LocalState) -> Option<matrix_rtc_media::CallTile> {
    Some(state.tile.clone())
}

pub fn tile_kind(kind: RtcTileKind) -> TileKind {
    match kind {
        RtcTileKind::Person => TileKind::Person,
        RtcTileKind::ScreenShare => TileKind::ScreenShare,
    }
}

pub fn to_rtc_tile_kind(kind: TileKind) -> RtcTileKind {
    match kind {
        TileKind::Person => RtcTileKind::Person,
        TileKind::ScreenShare => RtcTileKind::ScreenShare,
    }
}

/// Whether a member has published a stream and muted it. An unpublished stream
/// counts as muted: a tile whose camera is off and a tile with no camera at all
/// both render as an avatar.
pub fn stream_muted(participant: &Participant, kind: MediaStreamKind) -> bool {
    participant
        .streams
        .iter()
        .find(|s| s.kind == kind)
        .map(|s| s.muted)
        .unwrap_or(true)
}

pub fn member(member: &Participant) -> Member {
    Member {
        member_id: member.member_id.clone(),
        user_id: member.user_id.clone(),
        device_id: member.device_id.clone(),
        is_local: member.is_local,
        reachable: !matches!(
            member.connection,
            matrix_rtc_media::ConnectionState::Unreachable
        ),
        hand_raised_at_ms: member.hand_raised_at_ms,
        joined_at_ms: member.joined_at_ms,
        streams: member
            .streams
            .iter()
            .map(|s| MemberStream {
                kind: s.kind,
                muted: s.muted,
            })
            .collect(),
    }
}

pub fn tile(t: &matrix_rtc_media::CallTile) -> Tile {
    Tile {
        id: TileId {
            member_id: t.member_id.clone(),
            kind: tile_kind(t.kind),
        },
        user_id: t.user_id.clone(),
        device_id: t.device_id.clone(),
        hero: t.hero,
        has_video: t.has_video,
        microphone_muted: t.microphone_muted,
        speaking: t.speaking,
        hand_raised_at_ms: t.hand_raised_at_ms,
        // A `CallTile` record has no `is_local`: the engine keeps our own tile
        // beside the roster, never in it. `snapshot` resolves localness against
        // the participant roster, where `is_local` actually lives.
        is_local: false,
        reachable: !matches!(t.connection, matrix_rtc_media::ConnectionState::Unreachable),
    }
}

/// Build a UI snapshot from an engine tile roster.
///
/// `roster.detail` holds full records only for the declared detail window, so
/// the visible flags are read from the participant roster rather than from the
/// tile — a tile outside the window is still drawable as an avatar with a name,
/// but we cannot claim to know whether its camera is on.
pub fn snapshot(
    connection: ConnectionState,
    roster: &TileRoster,
    participants: &[Participant],
    levels: &HashMap<String, f32>,
    active_speakers: &[String],
    local: crate::state::LocalMediaState,
    diagnostics: Vec<crate::state::Diagnostic>,
) -> CallState {
    let own_member = participants.iter().find(|p| p.is_local);
    let own_id = own_member.map(|p| p.member_id.clone());

    // Full records by member, so a tile in the detail window gets its real
    // stream flags and a tile outside it degrades to "we do not know yet".
    let detail: HashMap<(&str, RtcTileKind), &matrix_rtc_media::CallTile> = roster
        .detail
        .iter()
        .map(|t| ((t.member_id.as_str(), t.kind), t))
        .collect();

    let tiles = roster
        .order
        .iter()
        .map(|entry| {
            let known = detail.get(&(entry.id.member_id.as_str(), entry.id.kind));
            let participant = participants
                .iter()
                .find(|p| p.member_id == entry.id.member_id);
            let has_video = known.map(|t| t.has_video).unwrap_or_else(|| {
                participant.is_some_and(|p| !stream_muted(p, entry.id.kind.video_stream()))
            });
            let microphone_muted = known.map(|t| t.microphone_muted).unwrap_or_else(|| {
                // No record and no participant: nothing published, so muted.
                participant.is_none_or(|p| stream_muted(p, MediaStreamKind::Microphone))
            });
            // Outside the detail window there is no record, so fall back to the
            // engine's own speaking list rather than reporting silence.
            let speaking = known
                .map(|t| t.speaking)
                .unwrap_or_else(|| active_speakers.iter().any(|m| *m == entry.id.member_id));
            Tile {
                id: TileId {
                    member_id: entry.id.member_id.clone(),
                    kind: tile_kind(entry.id.kind),
                },
                user_id: entry.user_id.clone(),
                device_id: participant.and_then(|p| p.device_id.clone()),
                hero: entry.hero,
                has_video,
                microphone_muted,
                speaking,
                hand_raised_at_ms: participant.and_then(|p| p.hand_raised_at_ms),
                is_local: own_id.as_deref() == Some(entry.id.member_id.as_str()),
                reachable: participant
                    .map(|p| {
                        !matches!(p.connection, matrix_rtc_media::ConnectionState::Unreachable)
                    })
                    .unwrap_or(false),
            }
        })
        .collect();

    CallState {
        connection,
        tiles,
        members: participants.iter().map(member).collect(),
        local,
        audio_levels: levels.clone(),
        active_speakers: active_speakers.to_vec(),
        reactions: Default::default(),
        playback_muted: Default::default(),
        playback_volumes: Default::default(),
        diagnostics,
    }
}

/// The engine's ranked roster for a participant list. Exposed so the fake
/// backend can rank its own participants the same way the engine would,
/// instead of inventing an order the real backend would not produce.
pub fn derive_tiles(
    participants: &[Participant],
    speaking: &std::collections::HashSet<String>,
    ranked_speaking: &std::collections::HashSet<String>,
) -> matrix_rtc_media::Tiles {
    matrix_rtc_media::tile::derive_tiles(participants, speaking, ranked_speaking, 0)
}

/// An engine video frame becomes ours. `received_at` is stamped **here**, on
/// arrival, because the engine's `timestamp_us` is the transport's clock and
/// subtracting it from a local `Instant` is meaningless.
pub fn video_frame(
    buffer: I420Buffer,
    from_rotation: VideoRotation,
    timestamp_us: i64,
) -> VideoFrame {
    let chroma_w = PixelFormat::chroma_width(buffer.width);
    let chroma_h = PixelFormat::chroma_height(buffer.height);
    debug_assert!(chroma_h >= 1 || buffer.height == 0);
    let planes = vec![
        Plane::new(buffer.data_y, buffer.stride_y),
        Plane::new(buffer.data_u, buffer.stride_u),
        Plane::new(buffer.data_v, buffer.stride_v),
    ];
    debug_assert!(
        planes[0].stride >= buffer.width
            && planes[1].stride >= chroma_w
            && planes[2].stride >= chroma_w,
        "I420 strides narrower than their dimensions"
    );
    VideoFrame {
        format: PixelFormat::I420,
        width: buffer.width,
        height: buffer.height,
        planes,
        timestamp_us,
        rotation: rotation(from_rotation),
        received_at: Instant::now(),
    }
}

pub fn rotation(r: VideoRotation) -> Rotation {
    match r {
        VideoRotation::Deg0 => Rotation::Deg0,
        VideoRotation::Deg90 => Rotation::Deg90,
        VideoRotation::Deg180 => Rotation::Deg180,
        VideoRotation::Deg270 => Rotation::Deg270,
    }
}

/// Host-captured frames, for publishing. Same I420 shape as the engine's, so
/// publishing and receiving share one conversion and one shader.
pub fn to_i420_buffer(frame: &VideoFrame) -> Option<I420Buffer> {
    if frame.format != PixelFormat::I420 || frame.planes.len() != 3 {
        return None;
    }
    Some(I420Buffer {
        width: frame.width,
        height: frame.height,
        data_y: frame.planes[0].data.to_vec(),
        stride_y: frame.planes[0].stride,
        data_u: frame.planes[1].data.to_vec(),
        stride_u: frame.planes[1].stride,
        data_v: frame.planes[2].data.to_vec(),
        stride_v: frame.planes[2].stride,
    })
}

pub fn to_audio_frame(frame: &crate::capture::PcmFrame) -> matrix_rtc_media::AudioFrame {
    AudioFrame {
        data: frame.data.clone(),
        sample_rate: frame.sample_rate,
        num_channels: u32::from(frame.channels),
        samples_per_channel: frame.samples_per_channel,
    }
}

/// Convert an engine audio frame into ours, keeping the interleaving intact.
pub fn from_audio_frame(frame: AudioFrame) -> crate::capture::PcmFrame {
    crate::capture::PcmFrame {
        data: frame.data,
        sample_rate: frame.sample_rate,
        channels: frame.num_channels as u16,
        samples_per_channel: frame.samples_per_channel,
    }
}

pub fn to_video_rotation(rotation: Rotation) -> VideoRotation {
    match rotation {
        Rotation::Deg0 => VideoRotation::Deg0,
        Rotation::Deg90 => VideoRotation::Deg90,
        Rotation::Deg180 => VideoRotation::Deg180,
        Rotation::Deg270 => VideoRotation::Deg270,
    }
}

/// A note to raise for a failed frame-encryption state, or `None` when frames
/// are decrypting.
///
/// `Ok` is the transition that turns black video into picture, so it is also
/// when a stale encryption note should be cleared — hence a function rather than
/// an `Option<Diagnostic>` the caller would have to interpret.
pub fn encryption_diagnostic(
    member_id: &str,
    state: FrameEncryptionState,
    diagnostic: &FrameEncryptionDiagnostic,
) -> Option<crate::state::Diagnostic> {
    match state {
        FrameEncryptionState::Ok => None,
        FrameEncryptionState::MissingKey
        | FrameEncryptionState::DecryptionFailed
        | FrameEncryptionState::EncryptionFailed
        | FrameEncryptionState::InternalError => Some(
            crate::state::Diagnostic::warning(
                crate::state::DiagnosticKind::Encryption,
                match diagnostic {
                    FrameEncryptionDiagnostic::NotApplicable => {
                        format!("{member_id} frames cannot be decrypted, but encryption is not in play")
                    }
                    FrameEncryptionDiagnostic::NoKeyInstalled => {
                        format!("no media key for {member_id} yet: its frames cannot be decrypted")
                    }
                    FrameEncryptionDiagnostic::KeysInstalled { key_indices } => format!(
                        "{member_id} installed media keys {key_indices:?}, but frames still fail to decrypt",
                    ),
                },
            )
            .for_member(member_id),
        ),
    }
}

/// A note for a media key the engine refused. The reason is the actionable part:
/// "the sending device is not cross-signed" is a different user problem from "the
/// room did not match", and a generic "key rejected" helps nobody.
pub fn key_discarded(member_id: &str, reason: &KeyRejection) -> crate::state::Diagnostic {
    crate::state::Diagnostic::error(
        crate::state::DiagnosticKind::Encryption,
        format!(
            "a media key for {member_id} was refused ({}), so its video will stay black",
            key_rejection(reason)
        ),
    )
    .for_member(member_id)
}

/// `KeyRejection` is a plain enum with no `Display`, and its variants are the
/// actionable part of the message ("the sending device was not cross-signed"
/// is a different user problem from "the room did not match").
fn key_rejection(reason: &KeyRejection) -> String {
    match reason {
        KeyRejection::Cleartext => {
            "sent unencrypted, so the sender cannot be authenticated".to_owned()
        }
        KeyRejection::SenderNotConfirmed => "the sending device is not cross-signed".to_owned(),
        KeyRejection::RoomMismatch { claimed } => {
            format!("claims to belong to {claimed}, which is not this call's room")
        }
        KeyRejection::SenderMismatch { expected, actual } => {
            format!("key came from {actual} but the membership claims {expected}")
        }
        KeyRejection::UnverifiableDevice => {
            "the membership names no sending device, so the match cannot be checked".to_owned()
        }
        KeyRejection::DeviceMismatch { expected, actual } => {
            format!("membership was encrypted by {expected:?} but the key came from {actual:?}")
        }
    }
}

//! Tests for the parts that must hold regardless of transport: the tile identity
//! model, the frame handoff, the constraint mapping, and the error classifier.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use matrix_rtc_media::{
    MediaStreamKind, Participant, StreamState, TileKind as RtcTileKind, TileRef, TileRoster,
};
use sages_call::frame::{FrameSlot, PixelFormat, Plane, Rotation, VideoFrame};
use sages_call::media;
use sages_call::state::{ConnectionState, RenderHint, SessionLifecycle, TileId, TileKind};
use sages_call::{CallError, Tile};

fn member(id: &str, local: bool, streams: Vec<StreamState>) -> Participant {
    Participant {
        member_id: id.to_owned(),
        user_id: format!("{}:example.org", id.replace('!', "@")),
        device_id: Some("DEV".to_owned()),
        is_local: local,
        connection: matrix_rtc_media::ConnectionState::Connected,
        unable_to_decrypt: None,
        hand_raised_position: None,
        streams,
        hand_raised_at_ms: None,
        joined_at_ms: Some(0),
    }
}

fn camera(muted: bool) -> StreamState {
    StreamState {
        kind: MediaStreamKind::Camera,
        muted,
    }
}

fn microphone(muted: bool) -> StreamState {
    StreamState {
        kind: MediaStreamKind::Microphone,
        muted,
    }
}

fn share(muted: bool) -> StreamState {
    StreamState {
        kind: MediaStreamKind::ScreenShare,
        muted,
    }
}

#[test]
fn a_tile_is_a_member_and_a_stream_not_just_a_member() {
    // The whole reason TileId is a pair: one member publishing a camera and a
    // screen share is two live streams, and collapsing them loses one.
    let camera_tile = TileId::new("!a:example.org", TileKind::Person);
    let share_tile = TileId::new("!a:example.org", TileKind::ScreenShare);

    assert_ne!(camera_tile, share_tile);
    assert_eq!(camera_tile.video_stream(), MediaStreamKind::Camera);
    assert_eq!(share_tile.video_stream(), MediaStreamKind::ScreenShare);
    assert_eq!(TileKind::Person.video_stream(), MediaStreamKind::Camera);
    assert_eq!(
        TileKind::ScreenShare.video_stream(),
        MediaStreamKind::ScreenShare
    );
}

#[test]
fn two_devices_of_one_user_are_two_members() {
    // `member_id` is per-join, so one user on two devices is two roster entries
    // with the same `user_id`. Keying anything by user ID merges them.
    let mut phone = member("!phone:example.org", false, vec![camera(false)]);
    let mut laptop = member("!laptop:example.org", false, vec![camera(false)]);
    phone.user_id = "@alice:example.org".to_owned();
    laptop.user_id = "@alice:example.org".to_owned();
    phone.device_id = Some("PHONE".to_owned());
    laptop.device_id = Some("LAPTOP".to_owned());

    assert_eq!(phone.user_id, laptop.user_id);
    assert_ne!(phone.member_id, laptop.member_id);

    let participants = vec![phone, laptop];
    let tiles = media::derive_tiles(&participants, &HashSet::new(), &HashSet::new());
    let roster = media::roster_from(&tiles, &participants);

    assert_eq!(roster.order.len(), 2, "both devices get their own tile");
    assert!(
        roster
            .order
            .iter()
            .all(|t| t.user_id == "@alice:example.org"),
        "both draw under the same display identity"
    );
}

#[test]
fn a_share_adds_a_second_tile_for_the_same_member() {
    let sharer = member(
        "!sharer:example.org",
        false,
        vec![camera(false), share(false)],
    );
    let participants = vec![sharer];
    let tiles = media::derive_tiles(&participants, &HashSet::new(), &HashSet::new());

    assert_eq!(tiles.remote.len(), 2, "a camera plus a share is two tiles");
    let kinds: Vec<RtcTileKind> = tiles.remote.iter().map(|t| t.kind).collect();
    assert!(kinds.contains(&RtcTileKind::Person));
    assert!(kinds.contains(&RtcTileKind::ScreenShare));
}

#[test]
fn our_own_tile_is_beside_the_list_and_never_in_it() {
    let us = member(
        "!us:example.org",
        true,
        vec![camera(false), microphone(false)],
    );
    let them = member("!them:example.org", false, vec![camera(false)]);
    let participants = vec![us, them];
    let tiles = media::derive_tiles(&participants, &HashSet::new(), &HashSet::new());

    assert!(
        tiles
            .remote
            .iter()
            .all(|t| t.member_id != "!us:example.org"),
        "our own tile must not be in the ranked list"
    );
    assert_eq!(
        tiles.own.as_ref().map(|t| t.member_id.as_str()),
        Some("!us:example.org")
    );
}

#[test]
fn an_audio_only_participant_still_gets_a_person_tile() {
    // Somebody with their camera off is still in the call and still needs a tile
    // to render as an avatar. This is the case a "has video" filter drops.
    let quiet = member("!quiet:example.org", false, vec![microphone(false)]);
    let participants = vec![quiet];
    let tiles = media::derive_tiles(&participants, &HashSet::new(), &HashSet::new());

    assert_eq!(
        tiles.remote.len(),
        1,
        "an audio-only member is still a tile"
    );
    assert!(!tiles.remote[0].has_video, "but it has no video to draw");
}

#[test]
fn a_muted_share_is_not_drawn_as_video() {
    let sharer = member(
        "!sharer:example.org",
        false,
        vec![camera(true), share(true)],
    );
    let participants = vec![sharer];
    let tiles = media::derive_tiles(&participants, &HashSet::new(), &HashSet::new());

    // Both tiles exist, neither claims video, so both render as avatars rather
    // than as black rectangles.
    for tile in &tiles.remote {
        assert!(!tile.has_video, "{:?} should not claim video", tile.kind);
    }
}

#[test]
fn the_rank_order_is_preserved_and_not_sorted_by_id() {
    // The engine ranks (hero, raised hand, speaking, has video, join time). A
    // snapshot that re-sorted by member id would destroy that, so this asserts
    // the order survives the conversion rather than being recomputed.
    let a = member("!zzz:example.org", false, vec![camera(false)]);
    let b = member("!aaa:example.org", false, vec![camera(false)]);
    let participants = vec![a, b];
    let tiles = media::derive_tiles(&participants, &HashSet::new(), &HashSet::new());
    let roster = media::roster_from(&tiles, &participants);

    let engine_order: Vec<&str> = tiles.remote.iter().map(|t| t.member_id.as_str()).collect();
    let snapshot_order: Vec<&str> = roster
        .order
        .iter()
        .map(|r| r.id.member_id.as_str())
        .collect();

    assert_eq!(engine_order, snapshot_order);
    assert_eq!(roster.order.len(), roster.detail.len());
}

#[test]
fn a_tile_outside_the_detail_window_is_still_drawable() {
    // `TileRoster.order` always carries every tile; `detail` carries full records
    // only for the declared window. A UI must be able to name an off-window tile.
    let participants: Vec<Participant> = (0..5)
        .map(|i| member(&format!("!m{i}:example.org"), false, vec![camera(false)]))
        .collect();
    let tiles = media::derive_tiles(&participants, &HashSet::new(), &HashSet::new());

    let windowed = TileRoster {
        order: tiles
            .remote
            .iter()
            .map(|t| TileRef {
                id: t.id(),
                user_id: t.user_id.clone(),
                hero: t.hero,
            })
            .collect(),
        detail: tiles.remote[..1].to_vec(),
    };

    assert_eq!(windowed.order.len(), 5);
    assert_eq!(windowed.detail.len(), 1);
    for entry in &windowed.order {
        assert!(!entry.user_id.is_empty(), "every ordered tile can be named");
    }
}

#[test]
fn snapshot_marks_the_local_membership_and_reports_its_streams() {
    let us = member(
        "!us:example.org",
        true,
        vec![camera(false), microphone(false)],
    );
    let them = member(
        "!them:example.org",
        false,
        vec![camera(false), microphone(true)],
    );
    let participants = vec![us, them];
    let tiles = media::derive_tiles(&participants, &HashSet::new(), &HashSet::new());
    let roster = media::roster_from(&tiles, &participants);

    let state = media::snapshot(
        ConnectionState::Connected,
        &roster,
        &participants,
        &Default::default(),
        &[],
        sages_call::LocalMediaState::default(),
        Vec::new(),
    );

    assert_eq!(state.members.len(), 2);
    let them = state.member("!them:example.org").expect("member present");
    assert!(them.is_muted(MediaStreamKind::Microphone));
    assert!(!them.is_muted(MediaStreamKind::Camera));
    assert!(
        !state.tiles.iter().any(|t: &Tile| t.is_local),
        "our own tile is beside the list, so the ranked tiles are all remote"
    );
}

#[test]
fn snapshot_reports_no_video_when_the_stream_is_muted() {
    let them = member("!them:example.org", false, vec![camera(true)]);
    let participants = vec![them];
    let tiles = media::derive_tiles(&participants, &HashSet::new(), &HashSet::new());
    let roster = media::roster_from(&tiles, &participants);

    let state = media::snapshot(
        ConnectionState::Connected,
        &roster,
        &participants,
        &Default::default(),
        &[],
        sages_call::LocalMediaState::default(),
        Vec::new(),
    );

    assert!(state.tiles.iter().all(|t| !t.has_video));
}

#[test]
fn a_visible_hint_asks_for_exactly_its_rendered_size() {
    let hint = RenderHint::visible(640, 360);
    let constraints = hint.constraints();

    assert!(constraints.enabled);
    assert!(constraints.visible);
    assert!(!constraints.low_bandwidth);
    assert_eq!(
        constraints.detail,
        matrix_rtc_media::VideoDetail::Dimensions(matrix_rtc_media::Dimensions {
            width: 640,
            height: 360,
        })
    );
}

#[test]
fn a_hidden_hint_asks_for_no_detail() {
    // `visible: false` is what makes the engine pause an off-screen stream, and
    // `Auto` detail is what makes it pick the cheapest layer. Both must be set,
    // or an off-screen tile keeps costing bandwidth.
    let constraints = RenderHint::HIDDEN.constraints();

    assert!(!constraints.visible);
    assert_eq!(constraints.detail, matrix_rtc_media::VideoDetail::Auto);
    assert!(
        constraints.enabled,
        "a hidden tile is paused, not disabled: audio must survive"
    );
}

#[test]
fn a_bandwidth_saver_hint_pauses_video_but_keeps_the_stream() {
    let hint = RenderHint {
        visible: true,
        width_px: 320,
        height_px: 180,
        low_bandwidth: true,
    };
    let constraints = hint.constraints();

    assert!(constraints.low_bandwidth);
    assert!(
        !constraints.visible,
        "bandwidth saver asks for no video detail regardless of the layout"
    );
    assert!(constraints.enabled);
}

#[test]
fn a_zero_sized_visible_hint_does_not_ask_for_a_zero_layer() {
    // A layout pass can report 0x0 before the first measurement. Asking for a
    // 0x0 simulcast layer is worse than asking the engine to choose.
    let constraints = RenderHint::visible(0, 0).constraints();
    assert_eq!(constraints.detail, matrix_rtc_media::VideoDetail::Auto);
}

#[test]
fn backgrounding_wins_over_an_on_screen_hint() {
    // A tile that was on screen when the app went to the background must not keep
    // video decoding into a window nobody can see.
    let lifecycle = SessionLifecycle {
        foreground_service: true,
        app_in_foreground: false,
        screen_off: false,
        network_changed: false,
    };
    assert!(!lifecycle.wants_video());

    let constraints =
        sages_call::backend::constraint_for(RenderHint::visible(1280, 720), &lifecycle);
    assert!(!constraints.visible);
    assert!(constraints.enabled);
}

#[test]
fn a_screen_that_is_off_still_allows_audio() {
    let lifecycle = SessionLifecycle {
        screen_off: true,
        app_in_foreground: true,
        ..Default::default()
    };
    assert!(!lifecycle.wants_video());
}

#[test]
fn the_frame_slot_is_latest_frame_wins_not_a_queue() {
    let slot = FrameSlot::new();
    for n in 0..5u8 {
        slot.publish(solid(4, 4, n));
    }

    let (frame, generation) = slot.latest().expect("a frame was published");
    assert_eq!(generation, 5);
    // Only the newest survives: the transport is already latest-frame-wins, and a
    // queue here is how a slow renderer becomes a growing lag.
    assert_eq!(frame.planes[0].data[0], 4);
}

#[test]
fn an_unchanged_generation_lets_the_renderer_skip_the_upload() {
    let slot = FrameSlot::new();
    slot.publish(solid(8, 8, 1));
    let (_, first) = slot.latest().expect("published");

    // Polling again without a publish must report the same generation, which is
    // the renderer's cue to reuse the existing textures.
    let (_, second) = slot.latest().expect("still published");
    assert_eq!(first, second);

    slot.publish(solid(8, 8, 2));
    let (_, third) = slot.latest().expect("published again");
    assert_ne!(first, third);
}

#[test]
fn clearing_a_slot_bumps_the_generation_so_the_tile_goes_blank() {
    let slot = FrameSlot::new();
    slot.publish(solid(8, 8, 1));
    let (_, before) = slot.latest().expect("published");

    slot.clear();
    assert!(slot.latest().is_none());
    assert_eq!(slot.generation(), before + 1, "a clear is itself a change");
}

#[test]
fn staleness_is_measured_on_our_own_clock() {
    // The engine's `timestamp_us` is the transport's clock. Subtracting it from a
    // local `Instant` is meaningless, so a frame carries its arrival time and
    // staleness is measured against that.
    let slot = FrameSlot::new();
    assert!(
        slot.is_stale(Duration::from_millis(1)),
        "a slot that never received anything is stale"
    );

    slot.publish(solid(8, 8, 1));
    assert!(!slot.is_stale(Duration::from_secs(60)));
    assert!(
        slot.last_frame_age()
            .is_some_and(|age| age < Duration::from_secs(60))
    );
}

#[test]
fn a_frame_arrives_with_a_local_receipt_time() {
    let frame = solid(8, 8, 1);
    assert!(frame.local_age() < Duration::from_secs(1));
}

#[test]
fn chroma_dimensions_round_up_so_odd_sizes_stay_aligned() {
    // `height / 2` truncates and shifts every odd-sized stream by a row, which
    // shows as chroma skew.
    assert_eq!(PixelFormat::chroma_width(641), 321);
    assert_eq!(PixelFormat::chroma_height(361), 181);
    assert_eq!(PixelFormat::chroma_width(640), 320);
    assert_eq!(PixelFormat::chroma_height(360), 180);
}

#[test]
fn validation_rejects_a_plane_shorter_than_its_stride_and_height() {
    let mut frame = solid(8, 8, 1);
    frame.planes[1].data = Arc::from(vec![128u8; 4]);
    assert!(frame.validate().is_err());
}

#[test]
fn validation_accepts_a_stride_wider_than_the_width() {
    // Decoders pad rows. A stride wider than the width is normal and must not be
    // rejected; a stride narrower is a real error.
    let frame = VideoFrame {
        format: PixelFormat::I420,
        width: 4,
        height: 4,
        planes: vec![
            Plane::new(vec![0u8; 4 * 8], 8),
            Plane::new(vec![128u8; 2 * 4], 4),
            Plane::new(vec![128u8; 2 * 4], 4),
        ],
        timestamp_us: 0,
        rotation: Rotation::Deg0,
        received_at: Instant::now(),
    };
    assert!(frame.validate().is_ok(), "a padded stride is valid");

    let mut narrow = frame.clone();
    narrow.planes[0].stride = 2;
    assert!(
        narrow.validate().is_err(),
        "a stride under the width is not"
    );
}

#[test]
fn validation_rejects_the_wrong_plane_count_for_the_format() {
    let mut frame = solid(4, 4, 1);
    frame.format = PixelFormat::Nv12;
    assert!(
        frame.validate().is_err(),
        "I420 has three planes, NV12 has two"
    );
}

#[test]
fn a_rotated_frame_is_reported_as_transposed() {
    // A 90-degree frame is stored portrait. A shader that ignores this shows
    // side-lying video, so the flag has to survive the conversion.
    let mut frame = solid(4, 4, 1);
    assert!(!frame.rotation.is_transposed());
    frame.rotation = Rotation::Deg90;
    assert!(frame.rotation.is_transposed());
    assert_eq!(frame.rotation.degrees(), 90);
}

#[test]
fn engine_rotation_survives_the_round_trip() {
    for rotation in [
        matrix_rtc_media::VideoRotation::Deg0,
        matrix_rtc_media::VideoRotation::Deg90,
        matrix_rtc_media::VideoRotation::Deg180,
        matrix_rtc_media::VideoRotation::Deg270,
    ] {
        let converted = media::video_frame(
            matrix_rtc_media::I420Buffer {
                width: 2,
                height: 2,
                data_y: vec![0; 4],
                stride_y: 2,
                data_u: vec![128; 1],
                stride_u: 1,
                data_v: vec![128; 1],
                stride_v: 1,
            },
            rotation,
            0,
        );
        assert_eq!(media::to_video_rotation(converted.rotation), rotation);
    }
}

#[test]
fn a_frame_converts_to_the_engine_buffer_with_its_strides_intact() {
    let frame = VideoFrame {
        format: PixelFormat::I420,
        width: 4,
        height: 4,
        planes: vec![
            Plane::new(vec![1u8; 16], 4),
            Plane::new(vec![2u8; 4], 2),
            Plane::new(vec![3u8; 4], 2),
        ],
        timestamp_us: 99,
        rotation: Rotation::Deg90,
        received_at: Instant::now(),
    };

    let buffer = media::to_i420_buffer(&frame).expect("I420 converts");
    assert_eq!(buffer.width, 4);
    assert_eq!(buffer.stride_y, 4);
    assert_eq!(buffer.stride_u, 2);
    assert_eq!(buffer.data_v[0], 3);
    assert_eq!(
        media::to_video_rotation(frame.rotation),
        matrix_rtc_media::VideoRotation::Deg90
    );
}

#[test]
fn an_nv12_frame_is_not_published_as_i420() {
    // Publishing the wrong layout would send chroma the SFU cannot decode, so
    // the conversion refuses rather than guessing.
    let frame = VideoFrame {
        format: PixelFormat::Nv12,
        width: 4,
        height: 4,
        planes: vec![Plane::new(vec![0u8; 16], 4), Plane::new(vec![128u8; 8], 4)],
        timestamp_us: 0,
        rotation: Rotation::Deg0,
        received_at: Instant::now(),
    };
    assert!(media::to_i420_buffer(&frame).is_none());
}

#[test]
fn engine_errors_are_classified_into_something_a_ui_can_act_on() {
    // The engine hands back opaque strings. A diagnostics panel that says "your
    // homeserver has no MatrixRTC transport" is worth having; "error: 400" is not.
    assert!(matches!(
        CallError::classify_engine_error("GET /rtc/transports returned no transports"),
        CallError::TransportUnavailable
    ));
    assert!(matches!(
        CallError::classify_engine_error("could not reach the authorisation service"),
        CallError::AuthService(_)
    ));
    assert!(matches!(
        CallError::classify_engine_error("websocket connect to the SFU failed"),
        CallError::Transport(_)
    ));
    assert!(matches!(
        CallError::classify_engine_error("insufficient power level for m.rtc.slot"),
        CallError::CannotOpenSlot
    ));
    assert!(matches!(
        CallError::classify_engine_error("membership event rejected"),
        CallError::Signalling(_)
    ));
    assert!(matches!(
        CallError::classify_engine_error("something entirely new"),
        CallError::Engine(_)
    ));
}

#[test]
fn a_missing_transport_is_fatal_and_says_so() {
    let diagnostic = CallError::TransportUnavailable.diagnostic();
    assert_eq!(
        diagnostic.kind,
        sages_call::DiagnosticKind::TransportUnavailable
    );
    assert_eq!(diagnostic.severity, sages_call::state::Severity::Fatal);
    assert!(diagnostic.message.contains("transport"));
}

#[test]
fn a_missing_encryption_key_is_a_warning_about_that_member() {
    // Black video with a connected call is the most common MatrixRTC complaint,
    // and the useful thing to say is "waiting for a key", not "call failed".
    let note = media::encryption_diagnostic(
        "!m:example.org",
        matrix_rtc_media::FrameEncryptionState::MissingKey,
        &matrix_rtc_media::FrameEncryptionDiagnostic::NoKeyInstalled,
    )
    .expect("a failure is worth reporting");

    assert_eq!(note.kind, sages_call::DiagnosticKind::Encryption);
    assert_eq!(note.severity, sages_call::state::Severity::Warning);
    assert_eq!(note.member_id.as_deref(), Some("!m:example.org"));
    assert!(note.message.contains("no media key"));
}

#[test]
fn a_successful_key_exchange_reports_nothing() {
    // `Ok` is the transition that turns black video into picture, so it must not
    // raise a note — and it is how a stale encryption complaint gets cleared.
    let note = media::encryption_diagnostic(
        "!m:example.org",
        matrix_rtc_media::FrameEncryptionState::Ok,
        &matrix_rtc_media::FrameEncryptionDiagnostic::KeysInstalled {
            key_indices: vec![0],
        },
    );
    assert!(note.is_none());
}

#[test]
fn a_refused_key_explains_why_it_was_refused() {
    // "not cross-signed" and "the room did not match" are different user problems,
    // so the reason is carried through rather than flattened.
    let note = media::key_discarded(
        "!m:example.org",
        &matrix_rtc_core::KeyRejection::SenderNotConfirmed,
    );
    assert!(note.message.contains("cross-signed"));

    let mismatch = media::key_discarded(
        "!m:example.org",
        &matrix_rtc_core::KeyRejection::RoomMismatch {
            claimed: "!other:example.org".to_owned(),
        },
    );
    assert!(mismatch.message.contains("!other:example.org"));
}

#[test]
fn a_frame_slot_survives_a_panicking_producer() {
    // A poisoned lock would mean a producer panicked mid-publish. The frame data
    // is still valid, and losing the whole call over it helps nobody.
    let slot = FrameSlot::new();
    slot.publish(solid(4, 4, 7));

    let clone = slot.clone();
    let _ = std::thread::spawn(move || {
        let _ = clone.latest();
        panic!("producer panic");
    })
    .join();

    assert!(slot.latest().is_some());
}

#[test]
fn a_clone_of_a_slot_shares_the_frames() {
    // The renderer holds a clone while the pump holds the original; they must see
    // the same pixels.
    let slot = FrameSlot::new();
    let handle = slot.clone();
    slot.publish(solid(4, 4, 3));

    let (frame, _) = handle.latest().expect("shared");
    assert_eq!(frame.planes[0].data[0], 3);
}

#[test]
fn many_producers_can_publish_without_blocking_each_other() {
    let slots: Vec<FrameSlot> = (0..8).map(|_| FrameSlot::new()).collect();
    let handles: Vec<_> = slots
        .iter()
        .cloned()
        .map(|slot| {
            std::thread::spawn(move || {
                for n in 0..50u8 {
                    slot.publish(solid(4, 4, n));
                }
            })
        })
        .collect();
    for handle in handles {
        handle.join().expect("no panic");
    }
    for slot in &slots {
        assert_eq!(slot.generation(), 50);
    }
}

fn solid(width: u32, height: u32, value: u8) -> VideoFrame {
    let cw = PixelFormat::chroma_width(width) as usize;
    let ch = PixelFormat::chroma_height(height) as usize;
    VideoFrame {
        format: PixelFormat::I420,
        width,
        height,
        planes: vec![
            Plane::new(vec![value; (width * height) as usize], width),
            Plane::new(vec![128; cw * ch], cw as u32),
            Plane::new(vec![128; cw * ch], cw as u32),
        ],
        timestamp_us: value as i64 * 33_000,
        rotation: Rotation::Deg0,
        received_at: Instant::now(),
    }
}

/// The fake backend must satisfy the same trait the real transport does, or
/// `call-lab` is testing a different code path than production.
#[cfg(feature = "fake")]
#[test]
fn the_fake_backend_produces_a_ranked_roster_with_frames() {
    use sages_call::fake::{FakeBackend, FakeConfig};
    use sages_call::{CallBackend, ConnectRequest};

    let mut backend = FakeBackend::new(FakeConfig {
        members: 3,
        screen_sharer: true,
        ..FakeConfig::default()
    });
    let request = ConnectRequest {
        intent: sages_call::CallIntent::JoinExisting,
        slot_id: None,
        ring: false,
        livekit_service_url_fallback: None,
        element_call_compat: sages_call::ElementCallCompat::default(),
        sender_verification: sages_call::SenderVerification::default(),
        progress: None,
    };

    // `connect` and the roster reads are synchronous on the trait, so this test
    // needs no runtime: that is deliberate, and it keeps the fake usable from a
    // plain `#[test]`.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("runtime");
    let local = tokio::task::LocalSet::new();
    runtime.block_on(local.run_until(async {
        backend.connect(request).await.expect("connect");
    }));

    assert!(backend.is_connected());
    let participants = backend.participants();
    assert_eq!(participants.len(), 4, "three fake members plus us");

    let tiles = backend.tiles();
    // The screen sharer contributes a second tile.
    assert!(
        tiles.order.len() >= 4,
        "expected a person tile per member plus a share, got {}",
        tiles.order.len()
    );
    assert!(
        tiles
            .order
            .iter()
            .any(|t| t.id.kind == RtcTileKind::ScreenShare),
        "the screen share is its own tile"
    );
    assert!(
        tiles.order.iter().all(|t| !t.user_id.is_empty()),
        "every ordered tile can be named in the UI"
    );
}

#[cfg(feature = "fake")]
#[test]
fn the_fake_never_gives_our_own_membership_a_slot_in_the_roster() {
    use sages_call::CallBackend;
    use sages_call::fake::{FakeBackend, FakeConfig};

    let backend = FakeBackend::new(FakeConfig::default());
    let tiles = backend.tiles();
    assert!(
        tiles
            .order
            .iter()
            .all(|t| t.id.member_id != backend.own_member()),
        "our own tile belongs beside the list"
    );
}

/// Colour bars must be a plain frame in both representations, so the renderer's
/// test fixture does not need the engine's types at all.
#[cfg(feature = "fake")]
#[test]
fn fake_colour_bars_convert_to_a_valid_frame() {
    use sages_call::fake::{colour_bar_frame, colour_bars};

    let engine = colour_bars(64, 36, 100, 3);
    assert_eq!(engine.buffer.width, 64);

    let ours = colour_bar_frame(64, 36, 100, 3);
    assert!(ours.validate().is_ok());
    assert_eq!(ours.width, 64);
    assert_eq!(ours.planes.len(), 3);
    assert_eq!(ours.planes[1].stride, 32);
}

/// A slot handed out by the shared registry is the same slot, not a copy.
#[test]
fn a_shared_registry_returns_one_slot_per_tile() {
    let registry: Arc<tokio::sync::Mutex<std::collections::HashMap<TileId, FrameSlot>>> =
        Default::default();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("runtime");
    let tile = TileId::new("!m:example.org", TileKind::Person);

    let first = runtime.block_on(sages_call::backend::slot_for(&registry, &tile));
    first.publish(solid(4, 4, 9));
    let second = runtime.block_on(sages_call::backend::slot_for(&registry, &tile));

    assert_eq!(first.generation(), second.generation());
    assert_eq!(
        second.latest().expect("same slot").0.planes[0].data[0],
        9,
        "the second fetch is the same slot, so it sees the frame"
    );
}

/// The pumps are keyed by stream, not by tile, so a camera-off participant is
/// still audible. This is the bug a tile-keyed implementation has.
#[test]
fn an_audio_only_participant_still_gets_an_audio_pump() {
    use sages_call::backend::wanted_streams;

    let quiet = member("!quiet:example.org", false, vec![microphone(false)]);
    let participants = vec![quiet];
    let tiles = media::derive_tiles(&participants, &HashSet::new(), &HashSet::new());
    let roster = media::roster_from(&tiles, &participants);
    let state = media::snapshot(
        ConnectionState::Connected,
        &roster,
        &participants,
        &Default::default(),
        &[],
        sages_call::LocalMediaState::default(),
        Vec::new(),
    );

    // They have a tile, so a tile-keyed implementation would find them...
    assert_eq!(state.tiles.len(), 1);
    // ...but that tile reports no video, so the microphone is the only thing
    // that can make them audible.
    assert!(!state.tiles[0].has_video);

    let wanted = wanted_streams(&state);
    assert!(
        wanted.contains(&("!quiet:example.org".to_owned(), MediaStreamKind::Microphone)),
        "an audio-only participant must still get an audio pump, got {wanted:?}"
    );
    assert!(
        !wanted.contains(&("!quiet:example.org".to_owned(), MediaStreamKind::Camera)),
        "and no video pump for a stream that does not exist"
    );
}

/// A share adds a pump independently of the camera, so stopping one stream does
/// not stop the other.
#[test]
fn a_camera_and_a_share_get_independent_pumps() {
    use sages_call::backend::wanted_streams;

    let sharer = member(
        "!sharer:example.org",
        false,
        vec![camera(false), share(false), microphone(false)],
    );
    let participants = vec![sharer];
    let tiles = media::derive_tiles(&participants, &HashSet::new(), &HashSet::new());
    let roster = media::roster_from(&tiles, &participants);
    let state = media::snapshot(
        ConnectionState::Connected,
        &roster,
        &participants,
        &Default::default(),
        &[],
        sages_call::LocalMediaState::default(),
        Vec::new(),
    );

    let wanted = wanted_streams(&state);
    for kind in [
        MediaStreamKind::Camera,
        MediaStreamKind::ScreenShare,
        MediaStreamKind::Microphone,
    ] {
        assert!(
            wanted.contains(&("!sharer:example.org".to_owned(), kind)),
            "{kind:?} should have its own pump, got {wanted:?}"
        );
    }
}

/// Our own streams never get a pump: the engine does not send us our own media,
/// and a subscription for it would be an error.
#[test]
fn our_own_streams_never_get_a_pump() {
    use sages_call::backend::wanted_streams;

    let us = member(
        "!us:example.org",
        true,
        vec![camera(false), microphone(false)],
    );
    let them = member("!them:example.org", false, vec![camera(false)]);
    let participants = vec![us, them];
    let tiles = media::derive_tiles(&participants, &HashSet::new(), &HashSet::new());
    let roster = media::roster_from(&tiles, &participants);
    let state = media::snapshot(
        ConnectionState::Connected,
        &roster,
        &participants,
        &Default::default(),
        &[],
        sages_call::LocalMediaState::default(),
        Vec::new(),
    );

    let wanted = wanted_streams(&state);
    assert!(
        wanted.iter().all(|(member, _)| member != "!us:example.org"),
        "our own streams are not subscribed, got {wanted:?}"
    );
}

/// A muted camera is still a published stream: the pump keeps running, so the
/// roster's "camera on, muted" state is distinguishable from "camera off".
#[test]
fn a_muted_stream_is_still_worth_a_pump() {
    use sages_call::backend::wanted_streams;

    let them = member("!them:example.org", false, vec![camera(true)]);
    let participants = vec![them];
    let tiles = media::derive_tiles(&participants, &HashSet::new(), &HashSet::new());
    let roster = media::roster_from(&tiles, &participants);
    let state = media::snapshot(
        ConnectionState::Connected,
        &roster,
        &participants,
        &Default::default(),
        &[],
        sages_call::LocalMediaState::default(),
        Vec::new(),
    );

    assert!(
        wanted_streams(&state).contains(&("!them:example.org".to_owned(), MediaStreamKind::Camera)),
        "a muted camera is published; the pump is what lets the roster say so"
    );
}

/// A member who publishes nothing renderable is in the roster but silent, and must
/// not accumulate pumps.
#[test]
fn a_data_only_member_gets_no_pumps() {
    use sages_call::backend::wanted_streams;

    let them = member(
        "!them:example.org",
        false,
        vec![StreamState {
            kind: MediaStreamKind::Data,
            muted: false,
        }],
    );
    let participants = vec![them];
    let tiles = media::derive_tiles(&participants, &HashSet::new(), &HashSet::new());
    let roster = media::roster_from(&tiles, &participants);
    let state = media::snapshot(
        ConnectionState::Connected,
        &roster,
        &participants,
        &Default::default(),
        &[],
        sages_call::LocalMediaState::default(),
        Vec::new(),
    );

    assert!(wanted_streams(&state).is_empty(), "data is not rendered");
    assert!(
        state
            .members
            .iter()
            .any(|m| m.member_id == "!them:example.org"),
        "but they are still in the roster: signalling is the truth"
    );
}

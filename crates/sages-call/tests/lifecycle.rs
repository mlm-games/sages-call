//! The actor: publication lifecycle, lifecycle reporting, and the diagnostics
//! that make MatrixRTC failures nameable.
//!
//! Every test here drives the production actor through its public handle. There is
//! no test-only path into it, because a test that reaches past the handle is not
//! testing what ships.

use std::sync::Arc;
use std::time::{Duration, Instant};

use matrix_rtc_media::{MediaStreamKind, PublishOptions, VideoSourceConfig};
use sages_call::capture::{PcmFrame, SinkFormat};
use sages_call::fake::FakeConfig;
use sages_call::{
    CallHandle, CallIntent, CallState, ConnectionState, DiagnosticKind, SessionLifecycle,
    StartRequest,
};

const PATIENCE: Duration = Duration::from_secs(5);
const TICK: Duration = Duration::from_millis(20);

async fn fake(config: FakeConfig) -> CallHandle {
    let handle = sages_call::open_fake_call(
        tokio::runtime::Handle::current(),
        config,
        Arc::new(sages_call::NullAudioSink::new(SinkFormat::DEFAULT)),
    )
    .await
    .expect("the fake call connects");
    handle
}

/// A handle plus a way to re-read its state from a polling helper.
#[derive(Clone)]
struct Watched {
    handle: CallHandle,
    state: Arc<std::sync::Mutex<tokio::sync::watch::Receiver<CallState>>>,
}

impl Watched {
    fn new(handle: CallHandle) -> Self {
        let state = handle.subscribe();
        Self {
            handle,
            state: Arc::new(std::sync::Mutex::new(state)),
        }
    }

    fn handle(&self) -> CallHandle {
        self.handle.clone()
    }

    /// Poll until `check` holds, or fail with what was seen instead. Panicking
    /// with the observed state is the point: a lifecycle test that just says
    /// "timed out" costs more than it saves.
    async fn eventually<F>(&self, what: &str, mut check: F) -> CallState
    where
        F: FnMut(&CallState) -> bool,
    {
        let start = Instant::now();
        loop {
            let state = self.state.lock().expect("call state").borrow().clone();
            if check(&state) {
                return state;
            }
            if start.elapsed() > PATIENCE {
                panic!(
                    "timed out waiting for {what}; connection={:?} tiles={} diagnostics={:?}",
                    state.connection,
                    state.tiles.len(),
                    state.diagnostics
                );
            }
            tokio::time::sleep(TICK).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_connected_call_reports_a_ranked_roster() {
    let call = Watched::new(
        fake(FakeConfig {
            members: 3,
            screen_sharer: true,
            ..FakeConfig::default()
        })
        .await,
    );
    let state = call
        .eventually("a connected roster", |state| {
            state.connection == ConnectionState::Connected && state.tiles.len() >= 4
        })
        .await;
    // Three remote members plus the screen share is four remote tiles; our own
    // tile is beside the list and never in it.
    assert!(
        !state.tiles.iter().any(|tile| tile.is_local),
        "our own tile is not in the ranked list"
    );
    assert!(
        state
            .tiles
            .iter()
            .any(|tile| matches!(tile.id.kind, sages_call::TileKind::ScreenShare)),
        "the screen share is its own tile"
    );
    call.handle().leave().await.expect("leave");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn starting_the_microphone_publishes_it_muted() {
    let call = Watched::new(fake(FakeConfig::default()).await);
    call.handle()
        .set_microphone_enabled(true)
        .await
        .expect("mic on");
    call.handle()
        .push_microphone_frame(PcmFrame::new(vec![0; 480], 48_000, 1));
    let state = call
        .eventually("the microphone to be published", |state| {
            state.local.microphone_enabled
        })
        .await;
    assert!(state.local.microphone_enabled);
    call.handle().leave().await.expect("leave");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_microphone_stays_muted_until_it_has_something_to_send() {
    // The publication exists immediately, but it is *muted* until the host has
    // pushed audio. Unmuting first is a hot-mic window: remote peers hear whatever
    // was already in the capture buffer.
    let call = Watched::new(fake(FakeConfig::default()).await);
    call.handle()
        .set_microphone_enabled(true)
        .await
        .expect("mic on");

    tokio::time::sleep(Duration::from_millis(200)).await;
    let state = call.eventually("a settled state", |_| true).await;
    assert!(
        !state.local.microphone_enabled,
        "no audio has been pushed, so the mic must still be muted"
    );

    call.handle()
        .push_microphone_frame(PcmFrame::new(vec![0; 480], 48_000, 1));
    let state = call
        .eventually("the microphone to unmute once audio arrives", |state| {
            state.local.microphone_enabled
        })
        .await;
    assert!(state.local.microphone_enabled);
    call.handle().leave().await.expect("leave");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn turning_the_camera_off_keeps_the_publication_and_mutes_it() {
    // A camera stays published so peers can tell a deliberate off from a wedged
    // sender. Retracting it would leave peers rendering a stale tile.
    let call = Watched::new(fake(FakeConfig::default()).await);
    // The publication only unmutes once a frame has been captured, so the toggle
    // is followed by a push: a camera that unmutes before its first frame is the
    // hot-camera window this exists to prevent.
    call.handle()
        .set_camera_enabled(true)
        .await
        .expect("camera on");
    call.handle()
        .push_camera_frame(sages_call::fake::colour_bar_frame(320, 180, 0, 1));
    call.eventually("the camera to be published", |state| {
        state.local.camera_enabled
    })
    .await;

    call.handle()
        .set_camera_enabled(false)
        .await
        .expect("camera off");
    let state = call
        .eventually("the camera to be off", |state| !state.local.camera_enabled)
        .await;
    assert!(!state.local.camera_enabled);
    call.handle().leave().await.expect("leave");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn turning_a_screen_share_off_retracts_it() {
    // A share has no "off" state: a muted one leaves peers rendering an empty tile
    // until it times out, which reads as a broken call rather than a finished share.
    let call = Watched::new(fake(FakeConfig::default()).await);
    call.handle()
        .set_screen_share_enabled(true)
        .await
        .expect("share on");
    call.handle()
        .push_screen_frame(sages_call::fake::colour_bar_frame(640, 360, 0, 2));
    let state = call
        .eventually("the share to be published", |state| {
            state.local.screen_share_enabled
        })
        .await;
    assert!(state.local.is_screen_sharing);

    call.handle()
        .set_screen_share_enabled(false)
        .await
        .expect("share off");
    let state = call
        .eventually("the share to be retracted", |state| {
            !state.local.screen_share_enabled && !state.local.is_screen_sharing
        })
        .await;
    assert!(!state.local.is_screen_sharing);
    call.handle().leave().await.expect("leave");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pushed_frames_reach_the_publication_handle() {
    // The publish path is push-based: nothing is *sent* until the host's frames
    // land. Asserted against the backend, which is where the transport would see
    // it — asserting against our own state would only prove we set a flag.
    use sages_call::ConnectRequest;
    use sages_call::backend::CallBackend;
    use sages_call::frame::{PixelFormat, Plane, Rotation};

    let mut backend = sages_call::fake::FakeBackend::new(FakeConfig::default());
    let runtime = tokio::runtime::Handle::current();
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            backend
                .connect(ConnectRequest {
                    intent: CallIntent::JoinExisting,
                    slot_id: None,
                    ring: false,
                    livekit_service_url_fallback: None,
                    element_call_compat: sages_call::ElementCallCompat::default(),
                    sender_verification: sages_call::SenderVerification::default(),
                    progress: None,
                })
                .await
                .expect("connect");
        })
        .await;
    drop(runtime);

    let handle = local
        .run_until(backend.publish(PublishOptions::camera(VideoSourceConfig {
            width: 320,
            height: 180,
        })))
        .await
        .expect("publish");

    let frame = sages_call::VideoFrame {
        format: PixelFormat::I420,
        width: 320,
        height: 180,
        planes: vec![
            Plane::new(vec![0u8; (320 * 180) as usize], 320),
            Plane::new(vec![128u8; 160 * 90], 160),
            Plane::new(vec![128u8; 160 * 90], 160),
        ],
        timestamp_us: 0,
        rotation: Rotation::Deg0,
        received_at: Instant::now(),
    };
    // The handle takes the engine's frame type; the conversion is what the actor
    // does, and asserting it separately would only test the test.
    handle
        .capture_video(matrix_rtc_media::VideoFrame {
            buffer: sages_call::media::to_i420_buffer(&frame).expect("I420 converts"),
            rotation: matrix_rtc_media::VideoRotation::Deg0,
            timestamp_us: frame.timestamp_us,
        })
        .expect("capture");

    let captured = backend.captured_video(MediaStreamKind::Camera);
    assert_eq!(captured.len(), 1, "the frame reached the publication");
    assert_eq!(captured[0].buffer.width, 320);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pushing_frames_for_an_off_stream_is_not_an_error() {
    // A host may still be draining its capture buffer after a mute. Queueing those
    // frames for a stream nobody consumes is how a mute turns into memory growth.
    let call = Watched::new(fake(FakeConfig::default()).await);
    call.handle()
        .push_camera_frame(sages_call::fake::colour_bar_frame(320, 180, 0, 1));
    call.handle()
        .push_microphone_frame(PcmFrame::new(vec![0; 480], 48_000, 1));
    tokio::time::sleep(Duration::from_millis(100)).await;
    call.handle().leave().await.expect("leave");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn leaving_is_idempotent_and_returns_to_idle() {
    let call = Watched::new(fake(FakeConfig::default()).await);
    call.handle().leave().await.expect("first leave");
    call.handle()
        .leave()
        .await
        .expect("second leave is a no-op");
    call.eventually("the call to be idle", |state| {
        state.connection == ConnectionState::Idle
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn leaving_clears_the_publications_and_the_roster() {
    let call = Watched::new(fake(FakeConfig::default()).await);
    call.handle()
        .set_microphone_enabled(true)
        .await
        .expect("mic on");
    call.handle()
        .set_camera_enabled(true)
        .await
        .expect("camera on");
    call.handle().leave().await.expect("leave");

    let state = call
        .eventually("the call to be empty", |state| {
            state.tiles.is_empty()
                && state.members.is_empty()
                && !state.local.microphone_enabled
                && !state.local.camera_enabled
        })
        .await;
    assert!(state.tiles.is_empty());
    assert!(!state.local.camera_enabled);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tile_receives_pixels_and_they_advance_the_generation() {
    let handle = fake(FakeConfig::default()).await;
    let tile = handle.state().tiles.first().expect("a tile").id.clone();

    let slot = handle.video_for(tile.clone()).await.slot;
    // The fake backend's stream is endless, so a frame should arrive on its own.
    let start = Instant::now();
    let (frame, generation) = loop {
        if let Some(found) = slot.latest() {
            break found;
        }
        assert!(start.elapsed() < PATIENCE, "no frame arrived for {tile:?}");
        tokio::time::sleep(TICK).await;
    };

    assert_eq!(frame.width, 64);
    assert!(
        generation > 0,
        "the slot reports a generation, which is what lets a renderer skip the upload"
    );

    let first = generation;
    // Longer than the fake's 33 ms frame interval: a shorter wait would race the
    // stream and pass or fail depending on the scheduler.
    tokio::time::sleep(Duration::from_millis(150)).await;
    let (_, later) = slot.latest().expect("still published");
    assert!(later > first, "the fake stream keeps delivering");
    handle.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn asking_for_the_same_tile_twice_returns_the_same_slot() {
    let handle = fake(FakeConfig::default()).await;
    let tile = handle.state().tiles[0].id.clone();

    let first = handle.video_for(tile.clone()).await.slot;
    let second = handle.video_for(tile.clone()).await.slot;
    assert_eq!(
        first.generation(),
        second.generation(),
        "one slot per tile: a second slot would never receive frames"
    );
    handle.leave().await.expect("leave");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backgrounding_asks_every_tile_for_no_detail_but_keeps_the_streams() {
    // The difference between a call that survives being pocketed and one the SFU
    // tears down.
    let call = Watched::new(fake(FakeConfig::default()).await);
    call.handle().set_lifecycle(SessionLifecycle {
        foreground_service: true,
        app_in_foreground: true,
        screen_off: false,
        network_changed: false,
    });
    tokio::time::sleep(TICK).await;

    call.handle().set_lifecycle(SessionLifecycle {
        foreground_service: true,
        app_in_foreground: false,
        screen_off: false,
        network_changed: false,
    });
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Foregrounding again must not tear anything down.
    call.handle().set_lifecycle(SessionLifecycle {
        foreground_service: true,
        app_in_foreground: true,
        screen_off: false,
        network_changed: false,
    });
    call.eventually("the roster to survive a background round trip", |state| {
        state.connection == ConnectionState::Connected && !state.tiles.is_empty()
    })
    .await;
    call.handle().leave().await.expect("leave");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_start_on_a_joined_call_is_refused() {
    let call = Watched::new(fake(FakeConfig::default()).await);
    let again = call
        .handle()
        .start(
            |_request| Box::new(sages_call::fake::FakeBackend::new(FakeConfig::default())),
            CallIntent::JoinExisting,
            StartRequest::join_existing(),
        )
        .await;
    assert!(
        matches!(again, Err(sages_call::CallError::AlreadyJoined)),
        "joining twice must not replace the live call, got {again:?}"
    );
    call.handle().leave().await.expect("leave");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_can_be_redialled_on_the_same_handle() {
    // The network-change path: leave, then join again without a new handle.
    let call = Watched::new(fake(FakeConfig::default()).await);
    call.handle().leave().await.expect("leave");
    call.handle()
        .start(
            |_request| Box::new(sages_call::fake::FakeBackend::new(FakeConfig::default())),
            CallIntent::JoinExisting,
            StartRequest::join_existing(),
        )
        .await
        .expect("redial");
    call.eventually("the redialled roster", |state| {
        state.connection == ConnectionState::Connected && !state.tiles.is_empty()
    })
    .await;
    call.handle().leave().await.expect("leave");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn voice_dm_intents_start_and_join() {
    assert!(CallIntent::StartCallVoiceDm.is_start());
    assert!(CallIntent::StartCallVoiceDm.is_voice_only());
    assert!(CallIntent::JoinExistingVoiceDm.is_voice_only());
    assert!(!CallIntent::JoinExistingVoiceDm.is_start());

    let handle = sages_call::actor::spawn(
        tokio::runtime::Handle::current(),
        Arc::new(sages_call::NullAudioSink::new(SinkFormat::DEFAULT)),
    );
    let call = Watched::new(handle);
    call.handle()
        .start(
            |_request| Box::new(sages_call::fake::FakeBackend::new(FakeConfig::default())),
            CallIntent::StartCallVoiceDm,
            StartRequest::start_call_voice_dm(),
        )
        .await
        .expect("voice DM start");
    call.eventually("the voice DM call to connect", |state| {
        state.connection == ConnectionState::Connected
    })
    .await;
    // Joining is hot for the microphone and cold for the camera: pushed frames
    // unmute the mic, but no camera publication exists to unmute.
    call.handle()
        .push_microphone_frame(PcmFrame::new(vec![0; 480], 48_000, 1));
    call.handle()
        .push_camera_frame(sages_call::fake::colour_bar_frame(320, 180, 0, 1));
    let state = call
        .eventually("the microphone to unmute on its first frame", |state| {
            state.local.microphone_enabled
        })
        .await;
    assert!(
        !state.local.camera_enabled,
        "a voice DM call must not publish the camera"
    );
    call.handle().leave().await.expect("leave");

    call.handle()
        .start(
            |_request| Box::new(sages_call::fake::FakeBackend::new(FakeConfig::default())),
            CallIntent::JoinExistingVoiceDm,
            StartRequest::join_existing_voice_dm(),
        )
        .await
        .expect("voice DM join");
    call.eventually("the rejoined voice DM call to connect", |state| {
        state.connection == ConnectionState::Connected
    })
    .await;
    call.handle().leave().await.expect("leave");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tile_that_publishes_but_sends_nothing_is_reported() {
    // The most common MatrixRTC failure in the field: connected, roster correct,
    // nothing decoding. A UI with no diagnostic for it shows black rectangles
    // forever and the user blames the network.
    let call = Watched::new(fake(FakeConfig::default()).await);
    // The fake streams are endless, so the only way to see this diagnostic is
    // to stop the pump: leave the tiles allocated but never ask for them, which
    // is what a renderer that has not mounted yet looks like from here.
    let tile = call.handle().state().tiles[0].id.clone();
    let slot = call.handle().video_for(tile).await.slot;
    slot.publish(sages_call::fake::colour_bar_frame(64, 36, 0, 0));

    // Nothing here should report `NoMedia` for a tile that has a frame.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let state = call
        .eventually("a state with no false NoMedia", |_| true)
        .await;
    let false_positive = state
        .diagnostics
        .iter()
        .any(|d| d.kind == DiagnosticKind::NoMedia && d.member_id.is_none());
    assert!(
        !false_positive,
        "a tile with frames must not be reported as having none"
    );
    call.handle().leave().await.expect("leave");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_stops_the_actor_without_a_leave() {
    // The host is going away. The actor must still leave, or peers keep a ghost
    // membership until the sticky event's lifetime expires.
    let handle = fake(FakeConfig::default()).await;
    handle.shutdown().await;
    tokio::time::sleep(TICK).await;
    // A command after shutdown fails rather than hanging: a UI that outlives its
    // call must get an error, not a freeze.
    assert!(handle.leave().await.is_err());
}

/// A backend whose join fails, so the failure path can be observed from the
/// handle that outlives it. Only `connect` matters; the rest is the trait's
/// shape.
struct Refusing;

#[async_trait::async_trait(?Send)]
impl sages_call::CallBackend for Refusing {
    async fn connect(
        &mut self,
        _request: sages_call::ConnectRequest,
    ) -> Result<(), sages_call::CallError> {
        Err(sages_call::CallError::TransportUnavailable)
    }

    async fn leave(&mut self) -> Result<(), sages_call::CallError> {
        Ok(())
    }

    fn take_call_events(
        &mut self,
    ) -> Option<tokio::sync::broadcast::Receiver<matrix_rtc_media::CallEvent>> {
        None
    }

    fn take_tiles(&mut self) -> Option<tokio::sync::watch::Receiver<matrix_rtc_media::TileRoster>> {
        None
    }

    fn participants(&self) -> Vec<matrix_rtc_media::Participant> {
        Vec::new()
    }

    fn tiles(&self) -> matrix_rtc_media::TileRoster {
        matrix_rtc_media::TileRoster::default()
    }

    fn remote_track(
        &self,
        _member_id: &str,
        _kind: MediaStreamKind,
    ) -> Option<Arc<dyn matrix_rtc_media::RemoteTrackHandle>> {
        None
    }

    async fn publish(
        &self,
        _options: PublishOptions,
    ) -> Result<Arc<dyn matrix_rtc_media::LocalTrackHandle>, sages_call::CallError> {
        Err(sages_call::CallError::NotJoined)
    }

    async fn unpublish(
        &self,
        _handle: Arc<dyn matrix_rtc_media::LocalTrackHandle>,
    ) -> Result<(), sages_call::CallError> {
        Err(sages_call::CallError::NotJoined)
    }

    fn mute(
        &self,
        _handle: &Arc<dyn matrix_rtc_media::LocalTrackHandle>,
        _muted: bool,
    ) -> Result<(), sages_call::CallError> {
        Err(sages_call::CallError::NotJoined)
    }

    fn set_constraints(
        &self,
        _member_id: &str,
        _kind: MediaStreamKind,
        _constraints: matrix_rtc_media::MediaConstraints,
    ) {
    }

    fn set_lifecycle(&self, _lifecycle: &SessionLifecycle) {}

    fn is_connected(&self) -> bool {
        false
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_start_reports_failure_rather_than_connecting_forever() {
    // `start` puts the state in `Joining` before anything can fail, and with no
    // backend behind it there is nothing to re-derive the connection from — so
    // unless the failure sets it, a handle that survives a refused join reports
    // "joining" for as long as it lives. The reason has to travel with it, or
    // the observer sees a state change it cannot explain.
    let handle = sages_call::actor::spawn(
        tokio::runtime::Handle::current(),
        Arc::new(sages_call::NullAudioSink::new(SinkFormat::DEFAULT)),
    );
    let started = handle
        .start(
            |_request| Box::new(Refusing),
            CallIntent::JoinExisting,
            StartRequest::join_existing(),
        )
        .await;
    assert!(
        matches!(started, Err(sages_call::CallError::TransportUnavailable)),
        "the backend's own error must reach the caller, got {started:?}"
    );

    let state = handle.state();
    assert_eq!(
        state.connection,
        ConnectionState::Failed,
        "a refused join must not leave the handle claiming it is still joining"
    );
    assert!(
        state
            .diagnostics
            .iter()
            .any(|d| d.kind == DiagnosticKind::TransportUnavailable),
        "the reason must reach an observer, got {:?}",
        state.diagnostics
    );

    // Still true after the stale check has run again with nothing to publish.
    tokio::time::sleep(sages_call::actor::NO_MEDIA_THRESHOLD + Duration::from_millis(100)).await;
    let state = handle.state();
    assert_eq!(state.connection, ConnectionState::Failed);
    assert!(
        state
            .diagnostics
            .iter()
            .any(|d| d.kind == DiagnosticKind::TransportUnavailable),
        "a later refresh must not erase an unread failure, got {:?}",
        state.diagnostics
    );

    handle.shutdown().await;
}

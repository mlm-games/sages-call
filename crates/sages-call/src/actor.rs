//! The call actor: the single owner of a joined call.
//!
//! Two facts about `matrix_rtc_livekit::Call` dictate this whole shape:
//!
//! * `Call::join` must run inside a `tokio::task::LocalSet` — it panics
//!   outside one, because the core's command sender is `?Send`.
//! * `Call::leave` **consumes** the `Call`.
//!
//! Neither composes with an `Arc<Call>` behind a `watch` channel. So the call
//! lives on a dedicated thread — an OS thread natively, a Web Worker on the
//! web — driving a `LocalSet` over Sages' own runtime, and everything else
//! reaches it through channels.
//!
//! The actor owns, deliberately:
//!
//! * the backend, so `leave` runs exactly once and sends the Matrix leave — a
//!   dropped `Call` never does, so peers would keep a ghost membership until the
//!   sticky event's lifetime expires;
//! * the per-tile frame pumps, so a stopped stream's pump is cancelled rather
//!   than left awaiting a stream that will never produce;
//! * the local publish handles, because a publication persists until it is
//!   explicitly retracted — dropping the handle is not "stop";
//! * every write to the state channel, so no task races another into a
//!   half-updated snapshot.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use matrix_rtc_media::{MediaStreamKind, PublishOptions};
use tokio::sync::{Mutex, broadcast, mpsc, oneshot, watch};

// Same shape on both: `web_workers` re-exports `std::thread` on native, and
// hands the actor a Web Worker on the web. The thread is not incidental — the
// backend's `Call` is `!Send` and must never leave the `LocalSet` it joined.
#[cfg(not(target_family = "wasm"))]
use std::thread;
#[cfg(target_family = "wasm")]
use web_workers as thread;

use crate::backend::{CallBackend, ConnectRequest, ElementCallCompat, SenderVerification};
use crate::capture::{AudioMixer, AudioSink, CaptureSource, PcmFrame};
use crate::errors::CallError;
use crate::frame::{FrameSlot, TileVideo, VideoFrame};
use crate::state::{
    CallState, ConnectionState, Diagnostic, DiagnosticKind, LocalMediaState, RenderHint,
    SessionLifecycle, TileId,
};

/// How long a visible tile may go without a frame before it is reported as a
/// problem instead of left black.
pub const NO_MEDIA_THRESHOLD: Duration = Duration::from_secs(2);

/// The audio level above which a membership counts as speaking.
pub const SPEAKING_THRESHOLD: f32 = 0.15;

/// In-flight microphone writes allowed at once. `capture_audio` applies
/// backpressure, so the writes are awaited on their own tasks; this bounds how
/// many may be outstanding.
const MAX_PENDING_WRITES: usize = 64;

/// How often the actor polls for commands, engine events and roster changes.
///
/// Short enough that a mute button feels instant, long enough that the poll costs
/// nothing measurable: media does not flow through this loop at all — the pumps
/// write into `FrameSlot`s and the mixer directly — so there is no per-frame
/// wakeup to serve.
const ACTOR_TICK: Duration = Duration::from_millis(20);

/// How the user wants this call to start.
///
/// `StartCall` may open a slot and may ring. `JoinExisting` must do neither:
/// overwriting a live slot would evict the people already in it, and an
/// unsolicited ring summons people into a call they did not ask for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallIntent {
    StartCall,
    StartCallVoiceDm,
    JoinExisting,
    JoinExistingVoiceDm,
}

impl CallIntent {
    /// Starting intents may open a slot and ring; joining intents must do neither.
    pub fn is_start(self) -> bool {
        matches!(self, Self::StartCall | Self::StartCallVoiceDm)
    }

    /// Voice intents start joined with the camera off; video stays available on
    /// demand through the usual camera toggle.
    pub fn is_voice_only(self) -> bool {
        matches!(self, Self::StartCallVoiceDm | Self::JoinExistingVoiceDm)
    }
}

/// What a host asks for when it starts a call.
#[derive(Clone, Debug, Default)]
pub struct StartRequest {
    /// Only honoured for `StartCall`: ask the homeserver to notify the room.
    pub ring: bool,
    /// A hand-configured SFU endpoint, for a homeserver that advertises none.
    pub livekit_service_url_fallback: Option<String>,
    /// The MatrixRTC slot. `None` uses the engine default, `m.call#ROOM`.
    pub slot_id: Option<String>,
    pub element_call_compat: ElementCallCompat,
    pub sender_verification: SenderVerification,
    /// Live connection-stage updates for the connecting UI.
    pub progress: Option<tokio::sync::watch::Sender<crate::state::ConnectingPhase>>,
}

impl StartRequest {
    /// A call this client is starting: open the slot, and ring the room.
    pub fn start_call() -> Self {
        Self {
            ring: true,
            ..Self::default()
        }
    }

    /// A call this client is joining. Never opens a slot, never rings.
    pub fn join_existing() -> Self {
        Self::default()
    }

    /// A voice call this client is starting in a DM: open the slot, ring the
    /// room, and start with the camera off.
    pub fn start_call_voice_dm() -> Self {
        Self {
            ring: true,
            ..Self::default()
        }
    }

    /// A voice call this client is joining. Never opens a slot, never rings.
    pub fn join_existing_voice_dm() -> Self {
        Self::default()
    }
}

/// Builds the backend for one call. Called on the actor's thread, inside its
/// `LocalSet`, which is what lets a backend open a slot and join.
///
/// `Send` because the factory travels down the command channel from whichever
/// thread the host called from. The `CallBackend` it returns need not be: it is
/// built on the far side and stays on the actor's thread.
pub type BackendFactory = Box<dyn FnOnce(ConnectRequest) -> Box<dyn CallBackend> + Send + 'static>;

/// Commands into the actor. Everything that can fail replies on a `oneshot`, so
/// a caller learns the outcome instead of assuming success — an optimistic
/// `set_camera(true)` that silently fails is how a UI ends up claiming to send
/// video it is not.
///
/// No `Debug`: it carries closures and pixel buffers.
pub enum Command {
    Start(
        BackendFactory,
        CallIntent,
        StartRequest,
        oneshot::Sender<Result<(), CallError>>,
    ),
    Leave(oneshot::Sender<Result<(), CallError>>),
    SetMicrophone(bool, oneshot::Sender<Result<(), CallError>>),
    SetCamera(bool, oneshot::Sender<Result<(), CallError>>),
    SetScreenShare(bool, oneshot::Sender<Result<(), CallError>>),
    SetHandRaised(bool, oneshot::Sender<Result<(), CallError>>),
    SendReaction(String, String, oneshot::Sender<Result<(), CallError>>),
    SetPlaybackMuted {
        member_id: String,
        muted: bool,
        reply: oneshot::Sender<Result<(), CallError>>,
    },
    SetPlaybackVolume {
        member_id: String,
        volume: f32,
        reply: oneshot::Sender<Result<(), CallError>>,
    },
    SwitchCamera(oneshot::Sender<Result<(), CallError>>),
    SetRenderHint {
        tile: TileId,
        hint: RenderHint,
    },
    PushCapture {
        source: CaptureSource,
        payload: CapturePayload,
    },
    VideoReady(CaptureSource),
    SetLifecycle(SessionLifecycle),
    SetRedraw(Arc<dyn Fn() + Send + Sync>),
    Shutdown(oneshot::Sender<Result<(), CallError>>),
}

pub enum CapturePayload {
    Video(VideoFrame),
    Audio(PcmFrame),
}

type PendingVideo = Arc<std::sync::Mutex<HashMap<CaptureSource, VideoFrame>>>;

/// What a host gets back. Cheap to clone, and the only thing the UI touches.
#[derive(Clone)]
pub struct CallHandle {
    commands: mpsc::UnboundedSender<Command>,
    state: watch::Receiver<CallState>,
    slots: Arc<Mutex<HashMap<TileId, FrameSlot>>>,
    pending_video: PendingVideo,
}

impl CallHandle {
    /// Start or join with an explicit backend factory.
    ///
    /// `make_backend` is called on the actor's thread, inside its `LocalSet`, so a
    /// backend may open a slot and join there. This is the seam a transport plugs
    /// into; `join_existing` and `start_call` are the intents spelled for a host
    /// that does not care which transport it got.
    pub async fn start(
        &self,
        make_backend: impl FnOnce(ConnectRequest) -> Box<dyn CallBackend> + Send + 'static,
        intent: CallIntent,
        request: StartRequest,
    ) -> Result<(), CallError> {
        let (tx, rx) = oneshot::channel();
        self.send(Command::Start(Box::new(make_backend), intent, request, tx))?;
        rx.await.map_err(|_| stopped())?
    }

    /// Leave. Sends the Matrix leave and releases every publication, pump and
    /// slot. Idempotent.
    pub async fn leave(&self) -> Result<(), CallError> {
        let (tx, rx) = oneshot::channel();
        self.send(Command::Leave(tx))?;
        rx.await.map_err(|_| stopped())?
    }

    pub async fn set_microphone_enabled(&self, enabled: bool) -> Result<(), CallError> {
        self.reply(|tx| Command::SetMicrophone(enabled, tx)).await
    }

    pub async fn set_camera_enabled(&self, enabled: bool) -> Result<(), CallError> {
        self.reply(|tx| Command::SetCamera(enabled, tx)).await
    }

    pub async fn set_screen_share_enabled(&self, enabled: bool) -> Result<(), CallError> {
        self.reply(|tx| Command::SetScreenShare(enabled, tx)).await
    }

    pub async fn set_hand_raised(&self, raised: bool) -> Result<(), CallError> {
        self.reply(|tx| Command::SetHandRaised(raised, tx)).await
    }

    /// Mute one remote member for me only: their audio leaves the mix, their
    /// tile and signalling are untouched.
    pub async fn set_member_playback_muted(
        &self,
        member_id: &str,
        muted: bool,
    ) -> Result<(), CallError> {
        self.reply(|tx| Command::SetPlaybackMuted {
            member_id: member_id.to_owned(),
            muted,
            reply: tx,
        })
        .await
    }

    /// Per-member playback gain, 0.0..=1.0. 1.0 is the default and clears
    /// any stored override.
    pub async fn set_member_playback_volume(
        &self,
        member_id: &str,
        volume: f32,
    ) -> Result<(), CallError> {
        self.reply(|tx| Command::SetPlaybackVolume {
            member_id: member_id.to_owned(),
            volume,
            reply: tx,
        })
        .await
    }

    /// Flip the local camera between front and back. The capture host owns
    /// the lens itself; this records the intent in call state so a host that
    /// observes state (or a UI) can act on it.
    pub async fn switch_camera(&self) -> Result<(), CallError> {
        self.reply(Command::SwitchCamera).await
    }

    pub async fn send_reaction(&self, emoji: &str, name: &str) -> Result<(), CallError> {
        self.reply(|tx| Command::SendReaction(emoji.into(), name.into(), tx))
            .await
    }

    /// Tell the engine how a tile is being rendered. Fire-and-forget: this is a
    /// hint, and blocking a layout pass on an SFU round trip would be worse than
    /// one frame at the wrong simulcast layer.
    pub fn set_render_hint(&self, tile: TileId, hint: RenderHint) {
        let _ = self.send(Command::SetRenderHint { tile, hint });
    }

    /// Pixels for one tile, allocated on first request. Idempotent, so a renderer
    /// may call it every frame.
    pub async fn video_for(&self, tile: TileId) -> TileVideo {
        let slot = crate::backend::slot_for(&self.slots, &tile).await;
        TileVideo { id: tile, slot }
    }

    pub fn push_camera_frame(&self, frame: VideoFrame) {
        self.push_video(CaptureSource::Camera, frame);
    }

    pub fn push_screen_frame(&self, frame: VideoFrame) {
        self.push_video(CaptureSource::ScreenShare, frame);
    }

    fn push_video(&self, source: CaptureSource, frame: VideoFrame) {
        let mut pending = self.pending_video.lock().expect("pending video");
        if pending.insert(source, frame).is_none()
            && self.send(Command::VideoReady(source)).is_err()
        {
            pending.remove(&source);
        }
    }

    pub fn push_microphone_frame(&self, frame: PcmFrame) {
        let _ = self.send(Command::PushCapture {
            source: CaptureSource::Microphone,
            payload: CapturePayload::Audio(frame),
        });
    }

    /// Register the repaint requestor. Frames arrive on the actor's thread and a
    /// Repose renderer cannot be touched from there, so the host hands over a
    /// closure that only schedules a frame.
    pub fn set_redraw(&self, redraw: Arc<dyn Fn() + Send + Sync>) {
        let _ = self.send(Command::SetRedraw(redraw));
    }

    /// Report app lifecycle, so backgrounding pauses rendering without ending the
    /// call.
    pub fn set_lifecycle(&self, lifecycle: SessionLifecycle) {
        let _ = self.send(Command::SetLifecycle(lifecycle));
    }

    pub fn state(&self) -> CallState {
        self.state.borrow().clone()
    }

    pub fn subscribe(&self) -> watch::Receiver<CallState> {
        self.state.clone()
    }

    /// Stop the actor thread. Idempotent, and leaves cleanly.
    pub async fn shutdown(&self) {
        let (tx, rx) = oneshot::channel();
        if self.send(Command::Shutdown(tx)).is_ok() {
            let _ = rx.await;
        }
    }

    fn send(&self, command: Command) -> Result<(), CallError> {
        self.commands.send(command).map_err(|_| stopped())
    }

    async fn reply(
        &self,
        build: impl FnOnce(oneshot::Sender<Result<(), CallError>>) -> Command,
    ) -> Result<(), CallError> {
        let (tx, rx) = oneshot::channel();
        self.send(build(tx))?;
        rx.await.map_err(|_| stopped())?
    }
}

fn stopped() -> CallError {
    CallError::Internal("the call actor has stopped".into())
}

/// Spawn the actor on its own thread.
///
/// `rt` is Sages' existing runtime. The actor does **not** build a second one:
/// the call borrows the room's `Client`, and two reactors would give the SDK two
/// independent timer contexts.
///
/// On the web that thread is a Web Worker rather than an OS thread; everything
/// below is written against the one `thread` abstraction for both.
pub fn spawn(rt: tokio::runtime::Handle, sink: Arc<dyn AudioSink>) -> CallHandle {
    let (commands, rx) = mpsc::unbounded_channel::<Command>();
    let (state_tx, state_rx) = watch::channel(CallState::default());
    let slots: Arc<Mutex<HashMap<TileId, FrameSlot>>> = Default::default();

    // The `Actor` is built *inside* the thread, not moved into it. It holds a
    // `Box<dyn CallBackend>`, which is `!Send` by design — a backend's `Call`
    // cannot leave the `LocalSet` it joined on — so it must never cross a thread
    // boundary even when it is `None`.
    let actor_slots = slots.clone();
    let actor_state = state_rx.clone();
    let pending_video = PendingVideo::default();
    let actor_video = pending_video.clone();
    thread::Builder::new()
        .name("sages-call".into())
        .spawn(move || {
            let actor = Actor {
                state_tx,
                state: actor_state,
                slots: actor_slots,
                pending_video: actor_video,
                backend: None,
                events: None,
                tiles: None,
                status: None,
                pumps: BTreeMap::new(),
                writes: Vec::new(),
                publications: Publications::default(),
                mixer: Arc::new(Mutex::new(AudioMixer::new(sink))),
                playback_muted: HashMap::new(),
                playback_volumes: HashMap::new(),
                levels: HashMap::new(),
                active_speakers: Vec::new(),
                reactions: HashMap::new(),
                lifecycle: SessionLifecycle::default(),
                diagnostics: Vec::new(),
                redraw: Default::default(),
                capture_seen: Default::default(),
                last_stale_check: Instant::now(),
                dirty: false,
            };
            let local = tokio::task::LocalSet::new();
            rt.block_on(local.run_until(actor.run(rx)));
        })
        .expect("spawn the sages-call actor thread");

    CallHandle {
        commands,
        state: state_rx,
        slots,
        pending_video,
    }
}

/// One local publication, and whether it is currently *on*.
///
/// The handle and the on/off flag are separate, and the difference is the whole
/// point. A camera or microphone that is switched off stays **published and
/// muted**: peers must be able to tell a deliberate "off" from a sender that has
/// wedged. So "off" is not "no handle" — it is a handle in the `Muted` state.
/// Only a screen share is retracted, because a share has no "off" state and a
/// muted one leaves peers rendering an empty tile until it times out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PubState {
    /// Published and muted by the user.
    Muted,
    /// Published muted, waiting for the first captured frame before unmuting.
    Pending,
    /// Published and sending.
    Live,
}

struct Publication {
    handle: Arc<dyn matrix_rtc_media::LocalTrackHandle>,
    state: PubState,
}

#[derive(Default)]
struct Publications {
    microphone: Option<Publication>,
    camera: Option<Publication>,
    screen: Option<Publication>,
    camera_facing: crate::state::CameraFacing,
}

impl Publications {
    /// What the UI shows: whether each source is currently sending. A published
    /// but muted stream reports `false`, which is what "switched off" means.
    fn state(&self) -> LocalMediaState {
        let on = |source| self.slot(source).is_some_and(|p| p.state == PubState::Live);
        LocalMediaState {
            microphone_enabled: on(CaptureSource::Microphone),
            camera_enabled: on(CaptureSource::Camera),
            screen_share_enabled: on(CaptureSource::ScreenShare),
            // A share is "sharing" while it is published and unmuted: publication
            // state, not intent, so it goes false however the share ended.
            is_screen_sharing: on(CaptureSource::ScreenShare),
            camera_facing: self.camera_facing,
        }
    }

    fn toggle_camera_facing(&mut self) {
        self.camera_facing = self.camera_facing.toggled();
    }

    fn for_source(
        &self,
        source: CaptureSource,
    ) -> Option<Arc<dyn matrix_rtc_media::LocalTrackHandle>> {
        self.slot(source).map(|p| p.handle.clone())
    }

    fn is_on(&self, source: CaptureSource) -> bool {
        self.slot(source).is_some_and(|p| p.state == PubState::Live)
    }

    /// Published muted and still waiting for its first captured frame. A
    /// publication the user muted is `Muted`, not pending: the tick must not
    /// unmute it just because the host is still pushing frames.
    fn is_pending(&self, source: CaptureSource) -> bool {
        self.slot(source)
            .is_some_and(|p| p.state == PubState::Pending)
    }

    fn slot(&self, source: CaptureSource) -> Option<&Publication> {
        match source {
            CaptureSource::Camera => self.camera.as_ref(),
            CaptureSource::ScreenShare => self.screen.as_ref(),
            CaptureSource::Microphone => self.microphone.as_ref(),
        }
    }

    fn slot_mut(&mut self, source: CaptureSource) -> Option<&mut Publication> {
        match source {
            CaptureSource::Camera => self.camera.as_mut(),
            CaptureSource::ScreenShare => self.screen.as_mut(),
            CaptureSource::Microphone => self.microphone.as_mut(),
        }
    }

    fn set(&mut self, source: CaptureSource, handle: Arc<dyn matrix_rtc_media::LocalTrackHandle>) {
        let slot = Publication {
            handle,
            state: PubState::Pending,
        };
        match source {
            CaptureSource::Camera => self.camera = Some(slot),
            CaptureSource::ScreenShare => self.screen = Some(slot),
            CaptureSource::Microphone => self.microphone = Some(slot),
        }
    }

    /// Move a published source between `Live` and `Muted` without giving up
    /// the handle. Only valid when one is already published; a caller that
    /// wants a handle must use [`Self::set`].
    fn set_on(&mut self, source: CaptureSource, on: bool) {
        if let Some(publication) = self.slot_mut(source) {
            publication.state = if on { PubState::Live } else { PubState::Muted };
        }
    }

    fn clear(&mut self, source: CaptureSource) {
        match source {
            CaptureSource::Camera => self.camera = None,
            CaptureSource::ScreenShare => self.screen = None,
            CaptureSource::Microphone => self.microphone = None,
        }
    }
}

/// A task on the actor's `LocalSet`, aborted when dropped. Every pump is wrapped
/// in one, so leaving really does stop the frame consumers.
struct Task(tokio::task::JoinHandle<()>);

impl Drop for Task {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct Actor {
    /// The sender, so the actor can publish. `CallHandle` holds the receiver.
    state_tx: watch::Sender<CallState>,
    state: watch::Receiver<CallState>,
    slots: Arc<Mutex<HashMap<TileId, FrameSlot>>>,
    pending_video: PendingVideo,
    backend: Option<Box<dyn CallBackend>>,
    events: Option<broadcast::Receiver<matrix_rtc_media::CallEvent>>,
    tiles: Option<watch::Receiver<matrix_rtc_media::TileRoster>>,
    status: Option<watch::Receiver<matrix_rtc_media::CallStatus>>,
    /// One pump per live remote stream, keyed by `(member_id, stream kind)`.
    pumps: BTreeMap<(String, MediaStreamKind), Task>,
    /// Outstanding awaited media writes, reaped each loop turn.
    writes: Vec<Task>,
    publications: Publications,
    mixer: Arc<Mutex<AudioMixer>>,
    playback_muted: HashMap<String, bool>,
    playback_volumes: HashMap<String, f32>,
    levels: HashMap<String, f32>,
    active_speakers: Vec<String>,
    reactions: HashMap<String, (String, Instant)>,
    lifecycle: SessionLifecycle,
    diagnostics: Vec<Diagnostic>,
    redraw: Redraw,
    /// Which sources the host has pushed a captured frame for. A publication is
    /// only unmuted once there is something to send — unmuting first opens a
    /// hot-mic and hot-camera window.
    ///
    /// A plain mutex, not the actor's async one: this is set and read on the actor's
    /// own thread and never held across an await.
    capture_seen: std::sync::Mutex<std::collections::HashSet<CaptureSource>>,
    last_stale_check: Instant,
    dirty: bool,
}

impl Actor {
    /// The actor's loop.
    ///
    /// Polled rather than selected. A `select!` over `&mut self` fields is
    /// rejected by the borrow checker — each branch would need the actor
    /// mutably while another branch holds it — and the obvious workarounds
    /// (moving fields out and back on every iteration, or wrapping the actor in a
    /// `Mutex`) each cost more than they buy.
    ///
    /// Polling is also the right shape here. Commands are the only thing that
    /// needs prompt handling; media does not flow through this loop at all —
    /// frame and audio pumps push into `FrameSlot`s and the mixer directly — so
    /// there is nothing per-frame for a wakeup to deliver.
    async fn run(mut self, mut rx: mpsc::UnboundedReceiver<Command>) {
        let mut ticker = tokio::time::interval(ACTOR_TICK);
        // The first tick completes immediately; skip it so a redial does not
        // report stale tiles it never had a chance to receive.
        ticker.tick().await;

        loop {
            let mut stopping = false;
            while let Ok(command) = rx.try_recv() {
                if !self.handle(command).await {
                    stopping = true;
                    break;
                }
            }
            if stopping || rx.is_closed() {
                break;
            }

            self.settle_pending_publications();
            if self.drain_events() {
                let _ = self.teardown().await;
                self.refresh();
            }
            self.drain_status().await;
            self.check_tiles_changed();
            self.reap_writes();
            // One mix per tick combines every speaker; flushing per received
            // frame would write each member separately and lose the sum.
            let _ = self.mixer.lock().await.flush();
            ticker.tick().await;
            let stale_due =
                Instant::now().duration_since(self.last_stale_check) >= NO_MEDIA_THRESHOLD;
            if self.state_dirty() {
                if stale_due {
                    self.last_stale_check = Instant::now();
                }
                self.refresh();
            }
        }

        // The host dropped the handle without an explicit leave. Still leave: a
        // dropped `Call` never sends the Matrix leave.
        let _ = self.teardown().await;
    }

    fn reap_writes(&mut self) {
        self.writes.retain(|task| !task.0.is_finished());
    }

    /// Take everything the engine has broadcast since the last pass. One
    /// `Lagged` is a resynchronise, not an exit: the roster is the truth and one
    /// read away, so a missed event must not leave the UI showing a stale roster.
    fn drain_events(&mut self) -> bool {
        let mut lagged: Option<u64> = None;
        let mut closed = false;
        loop {
            // The receiver is taken out for the read and put back each round, so
            // `apply_event` can take `&mut self`. Holding it across the call is
            // the borrow the compiler will not allow, and the events are cheap.
            let outcome = match self.events.as_mut() {
                Some(events) => events.try_recv(),
                None => return closed,
            };
            match outcome {
                Ok(event) => {
                    self.apply_event(event);
                    self.dirty = true;
                }
                Err(broadcast::error::TryRecvError::Empty) => break,
                Err(broadcast::error::TryRecvError::Lagged(missed)) => {
                    // Keep draining: `Lagged` means the events are gone, not that
                    // the channel is finished.
                    lagged = Some(missed);
                    self.dirty = true;
                }
                Err(broadcast::error::TryRecvError::Closed) => {
                    self.events = None;
                    self.note(Diagnostic::warning(
                        DiagnosticKind::NetworkLost,
                        "the call ended".to_owned(),
                    ));
                    closed = true;
                    break;
                }
            }
        }
        if let Some(missed) = lagged {
            tracing::warn!(missed, "call event stream lagged");
            self.note(Diagnostic::warning(
                DiagnosticKind::Internal,
                format!("missed {missed} call events; resynchronised from the roster"),
            ));
        }
        closed
    }

    /// v0.5 reports end reasons and degraded media on the join lifecycle rather
    /// than on the event stream. The engine has already left by the time it
    /// reports an end, but `leave` is idempotent, so still issue it to release
    /// anything the engine kept alive.
    async fn drain_status(&mut self) {
        let Some(mut status) = self.status.take() else {
            return;
        };
        while status.has_changed().unwrap_or(false) {
            match status.borrow_and_update().clone() {
                matrix_rtc_media::CallStatus::Connecting
                | matrix_rtc_media::CallStatus::Calling { .. } => {
                    self.set_connection(ConnectionState::Joining);
                }
                matrix_rtc_media::CallStatus::Connected { degraded, .. } => {
                    self.set_connection(if degraded {
                        ConnectionState::Reconnecting
                    } else {
                        ConnectionState::Connected
                    });
                }
                matrix_rtc_media::CallStatus::Ended { reason } => {
                    self.note(Diagnostic::warning(
                        DiagnosticKind::NetworkLost,
                        format!("the call ended: {reason:?}"),
                    ));
                    let mut backend = self.backend.take();
                    self.drop_backend();
                    if let Some(backend) = backend.as_mut() {
                        let _ = backend.leave().await;
                    }
                    self.set_connection(ConnectionState::Ended);
                    self.refresh();
                    return;
                }
            }
        }
        self.status = Some(status);
    }

    /// Whether the engine's roster has moved since the last snapshot.
    fn check_tiles_changed(&mut self) {
        let Some(tiles) = self.tiles.as_mut() else {
            return;
        };
        match tiles.has_changed() {
            Ok(true) => {
                let _ = tiles.borrow_and_update();
                self.dirty = true;
            }
            Ok(false) => {}
            Err(_) => {
                // The engine is gone. Commands keep working, so a redial can
                // start a fresh subscription.
                self.tiles = None;
                self.dirty = true;
            }
        }
    }

    /// Whether there is anything to re-derive.
    ///
    /// Cheap on purpose: called every tick, so it must not clone a roster.
    fn state_dirty(&self) -> bool {
        self.dirty || Instant::now().duration_since(self.last_stale_check) >= NO_MEDIA_THRESHOLD
    }

    /// `false` when the actor should stop.
    async fn handle(&mut self, command: Command) -> bool {
        match command {
            Command::Start(make_backend, intent, request, reply) => {
                let result = self.start(make_backend, intent, request).await;
                if let Err(error) = &result {
                    self.note(error.diagnostic());
                }
                self.refresh();
                let _ = reply.send(result);
                true
            }
            Command::Leave(reply) => {
                let result = self.teardown().await;
                self.refresh();
                let _ = reply.send(result);
                // Stay alive: redialling after a network change reuses the same
                // handle, and the engine subscriptions are gone until the next
                // start.
                true
            }
            Command::SetMicrophone(enabled, reply) => {
                let result = self
                    .set_publication(CaptureSource::Microphone, enabled)
                    .await;
                self.after(&result);
                let _ = reply.send(result);
                true
            }
            Command::SetCamera(enabled, reply) => {
                let result = self.set_publication(CaptureSource::Camera, enabled).await;
                self.after(&result);
                let _ = reply.send(result);
                true
            }
            Command::SetScreenShare(enabled, reply) => {
                let result = self
                    .set_publication(CaptureSource::ScreenShare, enabled)
                    .await;
                self.after(&result);
                let _ = reply.send(result);
                true
            }
            Command::SetHandRaised(raised, reply) => {
                let result = match &self.backend {
                    Some(backend) => backend.set_hand_raised(raised).await,
                    None => Err(CallError::NotJoined),
                };
                self.after(&result);
                let _ = reply.send(result);
                true
            }
            Command::SendReaction(emoji, name, reply) => {
                let result = match &self.backend {
                    Some(backend) => backend.send_reaction(&emoji, &name).await,
                    None => Err(CallError::NotJoined),
                };
                if result.is_ok() {
                    let own = self
                        .state
                        .borrow()
                        .members
                        .iter()
                        .find(|member| member.is_local)
                        .map(|member| member.member_id.clone());
                    if let Some(own) = own {
                        self.reactions.insert(own, (emoji, Instant::now()));
                    }
                }
                self.after(&result);
                let _ = reply.send(result);
                true
            }
            Command::SetPlaybackMuted {
                member_id,
                muted,
                reply,
            } => {
                self.mixer.lock().await.set_muted(&member_id, muted);
                let user_id = self
                    .state
                    .borrow()
                    .member(&member_id)
                    .map(|member| member.user_id.clone())
                    .unwrap_or_else(|| member_id.clone());
                if muted {
                    self.playback_muted.insert(user_id, muted);
                } else {
                    self.playback_muted.remove(&user_id);
                }
                self.after(&Ok::<(), CallError>(()));
                let _ = reply.send(Ok(()));
                true
            }
            Command::SetPlaybackVolume {
                member_id,
                volume,
                reply,
            } => {
                let volume = volume.clamp(0.0, 1.0);
                self.mixer.lock().await.set_gain(&member_id, volume);
                let user_id = self
                    .state
                    .borrow()
                    .member(&member_id)
                    .map(|member| member.user_id.clone())
                    .unwrap_or_else(|| member_id.clone());
                if volume >= 1.0 {
                    self.playback_volumes.remove(&user_id);
                } else {
                    self.playback_volumes.insert(user_id, volume);
                }
                self.after(&Ok::<(), CallError>(()));
                let _ = reply.send(Ok(()));
                true
            }
            Command::SwitchCamera(reply) => {
                self.publications.toggle_camera_facing();
                self.after(&Ok::<(), CallError>(()));
                let _ = reply.send(Ok(()));
                true
            }
            Command::SetRenderHint { tile, hint } => {
                let constraints = crate::backend::constraint_for(hint, &self.lifecycle);
                if let Some(backend) = self.backend.as_ref() {
                    backend.set_constraints(&tile.member_id, tile.video_stream(), constraints);
                }
                true
            }
            Command::PushCapture { source, payload } => {
                self.push_capture(source, payload);
                true
            }
            Command::VideoReady(source) => {
                let frame = self
                    .pending_video
                    .lock()
                    .expect("pending video")
                    .remove(&source);
                if let Some(frame) = frame {
                    self.push_capture(source, CapturePayload::Video(frame));
                }
                true
            }
            Command::SetLifecycle(lifecycle) => {
                self.set_lifecycle(lifecycle);
                true
            }
            Command::SetRedraw(redraw) => {
                *self.redraw.borrow_mut() = Some(redraw);
                true
            }
            Command::Shutdown(reply) => {
                let result = self.teardown().await;
                self.refresh();
                let _ = reply.send(result);
                false
            }
        }
    }

    async fn start(
        &mut self,
        make_backend: Box<dyn FnOnce(ConnectRequest) -> Box<dyn CallBackend>>,
        intent: CallIntent,
        request: StartRequest,
    ) -> Result<(), CallError> {
        if self.backend.is_some() {
            return Err(CallError::AlreadyJoined);
        }
        self.slots.lock().await.clear();
        self.mixer.lock().await.reset();
        self.diagnostics.clear();
        self.set_connection(match intent {
            CallIntent::StartCall | CallIntent::StartCallVoiceDm => ConnectionState::OpeningSlot,
            CallIntent::JoinExisting | CallIntent::JoinExistingVoiceDm => ConnectionState::Joining,
        });
        // `set_connection` republishes the state it found, so a previous
        // attempt's failure would ride along under this one's banner.
        let mut published = self.state.borrow().clone();
        published.diagnostics.clear();
        let _ = self.state_tx.send_replace(published);

        if let Some(progress) = &request.progress {
            let _ = progress.send(crate::state::ConnectingPhase::Preparing);
        }
        let connect = ConnectRequest {
            intent,
            slot_id: request.slot_id,
            ring: request.ring,
            livekit_service_url_fallback: request.livekit_service_url_fallback,
            element_call_compat: request.element_call_compat,
            sender_verification: request.sender_verification,
            progress: request.progress,
        };
        let mut backend = make_backend(connect.clone());
        if let Err(error) = backend.connect(connect).await {
            // `set_connection` above put us in `OpeningSlot`/`Joining`, and
            // `refresh` cannot re-derive a connection it has no backend for —
            // it keeps whatever is there. Leaving it would show "joining" for
            // as long as the handle lives.
            self.note(error.diagnostic());
            self.set_connection(ConnectionState::Failed);
            self.refresh();
            return Err(error);
        }

        // Subscribe before the first read: an event arriving between `connect`
        // and the subscription would otherwise be missed, and the actor only
        // re-reads the roster when something tells it to.
        self.events = backend.take_call_events();
        self.tiles = backend.take_tiles();
        self.status = backend.take_status();
        self.backend = Some(backend);
        self.set_connection(ConnectionState::Connected);
        self.refresh();
        // Join hot, like Element Call: the microphone publishes muted now and
        // unmutes on the first captured frame, and the camera does the same
        // unless this is a voice-only intent. A failed publish is noted but
        // must not fail the join; the user can toggle from the call screen.
        let microphone = self.set_publication(CaptureSource::Microphone, true).await;
        self.after(&microphone);
        if !intent.is_voice_only() {
            let camera = self.set_publication(CaptureSource::Camera, true).await;
            self.after(&camera);
        }
        Ok(())
    }

    async fn teardown(&mut self) -> Result<(), CallError> {
        let Some(mut backend) = self.backend.take() else {
            self.set_connection(ConnectionState::Idle);
            return Ok(());
        };
        // Publications first: leaving with a live camera can otherwise put one
        // more unmuted frame on the wire after the leave.
        self.drop_backend();
        self.slots.lock().await.clear();
        self.mixer.lock().await.reset();

        let result = backend.leave().await;
        self.set_connection(if result.is_ok() {
            ConnectionState::Idle
        } else {
            ConnectionState::Ended
        });
        result
    }

    /// Turn a local source on or off.
    ///
    /// Off is not always "retract". A camera stays published and muted, so peers
    /// can tell a deliberate off from a wedged sender. A screen share is
    /// retracted, because a share has no "off" state and a muted one leaves peers
    /// rendering an empty tile until it times out — which reads as a broken call
    /// rather than a finished share.
    async fn set_publication(
        &mut self,
        source: CaptureSource,
        enabled: bool,
    ) -> Result<(), CallError> {
        let Some(backend) = self.backend.as_ref() else {
            return Err(CallError::NotJoined);
        };
        let existing = self.publications.for_source(source);
        match (existing, enabled) {
            // Already on, asked on: nothing to do. Retrying the mute would be
            // harmless but pointless, and this is the path a redundant UI event
            // takes.
            (Some(_), true) if self.publications.is_on(source) => Ok(()),
            // Already published and waiting for its first frame: unmuting here
            // would open the hot-mic window the pending state exists to prevent.
            // The tick unmutes once capture arrives.
            (Some(_), true) if self.publications.is_pending(source) => Ok(()),
            (Some(handle), true) => {
                backend.mute(&handle, false)?;
                self.publications.set_on(source, true);
                Ok(())
            }
            // A share is retracted rather than muted: a muted share leaves peers
            // rendering an empty tile until it times out, which reads as a broken
            // call rather than a finished share.
            (Some(handle), false) if source == CaptureSource::ScreenShare => {
                self.publications.clear(source);
                self.capture_seen
                    .lock()
                    .expect("capture seen")
                    .remove(&source);
                backend.unpublish(handle).await
            }
            // Camera and microphone stay published, muted. The handle is kept so
            // turning them back on is a mute rather than a fresh publish — and a
            // fresh publish would show peers a device that briefly disappeared.
            (Some(handle), false) => {
                backend.mute(&handle, true)?;
                self.publications.set_on(source, false);
                Ok(())
            }
            (None, true) => {
                // Publish already muted. Publishing unmuted and muting after would
                // open a hot-mic window in which remote peers hear or see whatever
                // was already in the capture buffer — for a camera, the last thing
                // the user framed before switching it off.
                let options = match source {
                    CaptureSource::Microphone => PublishOptions::microphone(),
                    CaptureSource::Camera => {
                        video_options(cfg!(feature = "matrixrtc"), PublishOptions::camera)
                    }
                    CaptureSource::ScreenShare => {
                        video_options(cfg!(feature = "matrixrtc"), PublishOptions::screen_share)
                    }
                };
                let handle = backend.publish(options.muted()).await?;
                // Still off: the actor unmutes on the tick after the host's first
                // captured frame, not here. Waiting here would block the command
                // loop on the very frames that would unblock it.
                self.publications.set(source, handle);
                self.capture_seen
                    .lock()
                    .expect("capture seen")
                    .remove(&source);
                Ok(())
            }
            (None, false) => Ok(()),
        }
    }

    /// Unmute a pending publication once the host has actually captured something.
    ///
    /// Checked on the actor's tick rather than awaited inside the command, because
    /// awaiting here would stop the actor reading the very capture frames that
    /// would release it.
    fn settle_pending_publications(&mut self) {
        let ready: Vec<CaptureSource> = {
            let seen = self.capture_seen.lock().expect("capture seen");
            [
                CaptureSource::Microphone,
                CaptureSource::Camera,
                CaptureSource::ScreenShare,
            ]
            .into_iter()
            .filter(|source| seen.contains(source) && self.publications.is_pending(*source))
            .collect()
        };
        for source in ready {
            let Some(handle) = self.publications.for_source(source) else {
                continue;
            };
            let Some(backend) = self.backend.as_ref() else {
                continue;
            };
            match backend.mute(&handle, false) {
                Ok(()) => self.publications.set_on(source, true),
                Err(error) => self.note(error.diagnostic()),
            }
        }
    }

    fn push_capture(&mut self, source: CaptureSource, payload: CapturePayload) {
        let Some(handle) = self.publications.for_source(source) else {
            // Nothing published for this source: the host is pushing frames for a
            // stream that is off. Dropping is correct — the state the UI shows is
            // already "off" — and beats queueing frames nobody consumes.
            return;
        };
        self.capture_seen
            .lock()
            .expect("capture seen")
            .insert(source);
        match payload {
            CapturePayload::Video(frame) => {
                // `capture_video` is synchronous and latest-frame-wins, so this is
                // safe inline: no await, no unbounded buffering.
                let Some(buffer) = crate::media::to_i420_buffer(&frame) else {
                    return;
                };
                let _ = handle.capture_video(matrix_rtc_media::VideoFrame {
                    buffer,
                    rotation: crate::media::to_video_rotation(frame.rotation),
                    timestamp_us: frame.timestamp_us,
                });
            }
            CapturePayload::Audio(frame) => {
                // `capture_audio` applies backpressure, so it is awaited. Doing
                // that inline would stall the whole actor — and with it the roster
                // and the frame pumps — for the length of an SFU write.
                if self.writes.len() >= MAX_PENDING_WRITES {
                    tracing::warn!(
                        "dropping a microphone frame: the previous writes have not drained"
                    );
                    return;
                }
                let converted = crate::media::to_audio_frame(&frame);
                self.writes.push(Task(tokio::task::spawn_local(async move {
                    let _ = handle.capture_audio(converted).await;
                })));
            }
        }
    }

    fn set_lifecycle(&mut self, lifecycle: SessionLifecycle) {
        let previous = std::mem::replace(&mut self.lifecycle, lifecycle);
        if previous.wants_video() == self.lifecycle.wants_video() || self.lifecycle.wants_video() {
            return;
        }
        // Backgrounded, or the screen is off. Ask for no detail on every tile
        // rather than disabling it: this stops the renderer decoding video into a
        // window nobody can see while every stream stays enabled, so the audio
        // never stops.
        if let Some(backend) = self.backend.as_ref() {
            for tile in self.current_tiles() {
                backend.set_constraints(
                    &tile.member_id,
                    tile.video_stream(),
                    RenderHint::HIDDEN.constraints(),
                );
            }
        }
        self.refresh();
    }

    /// Apply one engine event.
    ///
    /// Anything not explicitly handled causes a full re-derive: the roster is the
    /// truth and one read away, so diffing a broadcast stream into UI state is how
    /// a missed event leaves a caller rendered as absent.
    fn apply_event(&mut self, event: matrix_rtc_media::CallEvent) {
        use matrix_rtc_media::CallEvent as E;
        match event {
            E::Reaction {
                member_id, emoji, ..
            } => {
                self.reactions.insert(member_id, (emoji, Instant::now()));
            }
            E::ActiveSpeakers { speakers } => {
                self.levels = speakers
                    .iter()
                    .map(|s| (s.member_id.clone(), s.level))
                    .collect();
                self.active_speakers = speakers
                    .into_iter()
                    .filter(|s| s.level > SPEAKING_THRESHOLD)
                    .map(|s| s.member_id)
                    .collect();
            }
            E::FrameEncryptionState {
                member_id,
                state,
                diagnostic,
            } => {
                if let Some(note) =
                    crate::media::encryption_diagnostic(&member_id, state, &diagnostic)
                {
                    self.note(note);
                }
            }
            E::KeyDiscarded {
                member_id, reason, ..
            } => {
                self.note(crate::media::key_discarded(&member_id, &reason));
            }
            E::UnknownParticipant { identity } => {
                self.note(Diagnostic::warning(
                    DiagnosticKind::Signalling,
                    format!("the transport reported unknown participant {identity}"),
                ));
            }
            _ => {}
        }
    }

    /// Re-derive the whole snapshot and reconcile the pumps with the roster.
    ///
    /// Everything the backend knows is read up front, then the borrow is
    /// released: `reconcile_pumps` mutates the actor, and holding a borrow of
    /// `self.backend` across it is not possible.
    fn refresh(&mut self) {
        self.dirty = false;
        if self.backend.is_none() {
            let mut state = self.state.borrow().clone();
            state.tiles.clear();
            state.members.clear();
            state.local = LocalMediaState::default();
            state.audio_levels.clear();
            state.active_speakers.clear();
            state.reactions.clear();
            state.playback_muted.clear();
            state.playback_volumes.clear();
            self.merge_pending_diagnostics(&mut state);
            let _ = self.state_tx.send_replace(state);
            return;
        }

        let (participants, roster) = {
            let backend = self.backend.as_ref().expect("checked above");
            (backend.participants(), backend.tiles())
        };
        let connection = self.state.borrow().connection;
        let mut state = crate::media::snapshot(
            connection,
            &roster,
            &participants,
            &self.levels,
            &self.active_speakers,
            self.publications.state(),
            std::mem::take(&mut self.diagnostics),
        );
        self.reactions.retain(|id, (_, received)| {
            received.elapsed() < Duration::from_secs(3) && state.member(id).is_some()
        });
        state.reactions = self
            .reactions
            .iter()
            .map(|(id, (emoji, _))| (id.clone(), emoji.clone()))
            .collect();
        state.playback_muted = self
            .playback_muted
            .iter()
            .filter_map(|(user_id, muted)| {
                let member = state
                    .members
                    .iter()
                    .find(|member| &member.user_id == user_id)?;
                Some((member.member_id.clone(), *muted))
            })
            .collect();
        state.playback_volumes = self
            .playback_volumes
            .iter()
            .filter_map(|(user_id, volume)| {
                let member = state
                    .members
                    .iter()
                    .find(|member| &member.user_id == user_id)?;
                Some((member.member_id.clone(), *volume))
            })
            .collect();

        self.reconcile_pumps(&state);
        self.note_stale_tiles(&mut state);

        self.state_tx.send_if_modified(|previous| {
            if *previous == state {
                return false;
            }
            *previous = state;
            true
        });
    }

    /// Publish what has been noted since the last snapshot, into a state that
    /// has no engine behind it.
    ///
    /// The engine path gets them from `snapshot`, which replaces the list. This
    /// one cannot: with no backend, `refresh` re-runs every
    /// [`NO_MEDIA_THRESHOLD`] with nothing new to add, so replacing would erase
    /// a diagnostic before the host had any reason to read it. Merging keeps it,
    /// and the same bound `note` applies stops the list growing across retries.
    fn merge_pending_diagnostics(&mut self, state: &mut CallState) {
        let pending = std::mem::take(&mut self.diagnostics);
        if pending.is_empty() {
            return;
        }
        state.diagnostics.retain(|d| {
            !pending
                .iter()
                .any(|p| p.kind == d.kind && p.member_id == d.member_id)
        });
        state.diagnostics.extend(pending);
        while state.diagnostics.len() > 32 {
            state.diagnostics.remove(0);
        }
    }

    /// Start a pump for every stream that now exists, and stop every pump whose
    /// stream no longer does.
    ///
    /// Keyed by `(member_id, stream kind)`, not by tile, and that is the whole
    /// point: a person with their camera off has a person *tile* with no video,
    /// but their microphone still has to reach the speaker. Iterating tiles would
    /// skip exactly the audio-only participants.
    fn reconcile_pumps(&mut self, state: &CallState) {
        let wanted = crate::backend::wanted_streams(state);
        self.pumps
            .retain(|key, task| wanted.contains(key) && !task.0.is_finished());

        for key in wanted {
            if self.pumps.contains_key(&key) {
                continue;
            }
            if let Some(task) = self.start_pump(&key) {
                tracing::debug!(member = %key.0, kind = ?key.1, "started remote pump");
                self.pumps.insert(key, task);
            }
        }
    }

    /// One task per stream. A screen share and a camera from the same member are
    /// independent, so stopping one does not stop the other.
    fn start_pump(&mut self, key: &(String, MediaStreamKind)) -> Option<Task> {
        let backend = self.backend.as_ref()?;
        let track = backend.remote_track(&key.0, key.1)?;
        let mixer = self.mixer.clone();
        let redraw = self.redraw.clone();
        let slots = self.slots.clone();
        let (member_id, kind) = (key.0.clone(), key.1);

        Some(Task(tokio::task::spawn_local(async move {
            match kind {
                MediaStreamKind::Microphone => pump_audio(track, member_id, mixer).await,
                kind if crate::backend::is_video(kind) => {
                    let tile = TileId::new(
                        member_id,
                        if kind == MediaStreamKind::ScreenShare {
                            crate::state::TileKind::ScreenShare
                        } else {
                            crate::state::TileKind::Person
                        },
                    );
                    // Allocate the slot before awaiting the stream: the renderer
                    // may be polling it this very frame.
                    let slot = crate::backend::slot_for(&slots, &tile).await;
                    pump_video(track, slot, redraw).await;
                }
                // Screen-share audio and data are not ours to render. A member
                // publishing only those is reachable but silent to us, which is
                // what `reachable` reports.
                _ => {}
            }
        })))
    }

    /// Report a tile that is on screen but has no pixels. This is the most common
    /// MatrixRTC failure in the field: connected, roster correct, nothing
    /// decoding.
    fn note_stale_tiles(&mut self, state: &mut CallState) {
        let Ok(slots) = self.slots.try_lock() else {
            // The handle is mid-allocation. Check again next pass rather than
            // blocking the actor.
            return;
        };
        let stale: Vec<String> = state
            .tiles
            .iter()
            .filter(|tile| tile.has_video && !tile.is_local)
            .filter(|tile| {
                slots
                    .get(&tile.id)
                    .is_some_and(|slot| slot.is_stale(NO_MEDIA_THRESHOLD))
            })
            .map(|tile| tile.id.member_id.clone())
            .collect();
        drop(slots);
        for member_id in stale {
            state.diagnostics.push(
                Diagnostic::warning(
                    DiagnosticKind::NoMedia,
                    format!("{member_id} is publishing but no frames have arrived"),
                )
                .for_member(member_id),
            );
        }
    }

    fn drop_backend(&mut self) {
        self.backend = None;
        self.publications = Publications::default();
        self.pumps.clear();
        self.writes.clear();
        self.events = None;
        self.tiles = None;
        self.status = None;
        self.levels.clear();
        self.active_speakers.clear();
        self.reactions.clear();
        self.capture_seen.lock().expect("capture seen").clear();
        self.pending_video.lock().expect("pending video").clear();
        self.playback_muted.clear();
        self.playback_volumes.clear();
    }

    fn after(&mut self, result: &Result<(), CallError>) {
        if let Err(error) = result {
            self.note(error.diagnostic());
        }
        self.refresh();
    }

    fn current_tiles(&self) -> Vec<TileId> {
        self.state
            .borrow()
            .tiles
            .iter()
            .map(|t| t.id.clone())
            .collect()
    }

    fn set_connection(&mut self, connection: ConnectionState) {
        self.last_stale_check = Instant::now();
        let mut state = self.state.borrow().clone();
        if state.connection == connection {
            return;
        }
        state.connection = connection;
        let _ = self.state_tx.send_replace(state);
    }

    fn note(&mut self, diagnostic: Diagnostic) {
        // Deduplicate and bound: a per-tick "no media" note would otherwise grow
        // without limit over a long call.
        self.diagnostics
            .retain(|d| !(d.kind == diagnostic.kind && d.member_id == diagnostic.member_id));
        self.diagnostics.push(diagnostic);
        if self.diagnostics.len() > 32 {
            self.diagnostics.remove(0);
        }
    }
}

/// Video capture dimensions for the `matrixrtc` build. Without the transport the
/// numbers are never used — nothing publishes — but they must be real values so
/// the options type-check and a `fake` build's assertions stay meaningful.
#[cfg(feature = "matrixrtc")]
fn video_options(
    _: bool,
    build: fn(matrix_rtc_media::VideoSourceConfig) -> PublishOptions,
) -> PublishOptions {
    build(matrix_rtc_media::VideoSourceConfig {
        width: crate::matrixrtc::CAMERA_WIDTH,
        height: crate::matrixrtc::CAMERA_HEIGHT,
    })
}

#[cfg(not(feature = "matrixrtc"))]
fn video_options(
    _matrixrtc: bool,
    build: fn(matrix_rtc_media::VideoSourceConfig) -> PublishOptions,
) -> PublishOptions {
    build(matrix_rtc_media::VideoSourceConfig {
        width: 1280,
        height: 720,
    })
}

/// One remote microphone stream into the mixer, until it stops.
async fn pump_audio(
    track: Arc<dyn matrix_rtc_media::RemoteTrackHandle>,
    member_id: String,
    mixer: Arc<Mutex<AudioMixer>>,
) {
    let Some(mut frames) = track.audio_frames() else {
        tracing::warn!(%member_id, "remote microphone track exposes no audio frames");
        return;
    };
    while let Some(frame) = frames.next().await {
        let converted = crate::media::from_audio_frame(frame);
        // The actor's tick mixes and writes; pushing here only queues, so a
        // slow sink never stalls this transport task.
        mixer.lock().await.push(&member_id, &converted);
    }
    mixer.lock().await.forget(&member_id);
}

type Redraw = std::rc::Rc<std::cell::RefCell<Option<Arc<dyn Fn() + Send + Sync>>>>;

/// One remote video stream into one tile's slot, until it stops.
async fn pump_video(
    track: Arc<dyn matrix_rtc_media::RemoteTrackHandle>,
    slot: FrameSlot,
    redraw: Redraw,
) {
    let Some(mut frames) = track.video_frames() else {
        tracing::warn!("remote video track exposes no video frames");
        return;
    };
    while let Some(frame) = frames.next().await {
        let converted = crate::media::video_frame(frame.buffer, frame.rotation, frame.timestamp_us);
        if let Err(error) = converted.validate() {
            tracing::warn!(%error, "dropping a malformed remote frame");
            continue;
        }
        slot.publish(converted);
        if let Some(redraw) = redraw.borrow().as_ref() {
            redraw();
        }
    }
}

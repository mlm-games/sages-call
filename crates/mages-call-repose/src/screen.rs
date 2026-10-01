//! The call screen: a ranked grid of tiles, a spotlight, and the controls.
//!
//! Two rules the layout obeys, and both come from the engine rather than from
//! taste:
//!
//! * **The order is the engine's.** `CallState::tiles` is already ranked — hero,
//!   then raised hand, then speaking, then has-video, then join time, damped so
//!   tiles do not flicker. Rendering it in order is correct; re-sorting by
//!   speaking here would undo the damping.
//! * **Every visible tile reports its size back.** A layout that never tells the
//!   engine how big a tile is leaves it guessing, which means full-resolution
//!   video into a 180-pixel thumbnail.

use std::rc::Rc;
use std::sync::{Arc, Mutex};

use mages_call::state::Severity;
use mages_call::{
    CallHandle, CallState, ConnectionState, Diagnostic, DiagnosticKind, Tile, TileId, TileKind,
};
use repose_core::prelude::*;
use repose_core::{Color, Modifier, View};
use repose_material::material3::{Button, ButtonConfig};
use repose_ui::*;

use crate::video_tile::{payload, placeholder_colour, Report};

/// The call screen. Recomposes whenever the call's state changes.
///
/// Repose's signals are `Rc<RefCell<…>>` — single-threaded by construction — and
/// the call's state arrives on a `tokio::sync::watch` channel owned by a
/// dedicated actor thread. So the bridge is: a `Mutex` the actor thread writes and
/// the renderer reads, plus `request_frame()` to say so. Reading the mutex inside
/// the root closure is what makes every recomposition see fresh state; a signal
/// here would need the actor thread to touch Repose types across threads, which it
/// cannot and must not.
pub fn call_screen(handle: CallHandle) -> View {
    let seed = handle.clone();
    // `remember` is keyed by composition position and hands back an `Rc`, so the
    // cell is cloned out rather than stored: the bridge thread needs the `Arc` and
    // this function needs the value.
    let shared: Arc<Mutex<CallState>> = (*remember(move || {
        let cell = Arc::new(Mutex::new(seed.state()));
        spawn_bridge(seed.clone(), cell.clone());
        cell
    }))
    .clone();

    // Ask the actor for a repaint whenever new pixels land. The closure only calls
    // `request_frame`, which is thread-safe, so it can cross from the actor's
    // thread without touching a Repose value.
    handle.set_redraw(Arc::new(|| request_frame()));

    let state = shared.lock().expect("call state").clone();
    screen_for(handle, state)
}

/// Copy `watch` changes into the shared cell and ask for a repaint.
fn spawn_bridge(handle: CallHandle, shared: Arc<Mutex<CallState>>) {
    let mut receiver = handle.subscribe();
    std::thread::Builder::new()
        .name("mages-call-ui".into())
        .spawn(move || loop {
            // `has_changed` is the blocking form of `changed().await`; this thread
            // has nothing else to do, and the actor only writes on real changes.
            match receiver.has_changed() {
                Ok(true) => {
                    let next = receiver.borrow_and_update().clone();
                    *shared.lock().expect("call state") = next;
                    request_frame();
                }
                Ok(false) => std::thread::sleep(std::time::Duration::from_millis(20)),
                // The channel closed: the actor is gone, so stop polling rather
                // than spinning forever on a dead receiver.
                Err(_) => return,
            }
        })
        .expect("spawn the mages-call state bridge");
}

fn screen_for(handle: CallHandle, state: CallState) -> View {
    Column(Modifier::new().fill_max_size().gap(Dp(8.0)).padding(Dp(8.0))).child((
        status_banner(&state),
        tiles_area(handle.clone(), &state),
        diagnostics(&state),
        controls(handle, &state),
    ))
}

fn status_banner(state: &CallState) -> View {
    let (message, colour) = match state.connection {
        ConnectionState::OpeningSlot => ("Starting the call…", Color::from_rgb(200, 200, 200)),
        ConnectionState::Joining => ("Joining…", Color::from_rgb(200, 200, 200)),
        ConnectionState::Connected => return Spacer(),
        ConnectionState::Reconnecting => ("Reconnecting…", Color::from_rgb(230, 180, 80)),
        ConnectionState::Failed => ("Call failed", Color::from_rgb(240, 110, 110)),
        ConnectionState::Ended => ("Call ended", Color::from_rgb(180, 180, 180)),
        ConnectionState::Idle => return Spacer(),
    };
    Text(message)
        .size(Sp(14.0))
        .color(colour)
        .modifier(Modifier::new().padding(Dp(4.0)))
}

/// The spotlight is rank 0; everything else is the grid.
fn tiles_area(handle: CallHandle, state: &CallState) -> View {
    if state.tiles.is_empty() {
        return Center(Modifier::new().fill_max_size()).child(Text("Waiting for others…"));
    }

    let hero = state.tiles[0].clone();
    let rest = state.tiles[1..].to_vec();

    Row(Modifier::new().fill_max_size().gap(Dp(8.0))).child((
        spotlight(handle.clone(), &hero, state),
        grid(handle, &rest, state),
    ))
}

/// Rank 0, full size.
fn spotlight(handle: CallHandle, tile: &Tile, state: &CallState) -> View {
    Column(Modifier::new().weight(2.0).gap(Dp(4.0))).child((
        video_tile(handle, tile, state, false)
            .modifier(Modifier::new().fill_max_size().clip_rounded(Dp(12.0))),
        caption(tile),
    ))
}

fn grid(handle: CallHandle, tiles: &[Tile], state: &CallState) -> View {
    if tiles.is_empty() {
        return Spacer();
    }
    // A near-square grid: a 4-tile row on a wide screen is fine, a 12-tile row is
    // not, and nobody wants to see a tile shrink below legibility.
    let columns = (tiles.len() as f64).sqrt().ceil().max(1.0) as usize;
    Grid(columns, Modifier::new().weight(3.0).fill_max_size(), {
        let mut cells: Vec<View> = Vec::with_capacity(tiles.len());
        for tile in tiles {
            cells.push(tile_cell(handle.clone(), tile, state));
        }
        cells
    }, Dp(6.0), Dp(6.0))
}

fn tile_cell(handle: CallHandle, tile: &Tile, state: &CallState) -> View {
    Column(Modifier::new().fill_max_size().gap(Dp(2.0))).child((
        video_tile(handle, tile, state, false)
            .modifier(Modifier::new().fill_max_size().clip_rounded(Dp(8.0))),
        caption(tile),
    ))
}

/// The leaf that draws pixels. Repose's documented seam: a
/// `repose_render_wgpu::Callback` payload inside an `Embedded` view.
///
/// The tile reports its own painted size to the media engine from inside the
/// callback's `paint`, not from `on_size_changed`. `paint` receives the painted
/// rect in **physical** pixels, which is what the engine's simulcast and pause
/// logic wants; `on_size_changed` reports dp and would need a DPI scale that is
/// only known at paint time.
fn video_tile(handle: CallHandle, tile: &Tile, state: &CallState, low_bandwidth: bool) -> View {
    let slot = tile_slot(handle.clone(), tile.id.clone());
    let speaking = state
        .active_speakers
        .iter()
        .any(|member| *member == tile.id.member_id);
    let accent = if speaking {
        Color::from_rgb(90, 200, 120)
    } else if tile.speaking {
        Color::from_rgb(120, 180, 220)
    } else {
        placeholder_colour(&tile.id.member_id)
    };

    Embedded(
        Modifier::new()
            .fill_max_size()
            // The placeholder shows through the tile's background until pixels
            // arrive, so a member whose camera is still connecting reads as
            // present rather than as a hole in the grid.
            .background(accent)
            .border(
                if speaking { Dp(3.0) } else { Dp(0.0) },
                Color::from_rgb(90, 200, 120),
                Dp(12.0),
            ),
        payload(
            (*slot).clone(),
            &tile.id.member_id,
            Report::new(handle, tile.id.clone(), low_bandwidth),
        ),
    )
    .with_children(vec![])
}

/// One slot per tile, allocated on first composition and reused after.
///
/// `remember` keys by composition position, so the slot survives recomposition and
/// the tile's pixels are not thrown away and re-fetched every frame.
fn tile_slot(handle: CallHandle, tile: TileId) -> Rc<mages_call::FrameSlot> {
    remember(move || {
        let handle = handle.clone();
        let tile = tile.clone();
        // `remember` already returns an `Rc`, so the slot is handed back as it
        // is rather than wrapped again.
        block_on(async move { handle.video_for(tile).await }).slot
    })
}

fn caption(tile: &Tile) -> View {
    let mute = if tile.microphone_muted { " (muted)" } else { "" };
    let label = format!("{}{mute}", display_name(tile));
    Row(Modifier::new().gap(Dp(6.0)).padding(Dp(2.0))).child(
        Text(label)
            .size(Sp(12.0))
            .color(Color::from_rgb(230, 230, 230))
            .single_line(),
    )
}

fn display_name(tile: &Tile) -> String {
    // A membership is a `(user, device)` join, so a user with two devices in the
    // call is two tiles with the same name. Show the device so the tiles are
    // tellable apart.
    match tile.device_id.as_deref() {
        Some(device) if tile.user_id.is_empty() => device.to_owned(),
        Some(device) => format!("{} · {device}", short_user(&tile.user_id)),
        None => short_user(&tile.user_id),
    }
}

fn short_user(user_id: &str) -> String {
    user_id
        .strip_prefix('@')
        .and_then(|rest| rest.split_once(':'))
        .map(|(local, _)| local.to_owned())
        .unwrap_or_else(|| user_id.to_owned())
}

fn diagnostics(state: &CallState) -> View {
    if state.diagnostics.is_empty() {
        return Spacer();
    }
    Column(Modifier::new().gap(Dp(2.0))).child(
        state
            .diagnostics
            .iter()
            .take(4)
            .map(|diagnostic| diagnostic_row(diagnostic))
            .collect::<Vec<_>>(),
    )
}

fn diagnostic_row(diagnostic: &Diagnostic) -> View {
    let colour = match diagnostic.severity {
        Severity::Warning => Color::from_rgb(230, 180, 80),
        Severity::Error => Color::from_rgb(240, 110, 110),
        Severity::Fatal => Color::from_rgb(255, 80, 80),
    };
    Row(Modifier::new().gap(Dp(6.0)).padding(Dp(4.0))).child(
        Text(format!(
            "{}: {}",
            label_of(diagnostic.kind),
            diagnostic.message
        ))
        .size(Sp(12.0))
        .color(colour),
    )
}

fn label_of(kind: DiagnosticKind) -> &'static str {
    match kind {
        DiagnosticKind::TransportUnavailable => "No MatrixRTC transport",
        DiagnosticKind::AuthServiceUnreachable => "Authorisation service",
        DiagnosticKind::SfuUnreachable => "SFU",
        DiagnosticKind::Signalling => "Signalling",
        DiagnosticKind::Encryption => "Encryption",
        DiagnosticKind::NoMedia => "No media",
        DiagnosticKind::PermissionDenied => "Permission",
        DiagnosticKind::MediaDevice => "Device",
        DiagnosticKind::NetworkLost => "Network",
        DiagnosticKind::Internal => "Internal",
    }
}

fn controls(handle: CallHandle, state: &CallState) -> View {
    let local = &state.local;
    Row(Modifier::new().gap(Dp(8.0)).padding(Dp(4.0))).child((
        toggle(
            handle.clone(),
            local.microphone_enabled,
            "Mute",
            "Unmute",
            CallAction::Microphone,
        ),
        toggle(
            handle.clone(),
            local.camera_enabled,
            "Camera off",
            "Camera on",
            CallAction::Camera,
        ),
        toggle(
            handle.clone(),
            local.screen_share_enabled,
            "Stop sharing",
            "Share screen",
            CallAction::ScreenShare,
        ),
        leave(handle),
    ))
}

#[derive(Clone, Copy)]
enum CallAction {
    Microphone,
    Camera,
    ScreenShare,
}

fn toggle(
    handle: CallHandle,
    enabled: bool,
    on_label: &'static str,
    off_label: &'static str,
    action: CallAction,
) -> View {
    // The label says what the button *does*, and the enabled flag is the current
    // state: `enabled` means "the source is on", so the button offers to turn it
    // off.
    let label = if enabled { on_label } else { off_label };
    let command = Command {
        action,
        next: !enabled,
    };
    Button(
        Modifier::new().padding(Dp(6.0)),
        {
            let handle = handle.clone();
            move || {
                // Fire-and-forget: the state channel reports the result, and
                // blocking a UI callback on an SFU round trip would freeze the
                // button.
                let handle = handle.clone();
                spawn_detached(async move {
                    let result = match command.action {
                        CallAction::Microphone => {
                            handle.set_microphone_enabled(command.next).await
                        }
                        CallAction::Camera => handle.set_camera_enabled(command.next).await,
                        CallAction::ScreenShare => {
                            handle.set_screen_share_enabled(command.next).await
                        }
                    };
                    if let Err(error) = result {
                        tracing::warn!("call control failed: {error}");
                    }
                });
            }
        },
        ButtonConfig::default(),
        || Text(label).size(Sp(13.0)),
    )
}

fn leave(handle: CallHandle) -> View {
    Button(
        Modifier::new().padding(Dp(6.0)),
        move || {
            let handle = handle.clone();
            spawn_detached(async move {
                if let Err(error) = handle.leave().await {
                    tracing::warn!("leave failed: {error}");
                }
            });
        },
        ButtonConfig::default(),
        || Text("Leave").size(Sp(13.0)),
    )
}

#[derive(Clone, Copy)]
struct Command {
    action: CallAction,
    next: bool,
}

/// Block on the handle's `video_for` from a composition thread.
///
/// The actor runs on its own thread and answers over a channel, so this is a
/// thread hand-off on a path that is only taken once per tile, during first
/// composition — not per frame.
fn block_on<F: std::future::Future>(future: F) -> F::Output {
    SLOT_RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_current_thread()
                .build()
                .expect("a runtime for slot fetches")
        })
        .block_on(future)
}

static SLOT_RUNTIME: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();

/// Run a detached task on Mages' runtime. Used for call controls, which must not
/// block a UI callback.
fn spawn_detached<F: std::future::Future<Output = ()> + Send + 'static>(future: F) {
    static RT: std::sync::OnceLock<tokio::runtime::Handle> = std::sync::OnceLock::new();
    let handle = RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("a runtime for call controls")
            .handle()
            .clone()
    });
    handle.spawn(future);
}

/// Which tile kinds a call can render. Exposed so a host can pre-size.
pub fn tile_kinds() -> [TileKind; 2] {
    TileKind::ALL
}

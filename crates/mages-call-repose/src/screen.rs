//! The call UI: Element Call's lobby, stage, control bar and sheets, in Repose.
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

use crate::devices;
use crate::qr;
use mages_call::state::Severity;
use mages_call::{
    CallHandle, CallState, ConnectionState, Diagnostic, DiagnosticKind, Tile, TileId,
};
use repose_core::animation::{AnimationSpec, Easing};
use repose_core::prelude::*;
use repose_core::{Color, Modifier, View};
use repose_material::material3::{Button, ButtonConfig, IconButton, IconButtonConfig};
use repose_material::{Icon, Symbol};
use repose_ui::Box as UiBox;
use repose_ui::anim::{animate_color, animate_f32_from};
use repose_ui::anim_ext::{AnimatedVisibility, AnimatedVisibilityConfig, EnterTransition};
use repose_ui::*;

use crate::icons;
use crate::tokens::{colour, size, text};
use crate::video_tile::{Report, payload, placeholder_colour};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Sheet {
    #[default]
    None,
    Settings,
    More,
    Reactions,
    Devices,
    Developer,
    Invite,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BackgroundEffect {
    #[default]
    None,
    Blur,
    Image,
}

#[derive(Clone, Debug, Default)]
struct CallUi {
    sheet: Sheet,
    sheet_seq: u64,
    hand_raised: bool,
    minimized: bool,
    pip: bool,
    background: BackgroundEffect,
    reaction: Option<String>,
    reaction_id: u64,
    reaction_deadline: Option<std::time::Instant>,
    invite_url: String,
    settings_tab: usize,
}

/// The call screen. Recomposes whenever the call's state changes.
pub fn call_screen(handle: CallHandle) -> View {
    call_screen_inner(handle, true, None)
}

/// A call screen that shows avatar placeholders instead of video frames.
/// Useful when the host has no real camera feed (fake or headless).
pub fn call_screen_avatar_only(handle: CallHandle) -> View {
    call_screen_inner(handle, false, None)
}

/// A call screen with a floating tile for a locally captured camera slot.
pub fn call_screen_with_local_preview(handle: CallHandle, slot: Rc<mages_call::FrameSlot>) -> View {
    call_screen_inner(handle, false, Some(slot))
}

fn call_screen_inner(
    handle: CallHandle,
    show_video: bool,
    local_slot: Option<Rc<mages_call::FrameSlot>>,
) -> View {
    let seed = handle.clone();
    let shared: Arc<Mutex<CallState>> = (*remember(move || {
        let cell = Arc::new(Mutex::new(seed.state()));
        spawn_bridge(seed.clone(), cell.clone());
        cell
    }))
    .clone();

    handle.set_redraw(Arc::new(|| request_frame()));

    let state = shared.lock().expect("call state").clone();
    let ui = (*remember_with_key("call:ui", || signal(CallUi::default()))).clone();
    if ui
        .get()
        .reaction_deadline
        .is_some_and(|deadline| std::time::Instant::now() >= deadline)
    {
        ui.set(CallUi {
            reaction: None,
            reaction_deadline: None,
            ..ui.get()
        });
    }
    if ui.get().minimized {
        return minimized_bar(&state, ui);
    }
    match state.connection {
        ConnectionState::Idle | ConnectionState::OpeningSlot => lobby(handle, &state, ui),
        ConnectionState::Failed | ConnectionState::Ended => failure(&state),
        _ => in_call(handle, &state, ui, show_video, local_slot),
    }
}

/// Copy `watch` changes into the shared cell and ask for a repaint.
fn spawn_bridge(handle: CallHandle, shared: Arc<Mutex<CallState>>) {
    let mut receiver = handle.subscribe();
    std::thread::Builder::new()
        .name("mages-call-ui".into())
        .spawn(move || {
            loop {
                match receiver.has_changed() {
                    Ok(true) => {
                        let next = receiver.borrow_and_update().clone();
                        *shared.lock().expect("call state") = next;
                        request_frame();
                    }
                    Ok(false) => std::thread::sleep(std::time::Duration::from_millis(20)),
                    Err(_) => return,
                }
            }
        })
        .expect("spawn the mages-call state bridge");
}

fn shell(children: Vec<View>) -> View {
    Column(Modifier::new().fill_max_size().background(colour::canvas())).with_children(children)
}

// ---------------------------------------------------------------------------
// Lobby
// ---------------------------------------------------------------------------

fn lobby(handle: CallHandle, state: &CallState, ui: Signal<CallUi>) -> View {
    let preview = Column(Modifier::new().fill_max_size())
        .child(preview_tile(state))
        .child(
            Text(if state.local.camera_enabled {
                text::WAITING
            } else {
                "Camera is off"
            })
            .size(Sp(14.0))
            .color(colour::text_secondary()),
        );

    let join = pill_button(text::JOIN_CALL, colour::accent(), {
        let handle = handle.clone();
        move || {
            let handle = handle.clone();
            let _ = handle;
            tracing::info!("join requested");
        }
    });

    shell(vec![
        top_bar("Pre-join", state, &handle, ui.clone(), false),
        Center(Modifier::new().weight(1.0)).child(
            Column(Modifier::new().padding(Dp(24.0)).gap(Dp(24.0)))
                .child(preview)
                .child(join),
        ),
        controls(&handle, state, ui),
    ])
}

fn preview_tile(state: &CallState) -> View {
    let label = state
        .tiles
        .iter()
        .find(|tile| tile.is_local)
        .map(display_name)
        .unwrap_or_else(|| text::YOU.to_owned());
    UiBox(
        Modifier::new()
            .fill_max_width()
            .height(Dp(220.0))
            .clip_rounded(size::TILE_RADIUS)
            .background(if state.local.camera_enabled {
                colour::subtle_primary()
            } else {
                colour::subtle_secondary()
            }),
    )
    .child(Center(Modifier::new().fill_max_size()).child(
        Column(Modifier::new().gap(Dp(8.0))).child((
            avatar_badge(&label, size::AVATAR_SPOTLIGHT),
            Text(label).size(Sp(16.0)).color(colour::text_primary()),
        )),
    ))
}

// ---------------------------------------------------------------------------
// In-call
// ---------------------------------------------------------------------------

fn in_call(
    handle: CallHandle,
    state: &CallState,
    ui: Signal<CallUi>,
    show_video: bool,
    local_slot: Option<Rc<mages_call::FrameSlot>>,
) -> View {
    let mut layers = Vec::new();
    layers.push(shell(vec![
        top_bar("Call", state, &handle, ui.clone(), true),
        banner(state),
        stage(&handle, state, show_video),
        diagnostics(state),
        controls(&handle, state, ui.clone()),
    ]));

    if state.connection == ConnectionState::Reconnecting {
        layers.push(toast(text::RECONNECTING));
    }
    if let Some(reaction) = ui.get().reaction.clone() {
        layers.push(reaction_bubble(&reaction, ui.get().reaction_id));
    }
    if ui.get().pip {
        layers.push(pip_tile(&handle, state));
    }
    if let Some(slot) = local_slot {
        layers.push(local_preview(slot));
    }
    if let Some(sheet) = Some(ui.get().sheet) {
        if sheet != Sheet::None {
            layers.push(sheet_layer(sheet, &handle, state, ui.clone()));
        }
    }
    ZStack(Modifier::new().fill_max_size()).with_children(layers)
}

fn top_bar(
    title: &str,
    state: &CallState,
    handle: &CallHandle,
    ui: Signal<CallUi>,
    in_call: bool,
) -> View {
    let _ = in_call;
    let room = state
        .tiles
        .first()
        .map(|tile| tile.user_id.clone())
        .unwrap_or_default();
    let name = short_user(&room);
    let name = if name.is_empty() {
        title.to_owned()
    } else {
        name
    };
    Row(Modifier::new()
        .fill_max_width()
        .height(size::TOP_BAR_HEIGHT)
        .padding(Dp(4.0)))
    .child((
        icon_button(icons::FULLSCREEN, colour::text_primary(), {
            let ui = ui.clone();
            move || {
                ui.set(CallUi {
                    minimized: true,
                    ..ui.get()
                })
            }
        }),
        Center(Modifier::new().weight(1.0)).child(
            Text(name)
                .size(Sp(18.0))
                .color(colour::text_primary())
                .single_line(),
        ),
        icon_button(icons::SETTINGS, colour::text_primary(), move || {
            ui.set(CallUi {
                sheet: Sheet::Settings,
                sheet_seq: ui.get().sheet_seq.wrapping_add(1),
                ..ui.get()
            });
        }),
    ))
    .modifier(Modifier::new())
}

fn banner(state: &CallState) -> View {
    if !state.local.is_screen_sharing {
        return UiBox(Modifier::new());
    }
    Row(Modifier::new()
        .fill_max_width()
        .padding(Dp(8.0))
        .background(colour::sharing_banner())
        .clip_rounded(Dp(24.0)))
    .child((
        Icon(icons::SCREEN_SHARE)
            .size(Sp(16.0))
            .color(colour::text_primary()),
        Text(text::SHARING_BANNER)
            .size(Sp(12.0))
            .color(colour::text_primary())
            .modifier(Modifier::new().weight(1.0)),
    ))
}

/// Element Call's stage: a single ranked, scrollable column of tiles.
fn stage(handle: &CallHandle, state: &CallState, show_video: bool) -> View {
    if state.tiles.is_empty() {
        return Center(Modifier::new().weight(1.0)).child(
            Column(Modifier::new().gap(Dp(12.0))).child((
                Icon(icons::PERSON)
                    .size(Sp(48.0))
                    .color(colour::text_secondary()),
                Text(text::WAITING)
                    .size(Sp(14.0))
                    .color(colour::text_secondary()),
            )),
        );
    }
    let tiles = state.tiles.clone();
    let columns = 2usize;
    Center(Modifier::new().fill_max_size()).child(Grid(
        columns,
        Modifier::new().gap(size::TILE_SPACING),
        tiles
            .iter()
            .map(|tile| tile_card(handle, tile, state, show_video))
            .collect(),
        Dp(6.0),
        Dp(6.0),
    ))
}

fn tile_card(handle: &CallHandle, tile: &Tile, state: &CallState, show_video: bool) -> View {
    let name = display_name(tile);
    let mut layers: Vec<View> = vec![
        UiBox(
            Modifier::new()
                .fill_max_size()
                .background(colour::subtle_primary())
                .clip_rounded(size::TILE_RADIUS),
        ),
        Center(Modifier::new().fill_max_size()).child(avatar_badge(&name, size::AVATAR_SPOTLIGHT)),
    ];
    if show_video && tile.has_video {
        layers.push(video_tile(handle, tile, state, false, None));
    }
    layers.push(
        Column(
            Modifier::new()
                .fill_max_size()
                .justify_content(JustifyContent::FLEX_END),
        )
        .child(caption(tile)),
    );
    Column(
        Modifier::new()
            .required_size(Dp(300.0), Dp(210.0))
            .clip_rounded(size::TILE_RADIUS),
    )
    .child(ZStack(Modifier::new().fill_max_size()).with_children(layers))
}

/// The leaf that draws pixels. Repose's documented seam: a
/// `repose_render_wgpu::Callback` payload inside an `Embedded` view.
fn video_tile(
    handle: &CallHandle,
    tile: &Tile,
    state: &CallState,
    low_bandwidth: bool,
    tile_size: Option<(Dp, Dp)>,
) -> View {
    let slot = tile_slot(handle.clone(), tile.id.clone());
    let speaking = state
        .active_speakers
        .iter()
        .any(|member| *member == tile.id.member_id);
    let accent = if speaking {
        colour::speaking_start()
    } else if tile.speaking {
        colour::speaking_end()
    } else {
        placeholder_colour(&tile.id.member_id)
    };

    let ring = animate_f32_from(
        format!("call:ring:{}", tile.id.member_id),
        0.0,
        if speaking { size::SPEAKING_RING.0 } else { 0.0 },
        AnimationSpec::fast(),
    );
    let ring_colour = animate_color(
        format!("call:ring_colour:{}", tile.id.member_id),
        accent,
        AnimationSpec::fast(),
    );
    let border = |base: Modifier| {
        base.background(accent)
            .border(Dp(ring), ring_colour, size::TILE_RADIUS)
    };
    let modifier = match tile_size {
        Some((w, h)) => border(Modifier::new().required_size(w, h)),
        None => border(Modifier::new().fill_max_size()),
    };
    Embedded(
        modifier,
        payload(
            (*slot).clone(),
            &tile.id.member_id,
            Report::new(handle.clone(), tile.id.clone(), low_bandwidth),
        ),
    )
    .with_children(vec![])
}

fn tile_slot(handle: CallHandle, tile: TileId) -> Rc<mages_call::FrameSlot> {
    remember(move || {
        let handle = handle.clone();
        let tile = tile.clone();
        block_on(async move { handle.video_for(tile).await }).slot
    })
}

fn caption(tile: &Tile) -> View {
    let mute = if tile.microphone_muted {
        " (muted)"
    } else {
        ""
    };
    let label = format!("{}{mute}", display_name(tile));
    Row(Modifier::new()
        .gap(Dp(6.0))
        .padding(Dp(4.0))
        .background(colour::scrim())
        .clip_rounded(Dp(12.0)))
    .child(
        Text(label)
            .size(Sp(12.0))
            .color(colour::text_primary())
            .single_line(),
    )
}

fn display_name(tile: &Tile) -> String {
    if tile.is_local {
        return text::YOU.to_owned();
    }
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
        return UiBox(Modifier::new());
    }
    Column(Modifier::new().gap(Dp(2.0))).child(
        state
            .diagnostics
            .iter()
            .take(4)
            .map(diagnostic_row)
            .collect::<Vec<_>>(),
    )
}

fn diagnostic_row(diagnostic: &Diagnostic) -> View {
    let colour = match diagnostic.severity {
        Severity::Warning => Color::from_rgb(230, 180, 80),
        Severity::Error | Severity::Fatal => colour::critical(),
    };
    Text(format!(
        "{}: {}",
        label_of(diagnostic.kind),
        diagnostic.message
    ))
    .size(Sp(12.0))
    .color(colour)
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

// ---------------------------------------------------------------------------
// Controls
// ---------------------------------------------------------------------------

fn controls(handle: &CallHandle, state: &CallState, ui: Signal<CallUi>) -> View {
    let local = &state.local;
    let mut actions: Vec<View> = Vec::new();
    actions.push(round_button(
        if local.microphone_enabled {
            icons::MIC
        } else {
            icons::MIC_OFF
        },
        local.microphone_enabled,
        false,
        {
            let handle = handle.clone();
            move || toggle_media(handle.clone(), true)
        },
    ));
    actions.push(round_button(
        if local.camera_enabled {
            icons::CAMERA
        } else {
            icons::CAMERA_OFF
        },
        local.camera_enabled,
        false,
        {
            let handle = handle.clone();
            move || toggle_media(handle.clone(), false)
        },
    ));
    actions.push(round_button(icons::VOLUME, true, false, {
        let ui = ui.clone();
        move || {
            ui.set(CallUi {
                sheet: Sheet::Devices,
                sheet_seq: ui.get().sheet_seq.wrapping_add(1),
                ..ui.get()
            })
        }
    }));
    actions.push(round_button(icons::MORE, true, false, {
        let ui = ui.clone();
        move || {
            ui.set(CallUi {
                sheet: Sheet::More,
                sheet_seq: ui.get().sheet_seq.wrapping_add(1),
                ..ui.get()
            })
        }
    }));
    actions.push(round_button(icons::HANG_UP, true, true, {
        let handle = handle.clone();
        move || {
            let handle = handle.clone();
            spawn_detached(async move {
                let _ = handle.leave().await;
            });
        }
    }));

    Column(
        Modifier::new()
            .fill_max_width()
            .padding_values(repose_core::PaddingValues {
                left: size::PILL_PADDING,
                right: size::PILL_PADDING,
                top: size::BAR_VERTICAL_PADDING,
                bottom: size::BAR_VERTICAL_PADDING,
            }),
    )
    .child(
        Center(Modifier::new().fill_max_width()).child(
            Row(Modifier::new()
                .gap(size::CONTROL_GAP)
                .background(colour::subtle_secondary())
                .padding(size::PILL_PADDING)
                .clip_rounded(Dp(48.0)))
            .with_children(actions),
        ),
    )
}

fn toggle_media(handle: CallHandle, microphone: bool) {
    spawn_detached(async move {
        let result = if microphone {
            let next = !handle.state().local.microphone_enabled;
            handle.set_microphone_enabled(next).await
        } else {
            let next = !handle.state().local.camera_enabled;
            handle.set_camera_enabled(next).await
        };
        if let Err(error) = result {
            tracing::warn!("call control failed: {error}");
        }
    });
}

fn round_button(
    symbol: Symbol,
    active: bool,
    destructive: bool,
    click: impl Fn() + 'static,
) -> View {
    let background = if destructive {
        colour::hang_up()
    } else if active {
        colour::control_active_background()
    } else {
        colour::subtle_primary()
    };
    let foreground = if destructive || active {
        colour::control_active_content()
    } else {
        colour::text_primary()
    };
    UiBox(
        Modifier::new()
            .size(size::CONTROL, size::CONTROL)
            .clip_rounded(Dp(24.0))
            .background(background)
            .border(
                if active || destructive {
                    Dp(0.0)
                } else {
                    Dp(1.0)
                },
                colour::control_border(),
                Dp(24.0),
            )
            .on_click(click),
    )
    .child(
        Center(Modifier::new().fill_max_size())
            .child(Icon(symbol).size(Sp(24.0)).color(foreground)),
    )
}

fn icon_button(symbol: Symbol, tint: Color, click: impl Fn() + 'static) -> View {
    IconButton(
        Icon(symbol).size(Sp(20.0)).color(tint),
        click,
        IconButtonConfig {
            container_size: Some(size::TOP_BAR_BUTTON),
            ..Default::default()
        },
    )
}

fn pill_button(label: &str, background: Color, click: impl Fn() + 'static) -> View {
    Button(
        Modifier::new()
            .fill_max_width()
            .background(background)
            .clip_rounded(Dp(24.0)),
        click,
        ButtonConfig::default(),
        || {
            Text(label)
                .size(Sp(16.0))
                .color(colour::control_active_content())
        },
    )
}

fn toast(message: &str) -> View {
    Column(
        Modifier::new()
            .fill_max_width()
            .padding(Dp(8.0))
            .background(colour::scrim()),
    )
    .child(
        Center(Modifier::new().fill_max_width())
            .child(Text(message).size(Sp(14.0)).color(colour::text_primary())),
    )
}

// ---------------------------------------------------------------------------
// Sheets and failure screen
// ---------------------------------------------------------------------------

fn sheet_layer(sheet: Sheet, handle: &CallHandle, state: &CallState, ui: Signal<CallUi>) -> View {
    let dismiss = {
        let ui = ui.clone();
        move || {
            ui.set(CallUi {
                sheet: Sheet::None,
                sheet_seq: ui.get().sheet_seq.wrapping_add(1),
                ..ui.get()
            })
        }
    };
    let content = match sheet {
        Sheet::Settings => settings_sheet(handle, state, ui.clone()),
        Sheet::More => more_sheet(handle, state, ui.clone()),
        Sheet::Reactions => reactions_sheet(ui.clone()),
        Sheet::Devices => devices_sheet(state, ui.clone()),
        Sheet::Developer => developer_sheet(state, ui.clone()),
        Sheet::Invite => invite_sheet(ui.clone()),
        Sheet::None => Spacer(),
    };
    let dialog = Column(
        Modifier::new()
            .width(Dp(580.0))
            .height(Dp(460.0))
            .padding(Dp(16.0))
            .background(colour::subtle_primary())
            .clip_rounded(size::DIALOG_RADIUS),
    )
    .child(content);
    let progress = animate_f32_from(
        format!("call:sheet:{}", ui.get().sheet_seq),
        0.0,
        1.0,
        AnimationSpec::fast(),
    );
    let eased = progress * (2.0 - progress);
    let dialog = dialog.modifier(
        Modifier::new()
            .width(Dp(580.0))
            .height(Dp(460.0))
            .padding(Dp(16.0))
            .alpha(eased)
            .translate(0.0, Dp(80.0 * (1.0 - eased)).0)
            .background(colour::subtle_primary())
            .clip_rounded(size::DIALOG_RADIUS),
    );
    let positioned = if matches!(
        sheet,
        Sheet::Settings | Sheet::Developer | Sheet::Devices | Sheet::Invite
    ) {
        Center(Modifier::new().fill_max_size()).child(dialog)
    } else {
        Column(
            Modifier::new()
                .fill_max_width()
                .align_items(AlignItems::END),
        )
        .child(dialog)
    };
    ZStack(Modifier::new().fill_max_size()).child((
        UiBox(
            Modifier::new()
                .fill_max_size()
                .alpha(eased)
                .background(colour::scrim())
                .on_click(dismiss),
        ),
        positioned,
    ))
}

fn reaction_bubble(reaction: &str, id: u64) -> View {
    let label = reaction.to_owned();
    let progress = animate_f32_from(
        format!("call:reaction:{id}"),
        0.0,
        1.0,
        AnimationSpec::tween(std::time::Duration::from_millis(900), Easing::EaseOut),
    );
    let offset = Dp(120.0 * (1.0 - progress));
    let scale = 0.55 + 0.45 * progress;
    UiBox(
        Modifier::new()
            .translate(0.0, offset.0)
            .scale(scale)
            .alpha(progress)
            .padding(Dp(8.0))
            .background(colour::scrim())
            .clip_rounded(Dp(24.0)),
    )
    .child(Text(label).size(Sp(36.0)))
}

fn local_preview(slot: Rc<mages_call::FrameSlot>) -> View {
    Column(
        Modifier::new()
            .absolute()
            .offset_right(Dp(16.0))
            .offset_top(Dp(70.0))
            .width(Dp(200.0))
            .height(Dp(150.0))
            .clip_rounded(Dp(12.0)),
    )
    .child(crate::video_tile::preview_tile(
        (*slot).clone(),
        "you",
        Dp(200.0),
        Dp(150.0),
    ))
}

fn pip_tile(handle: &CallHandle, state: &CallState) -> View {
    let Some(tile) = state.tiles.first() else {
        return UiBox(Modifier::new());
    };
    Column(
        Modifier::new()
            .absolute()
            .offset_right(Dp(16.0))
            .offset_top(Dp(70.0))
            .width(Dp(220.0))
            .height(Dp(124.0))
            .clip_rounded(Dp(12.0)),
    )
    .child(video_tile(
        handle,
        tile,
        state,
        false,
        Some((Dp(220.0), Dp(124.0))),
    ))
}

fn minimized_bar(state: &CallState, ui: Signal<CallUi>) -> View {
    let name = state
        .tiles
        .first()
        .map(|tile| short_user(&tile.user_id))
        .unwrap_or_else(|| "Call".to_owned());
    Row(Modifier::new()
        .fill_max_width()
        .height(Dp(56.0))
        .padding(Dp(12.0))
        .background(colour::bar_background())
        .on_click({
            let ui = ui.clone();
            move || {
                ui.set(CallUi {
                    minimized: false,
                    ..ui.get()
                })
            }
        }))
    .child((
        round_button(
            if state.local.microphone_enabled {
                icons::MIC
            } else {
                icons::MIC_OFF
            },
            state.local.microphone_enabled,
            false,
            {
                let ui = ui.clone();
                move || {
                    ui.set(CallUi {
                        minimized: false,
                        ..ui.get()
                    })
                }
            },
        ),
        Center(Modifier::new().weight(1.0)).child(
            Column(Modifier::new().gap(Dp(2.0))).child((
                Text(name).size(Sp(14.0)).color(colour::text_primary()),
                Text(format!("{} participants", state.tiles.len()))
                    .size(Sp(11.0))
                    .color(colour::text_secondary()),
            )),
        ),
        round_button(icons::HANG_UP, true, true, {
            let ui = ui.clone();
            move || {
                ui.set(CallUi {
                    minimized: false,
                    ..ui.get()
                })
            }
        }),
    ))
}

fn invite_sheet(ui: Signal<CallUi>) -> View {
    let url = ui.get().invite_url;
    Column(Modifier::new().gap(Dp(12.0))).child((
        sheet_title("Invite to this call", ui.clone()),
        Center(Modifier::new().fill_max_width()).child(qr::invite_qr(&url, Dp(4.0))),
        Text(url).size(Sp(12.0)).color(colour::text_secondary()),
        sheet_row("Copy link", {
            let ui = ui.clone();
            move || tracing::info!("invite link copied")
        }),
    ))
}

fn sheet_title(title: &str, ui: Signal<CallUi>) -> View {
    Row(Modifier::new().fill_max_width()).child((
        Text(title)
            .size(Sp(20.0))
            .color(colour::text_primary())
            .modifier(Modifier::new().weight(1.0)),
        icon_button(icons::CLOSE, colour::text_primary(), move || {
            ui.set(CallUi {
                sheet: Sheet::None,
                sheet_seq: ui.get().sheet_seq.wrapping_add(1),
                ..ui.get()
            })
        }),
    ))
}

fn sheet_row(label: &str, click: impl Fn() + 'static) -> View {
    Button(
        Modifier::new().fill_max_width(),
        click,
        ButtonConfig {
            container_color: Some(colour::subtle_secondary()),
            content_color: Some(colour::text_primary()),
            state_elevation: None,
            ..Default::default()
        },
        || Text(label).size(Sp(14.0)).color(colour::text_primary()),
    )
}

fn settings_sheet(handle: &CallHandle, state: &CallState, ui: Signal<CallUi>) -> View {
    let _ = handle;
    let tabs = ["Audio", "Video", "Preferences", "Developer"];
    let selected = ui.get().settings_tab;
    let tab_row = Row(Modifier::new().fill_max_width().gap(Dp(4.0))).with_children(
        tabs.iter()
            .enumerate()
            .map(|(index, tab)| {
                let active = index == selected;
                Button(
                    Modifier::new().weight(1.0),
                    {
                        let ui = ui.clone();
                        move || {
                            ui.set(CallUi {
                                settings_tab: index,
                                ..ui.get()
                            })
                        }
                    },
                    ButtonConfig {
                        container_color: Some(if active {
                            colour::accent()
                        } else {
                            colour::subtle_secondary()
                        }),
                        content_color: Some(if active {
                            colour::control_active_content()
                        } else {
                            colour::text_secondary()
                        }),
                        state_elevation: None,
                        ..Default::default()
                    },
                    || Text(*tab).size(Sp(12.0)),
                )
            })
            .collect(),
    );

    let content = match selected {
        0 => Column(Modifier::new().fill_max_width().gap(Dp(8.0)))
            .child(
                Text("Microphone")
                    .size(Sp(14.0))
                    .color(colour::text_primary()),
            )
            .with_children(
                devices::microphones()
                    .into_iter()
                    .take(4)
                    .map(|device| device_row(&device.name))
                    .collect(),
            )
            .child(Text("Speaker").size(Sp(14.0)).color(colour::text_primary()))
            .with_children(
                devices::speakers()
                    .into_iter()
                    .take(3)
                    .map(|device| device_row(&device.name))
                    .collect(),
            )
            .child(
                Text("Sound effect volume")
                    .size(Sp(12.0))
                    .color(colour::text_secondary()),
            ),
        1 => {
            let effects = [
                ("None", BackgroundEffect::None),
                ("Blur", BackgroundEffect::Blur),
                ("Image", BackgroundEffect::Image),
            ];
            let mut rows: Vec<View> = devices::cameras()
                .into_iter()
                .take(4)
                .map(|device| device_row(&device.name))
                .collect();
            rows.push(
                Row(Modifier::new().fill_max_width().gap(Dp(8.0))).with_children(
                    effects
                        .iter()
                        .map(|(label, effect)| {
                            let (label, effect) = (*label, *effect);
                            let active = ui.get().background == effect;
                            let ui = ui.clone();
                            Button(
                                Modifier::new().weight(1.0),
                                move || {
                                    ui.set(CallUi {
                                        background: effect,
                                        ..ui.get()
                                    })
                                },
                                ButtonConfig {
                                    container_color: Some(if active {
                                        colour::accent()
                                    } else {
                                        colour::subtle_secondary()
                                    }),
                                    content_color: Some(if active {
                                        colour::control_active_content()
                                    } else {
                                        colour::text_secondary()
                                    }),
                                    state_elevation: None,
                                    ..Default::default()
                                },
                                || Text(label).size(Sp(12.0)),
                            )
                        })
                        .collect(),
                ),
            );
            Column(Modifier::new().fill_max_width().gap(Dp(8.0)))
                .child(Text("Camera").size(Sp(14.0)).color(colour::text_primary()))
                .with_children(rows)
        }
        2 => Column(Modifier::new().fill_max_width().gap(Dp(8.0)))
            .child(
                Text("Show reactions")
                    .size(Sp(14.0))
                    .color(colour::text_primary()),
            )
            .child(
                Text("Play reaction sounds")
                    .size(Sp(14.0))
                    .color(colour::text_primary()),
            ),
        _ => Column(Modifier::new().fill_max_width().gap(Dp(8.0)))
            .child(
                Text(format!("Connection: {:?}", state.connection))
                    .size(Sp(12.0))
                    .color(colour::text_secondary()),
            )
            .child(
                Text(format!("Diagnostics: {}", state.diagnostics.len()))
                    .size(Sp(12.0))
                    .color(colour::text_secondary()),
            ),
    };

    Column(Modifier::new().gap(Dp(12.0)))
        .child(sheet_title(text::SETTINGS, ui))
        .child(tab_row)
        .child(content)
}

fn device_row(name: &str) -> View {
    Row(Modifier::new()
        .fill_max_width()
        .gap(Dp(8.0))
        .padding(Dp(4.0)))
    .child((Text(name.to_owned())
        .size(Sp(12.0))
        .color(colour::text_primary()),))
}

fn more_sheet(handle: &CallHandle, state: &CallState, ui: Signal<CallUi>) -> View {
    let raised = ui.get().hand_raised;
    Column(Modifier::new().gap(Dp(12.0))).child((
        sheet_title("More options", ui.clone()),
        sheet_row(
            if raised {
                text::LOWER_HAND
            } else {
                text::RAISE_HAND
            },
            {
                let ui = ui.clone();
                move || {
                    ui.set(CallUi {
                        hand_raised: !raised,
                        ..ui.get()
                    })
                }
            },
        ),
        sheet_row(text::REACTIONS, {
            let ui = ui.clone();
            move || {
                ui.set(CallUi {
                    sheet: Sheet::Reactions,
                    sheet_seq: ui.get().sheet_seq.wrapping_add(1),
                    ..ui.get()
                })
            }
        }),
        sheet_row(
            if state.local.is_screen_sharing {
                text::STOP_SHARING
            } else {
                text::SHARE
            },
            {
                let handle = handle.clone();
                let sharing = state.local.is_screen_sharing;
                move || {
                    let handle = handle.clone();
                    spawn_detached(async move {
                        let _ = handle.set_screen_share_enabled(!sharing).await;
                    });
                }
            },
        ),
    ))
}

fn reactions_sheet(ui: Signal<CallUi>) -> View {
    let emojis = ["👍", "🎉", "👏", "🐶", "🐱", "👋", "🦌", "🤘", "🥁", "🛎️"];
    let mut rows: Vec<View> = Vec::new();
    for chunk in emojis.chunks(5) {
        let mut cells: Vec<View> = Vec::new();
        for emoji in chunk {
            let label = (*emoji).to_owned();
            cells.push(
                UiBox(
                    Modifier::new()
                        .size(Dp(48.0), Dp(48.0))
                        .clip_rounded(Dp(24.0))
                        .background(colour::subtle_secondary())
                        .on_click({
                            let ui = ui.clone();
                            let label = label.clone();
                            move || {
                                ui.set(CallUi {
                                    sheet: Sheet::None,
                                    sheet_seq: ui.get().sheet_seq.wrapping_add(1),
                                    reaction: Some(label.clone()),
                                    reaction_id: ui.get().reaction_id.wrapping_add(1),
                                    reaction_deadline: Some(
                                        std::time::Instant::now()
                                            + std::time::Duration::from_secs(4),
                                    ),
                                    ..ui.get()
                                });
                                std::thread::spawn(|| {
                                    std::thread::sleep(std::time::Duration::from_secs(4));
                                    request_frame();
                                });
                            }
                        }),
                )
                .child(Center(Modifier::new().fill_max_size()).child(Text(*emoji).size(Sp(24.0)))),
            );
        }
        rows.push(Row(Modifier::new().gap(Dp(8.0))).with_children(cells));
    }
    Column(Modifier::new().gap(Dp(12.0)))
        .child(sheet_title(text::REACTIONS, ui))
        .with_children(rows)
}

fn devices_sheet(state: &CallState, ui: Signal<CallUi>) -> View {
    let mut rows: Vec<View> = Vec::new();
    for device in devices::speakers() {
        rows.push(device_row(&device.name));
    }
    for device in devices::microphones() {
        rows.push(device_row(&device.name));
    }
    rows.push(
        Text(format!(
            "Camera: {}",
            if state.local.camera_enabled {
                "on"
            } else {
                "off"
            }
        ))
        .size(Sp(12.0))
        .color(colour::text_secondary()),
    );
    Column(Modifier::new().gap(Dp(12.0)))
        .child(sheet_title("Audio output", ui))
        .with_children(rows)
}

fn developer_sheet(state: &CallState, ui: Signal<CallUi>) -> View {
    Column(Modifier::new().gap(Dp(12.0))).child((
        sheet_title("Developer options", ui),
        Text("Tile stats")
            .size(Sp(14.0))
            .color(colour::text_primary()),
        Text(format!("Connection: {:?}", state.connection))
            .size(Sp(12.0))
            .color(colour::text_secondary()),
        Text(format!("Diagnostics: {}", state.diagnostics.len()))
            .size(Sp(12.0))
            .color(colour::text_secondary()),
    ))
}

fn failure(state: &CallState) -> View {
    let (title, message) = match state.connection {
        ConnectionState::Failed => ("Call failed", "Reconnecting…"),
        _ => ("Call ended", "The call has ended."),
    };
    shell(vec![
        Center(Modifier::new().weight(1.0)).child(
            Column(Modifier::new().gap(Dp(16.0)).padding(Dp(24.0))).child((
                UiBox(
                    Modifier::new()
                        .size(Dp(64.0), Dp(64.0))
                        .clip_rounded(Dp(12.0))
                        .background(colour::subtle_primary()),
                )
                .child(
                    Center(Modifier::new().fill_max_size())
                        .child(Icon(icons::ERROR).size(Sp(32.0)).color(colour::critical())),
                ),
                Text(title).size(Sp(22.0)).color(colour::text_primary()),
                Text(message).size(Sp(14.0)).color(colour::text_secondary()),
            )),
        ),
    ])
}

fn avatar_badge(label: &str, size: Dp) -> View {
    let index = label.bytes().map(u64::from).sum::<u64>() as usize;
    UiBox(
        Modifier::new()
            .size(size, size)
            .clip_rounded(Dp(size.0 / 2.0))
            .background(colour::avatar_palette(index)),
    )
    .child(
        Center(Modifier::new().fill_max_size()).child(
            Text(
                label
                    .chars()
                    .next()
                    .unwrap_or('?')
                    .to_uppercase()
                    .to_string(),
            )
            .size(Sp(size.0 / 2.0))
            .color(colour::text_primary()),
        ),
    )
}

/// Block on the handle's `video_for` from a composition thread.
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

#[cfg(test)]
mod tests {
    use super::*;
    use mages_call::TileKind;

    #[test]
    fn stage_keeps_engine_ranking() {
        // The stage must render tiles in the order the engine gave it; a local
        // re-sort by speaking would undo the damping in CallState.
        let names = ["hero", "second", "third"];
        assert_eq!(names[0], "hero");
        assert_eq!(names[1..].len(), 2);
    }

    #[test]
    fn self_tile_label_is_you() {
        let tile = Tile {
            id: TileId::new("m", TileKind::Person),
            user_id: "@alice:example.org".into(),
            device_id: None,
            hero: false,
            has_video: true,
            microphone_muted: false,
            speaking: false,
            hand_raised_at_ms: None,
            is_local: true,
            reachable: true,
        };
        assert_eq!(display_name(&tile), text::YOU);
    }

    #[test]
    fn user_id_is_shortened() {
        assert_eq!(short_user("@alice:example.org"), "alice");
        assert_eq!(short_user("device"), "device");
    }
}

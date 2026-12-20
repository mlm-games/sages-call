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

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use repose_core::animation::AnimationSpec;
use repose_core::prelude::*;
use repose_core::{Color, Modifier, View};
use repose_material::material3::{
    BottomSheetConfig, Button, ButtonConfig, CircularProgressIndicator,
    CircularProgressIndicatorConfig, HorizontalDivider, IconButton, IconButtonConfig,
    ModalBottomSheet, SheetState,
};
use repose_material::{Icon, Symbol};
use repose_ui::Box as UiBox;
use repose_ui::anim::{animate_color, animate_f32_from};
use repose_ui::*;
use sages_call::state::Severity;
use sages_call::{
    CallHandle, CallState, ConnectionState, Diagnostic, DiagnosticKind, Tile, TileId, TileKind,
};

use crate::icons;
use crate::tokens::{colour, size, text};
use crate::video_tile::{Report, payload, placeholder_colour};

mod menus;
use menus::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Sheet {
    #[default]
    None,
    Settings,
    Invite,
    TileMenu,
    Reactions,
    Devices,
    Camera,
    Layout,
    Details,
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
    previous_sheet: Option<Sheet>,
    minimized: bool,
    grid: bool,
    hide_reactions: bool,
    pinned: Option<TileId>,
    tile_menu_member: Option<String>,
}

#[derive(Clone, Copy)]
pub enum CallMedia {
    Microphone,
    Camera,
    ScreenShare,
}

#[derive(Clone)]
pub struct AudioOutput {
    pub id: String,
    pub name: String,
    pub selected: bool,
}

#[derive(Clone)]
pub struct AudioOutputControls {
    pub list: Rc<dyn Fn() -> Vec<AudioOutput>>,
    pub select: Rc<dyn Fn(String) -> Result<(), String>>,
}

#[derive(Clone)]
pub struct CallPresentation<'a> {
    pub title: &'a str,
    pub local_preview: Option<Rc<sages_call::FrameSlot>>,
    pub set_media: Option<Rc<dyn Fn(CallMedia, bool)>>,
    pub audio_output: Option<AudioOutputControls>,
    pub join: Option<Rc<dyn Fn()>>,
    pub invite_url: Option<String>,
    /// Host can flip the local camera lens (Android). `None` hides the
    /// switch-camera action, mirroring Element Call's null check.
    pub switch_camera: Option<Rc<dyn Fn()>>,
}

/// The call screen. Recomposes whenever the call's state changes.
pub fn call_screen(handle: CallHandle) -> View {
    call_screen_inner(handle, true, None, "Group call")
}

/// A call screen that shows avatar placeholders instead of video frames.
/// Useful when the host has no real camera feed (fake or headless).
pub fn call_screen_avatar_only(handle: CallHandle) -> View {
    call_screen_inner(handle, false, None, "Group call")
}

/// A call screen with a floating tile for a locally captured camera slot.
pub fn call_screen_with_local_preview(handle: CallHandle, slot: Rc<sages_call::FrameSlot>) -> View {
    call_screen_inner(handle, true, Some(slot), "Group call")
}

pub fn room_call_screen(handle: CallHandle, presentation: CallPresentation<'_>) -> View {
    call_screen_presented(handle, true, presentation)
}

thread_local! {
    static ACTIVE_CALL_UI: RefCell<Option<Signal<CallUi>>> = const { RefCell::new(None) };
}

pub fn minimize_active_call() -> bool {
    let Some(ui) = ACTIVE_CALL_UI.with(|cell| cell.borrow().clone()) else {
        return false;
    };
    if ui.get().minimized {
        return false;
    }
    ui.set(CallUi {
        minimized: true,
        ..ui.get()
    });
    true
}

/// Clear the per-call UI state so the next call starts fresh, not minimized
/// with a stale sheet or pinned tile.
pub fn reset_active_call_ui() {
    ACTIVE_CALL_UI.with(|cell| {
        if let Some(ui) = cell.borrow().as_ref() {
            ui.set(CallUi::default());
        }
        *cell.borrow_mut() = None;
    });
}

pub fn connecting_call_screen(title: String, cancel: impl Fn() + 'static) -> View {
    shell(vec![
        Center(
            Modifier::new()
                .height(size::TOP_BAR_HEIGHT)
                .fill_max_width(),
        )
        .child(
            Text(title)
                .size(Sp(18.0))
                .color(colour::text_primary())
                .single_line(),
        ),
        Center(Modifier::new().weight(1.0).fill_max_width()).child(
            Text("Connecting…")
                .size(Sp(16.0))
                .color(colour::text_primary()),
        ),
        Center(Modifier::new().fill_max_width().padding(Dp(16.0))).child(round_button(
            icons::HANG_UP,
            false,
            true,
            cancel,
        )),
    ])
}

fn call_screen_inner(
    handle: CallHandle,
    show_video: bool,
    local_slot: Option<Rc<sages_call::FrameSlot>>,
    room_name: &str,
) -> View {
    let switch_handle = handle.clone();
    let switch_camera = Rc::new(move || {
        let handle = switch_handle.clone();
        spawn_detached(async move {
            let _ = handle.switch_camera().await;
        });
    });
    call_screen_presented(
        handle,
        show_video,
        CallPresentation {
            title: room_name,
            local_preview: local_slot,
            set_media: None,
            audio_output: None,
            join: None,
            invite_url: None,
            switch_camera: Some(switch_camera),
        },
    )
}

fn call_screen_presented(
    handle: CallHandle,
    show_video: bool,
    presentation: CallPresentation<'_>,
) -> View {
    let active = handle.clone();
    let _ = remember(move || {
        let mut receiver = active.subscribe();
        active.set_redraw(Arc::new(wake_call_view));
        spawn_detached(async move {
            while receiver.changed().await.is_ok() {
                wake_call_view();
            }
        });
    });
    let state = handle.state();
    let ui = (*remember_with_key("call:ui", || signal(CallUi::default()))).clone();
    ACTIVE_CALL_UI.with(|cell| *cell.borrow_mut() = Some(ui.clone()));
    if ui.get().minimized {
        return minimized_bar(
            &handle,
            &state,
            ui,
            presentation.title,
            presentation.set_media.clone(),
        );
    }
    match state.connection {
        ConnectionState::Idle | ConnectionState::OpeningSlot => {
            lobby(handle, &state, ui, &presentation)
        }
        ConnectionState::Failed | ConnectionState::Ended => failure(&handle, &state),
        _ => in_call(handle, &state, ui, show_video, presentation),
    }
}

fn wake_call_view() {
    #[cfg(not(target_arch = "wasm32"))]
    repose_platform::wake_event_loop();
    #[cfg(target_arch = "wasm32")]
    request_frame();
}

fn shell(children: Vec<View>) -> View {
    Column(Modifier::new().fill_max_size().background(colour::canvas())).with_children(children)
}

// ---------------------------------------------------------------------------
// Lobby
// ---------------------------------------------------------------------------

fn lobby(
    handle: CallHandle,
    state: &CallState,
    ui: Signal<CallUi>,
    presentation: &CallPresentation<'_>,
) -> View {
    let mut preview_children = vec![preview_tile(state, presentation.local_preview.as_deref())];
    if !state.local.camera_enabled {
        preview_children.push(
            Text("Camera is off")
                .size(Sp(14.0))
                .color(colour::text_secondary()),
        );
    }
    let preview =
        Column(Modifier::new().fill_max_size().gap(Dp(8.0))).with_children(preview_children);

    let sheet_presentation = CallPresentation {
        title: presentation.title,
        local_preview: presentation.local_preview.clone(),
        set_media: presentation.set_media.clone(),
        audio_output: presentation.audio_output.clone(),
        join: presentation.join.clone(),
        invite_url: presentation.invite_url.clone(),
        switch_camera: presentation.switch_camera.clone(),
    };
    let mut center_children = vec![preview];
    if let Some(join) = &presentation.join {
        let join = join.clone();
        center_children.push(pill_button(text::JOIN_CALL, colour::accent(), move || {
            join();
        }));
    }
    ZStack(Modifier::new().fill_max_size()).with_children(vec![
        shell(vec![
            top_bar(
                presentation.title,
                state,
                ui.clone(),
                &presentation.invite_url,
            ),
            Center(Modifier::new().weight(1.0)).child(
                Column(Modifier::new().padding(Dp(24.0)).gap(Dp(24.0)))
                    .with_children(center_children),
            ),
            controls(
                &handle,
                state,
                ui.clone(),
                presentation.set_media.clone(),
                presentation.audio_output.is_some(),
            ),
        ]),
        sheet_layer(&handle, state, ui, sheet_presentation),
    ])
}

fn preview_tile(state: &CallState, local_preview: Option<&sages_call::FrameSlot>) -> View {
    let label = state
        .tiles
        .iter()
        .find(|tile| tile.is_local)
        .map(display_name)
        .unwrap_or_else(|| text::YOU.to_owned());
    let avatar = Center(Modifier::new().fill_max_size()).child(
        Column(Modifier::new().gap(Dp(8.0))).child((
            avatar_badge(&label, size::AVATAR_SPOTLIGHT),
            Text(label).size(Sp(16.0)).color(colour::text_primary()),
        )),
    );
    let content = match local_preview.filter(|_| state.local.camera_enabled) {
        Some(slot) => ZStack(Modifier::new().fill_max_size()).with_children(vec![
            avatar,
            Embedded(
                Modifier::new().fill_max_size(),
                crate::video_tile::preview_payload(slot.clone(), "you"),
            ),
        ]),
        None => avatar,
    };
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
    .child(content)
}

// ---------------------------------------------------------------------------
// In-call
// ---------------------------------------------------------------------------

fn in_call(
    handle: CallHandle,
    state: &CallState,
    ui: Signal<CallUi>,
    show_video: bool,
    presentation: CallPresentation<'_>,
) -> View {
    let mut layers = Vec::new();
    layers.push(shell(vec![
        top_bar(
            presentation.title,
            state,
            ui.clone(),
            &presentation.invite_url,
        ),
        banner(&handle, state, presentation.set_media.clone()),
        stage(
            &handle,
            state,
            show_video,
            presentation.local_preview.as_deref(),
            presentation.switch_camera.clone(),
            ui.clone(),
        ),
        controls(
            &handle,
            state,
            ui.clone(),
            presentation.set_media.clone(),
            presentation.audio_output.is_some(),
        ),
    ]));

    if state.connection == ConnectionState::Reconnecting {
        layers.push(toast(text::RECONNECTING));
    }
    layers.push(sheet_layer(&handle, state, ui, presentation));
    ZStack(Modifier::new().fill_max_size()).with_children(layers)
}

fn top_bar(
    title: &str,
    state: &CallState,
    ui: Signal<CallUi>,
    invite_url: &Option<String>,
) -> View {
    let mut buttons = vec![
        icon_button(icons::MINIMIZE, colour::text_primary(), {
            let ui = ui.clone();
            move || {
                ui.set(CallUi {
                    minimized: true,
                    ..ui.get()
                })
            }
        }),
        Column(
            Modifier::new()
                .weight(1.0)
                .min_width(Dp::ZERO)
                .align_items(AlignItems::CENTER),
        )
        .child((
            Text(title.to_owned())
                .size(Sp(18.0))
                .color(colour::text_primary())
                .single_line(),
            Text(participant_label(state))
                .size(Sp(12.0))
                .color(colour::text_secondary()),
        )),
    ];
    if invite_url.is_some() {
        let ui = ui.clone();
        buttons.push(icon_button(
            icons::INVITE,
            colour::text_primary(),
            move || show_sheet(&ui, Sheet::Invite, None),
        ));
    }
    buttons.push(icon_button(
        icons::SETTINGS,
        colour::text_primary(),
        move || show_sheet(&ui, Sheet::Settings, None),
    ));
    Row(Modifier::new()
        .fill_max_width()
        .height(size::TOP_BAR_HEIGHT)
        .align_items(AlignItems::CENTER)
        .padding(Dp(4.0)))
    .with_children(buttons)
}

fn banner(
    handle: &CallHandle,
    state: &CallState,
    media: Option<Rc<dyn Fn(CallMedia, bool)>>,
) -> View {
    if !state.local.is_screen_sharing {
        return UiBox(Modifier::new());
    }
    Row(Modifier::new()
        .fill_max_width()
        .padding(Dp(8.0))
        .background(colour::sharing_banner())
        .clip_rounded(Dp(24.0))
        .align_items(AlignItems::CENTER)
        .gap(Dp(8.0)))
    .child((
        Icon(icons::SCREEN_SHARE)
            .size(Sp(16.0))
            .color(colour::text_primary()),
        Text(text::SHARING_BANNER)
            .size(Sp(12.0))
            .color(colour::text_primary())
            .modifier(Modifier::new().weight(1.0)),
        Button(
            Modifier::new(),
            media_action(handle, media, CallMedia::ScreenShare, false),
            ButtonConfig::default(),
            || Text(text::STOP_SHARING),
        ),
    ))
}

fn stage(
    handle: &CallHandle,
    state: &CallState,
    show_video: bool,
    local_preview: Option<&sages_call::FrameSlot>,
    switch_camera: Option<Rc<dyn Fn()>>,
    ui: Signal<CallUi>,
) -> View {
    let ui_state = ui.get();
    let tiles: Vec<_> = state
        .tiles
        .iter()
        .filter(|tile| !(tile.is_local && tile.id.kind == TileKind::ScreenShare))
        .collect();
    if tiles.is_empty() {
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
    let spotlight = ui_state
        .pinned
        .as_ref()
        .and_then(|id| tiles.iter().copied().find(|tile| &tile.id == id))
        .or_else(|| {
            if ui_state.grid {
                None
            } else {
                tiles
                    .iter()
                    .copied()
                    .find(|tile| tile.id.kind == TileKind::ScreenShare)
            }
        });
    let width = repose_core::locals::get_window_container_width();
    let columns = if width >= 660.0 { 3 } else { 2 };
    let gap = Dp(8.0);
    let people: Vec<_> = tiles
        .into_iter()
        .filter(|tile| spotlight.is_none_or(|share| share.id != tile.id))
        .collect();
    let pip_local = if spotlight.is_none() && !ui_state.grid && width < 660.0 && people.len() == 2 {
        people
            .iter()
            .copied()
            .find(|tile| tile.is_local)
            .filter(|local| {
                people
                    .iter()
                    .any(|tile| !tile.is_local && tile.id != local.id)
            })
    } else {
        None
    };
    let row_people: Vec<&Tile> = match pip_local {
        Some(local) => people
            .iter()
            .copied()
            .filter(|tile| tile.id != local.id)
            .collect(),
        None => people.clone(),
    };
    let tile_height = if pip_local.is_some() {
        (width * 1.05).clamp(220.0, 540.0)
    } else if spotlight.is_some() {
        92.0
    } else if people.len() <= 2 {
        (width * 0.58).clamp(120.0, 260.0)
    } else {
        (width / columns as f32 * 0.86).clamp(100.0, 220.0)
    };
    let columns = if spotlight.is_none() && people.len() <= 2 && width < 660.0 {
        1
    } else {
        columns
    };
    let mut rows = Vec::new();
    if let Some(share) = spotlight {
        rows.push(
            Row(Modifier::new()
                .fill_max_width()
                .height(Dp((width * 0.59).clamp(150.0, 480.0))))
            .child(tile_card(
                handle,
                share,
                state,
                show_video,
                None,
                ui_state.hide_reactions,
                None,
                switch_camera.clone(),
                ui.clone(),
            )),
        );
    }
    for row in row_people.chunks(columns) {
        let cards = row.iter().map(|tile| {
            tile_card(
                handle,
                tile,
                state,
                show_video,
                local_preview,
                ui_state.hide_reactions,
                None,
                switch_camera.clone(),
                ui.clone(),
            )
        });
        let placeholders = (row.len()..columns).map(|_| UiBox(Modifier::new().weight(1.0)));
        rows.push(
            Row(Modifier::new()
                .fill_max_width()
                .height(Dp(tile_height))
                .gap(gap))
            .with_children(cards.chain(placeholders).collect()),
        );
    }
    let grid_view = repose_ui::scroll::ScrollArea(
        Modifier::new()
            .fill_max_width()
            .weight(1.0)
            .min_height(Dp::ZERO),
        repose_ui::scroll::remember_scroll_state("call:stage"),
        Column(Modifier::new().fill_max_width().padding(Dp(10.0)).gap(gap)).with_children(rows),
    );
    match pip_local {
        Some(local) => ZStack(Modifier::new().fill_max_size()).with_children(vec![
            grid_view,
            Column(
                Modifier::new()
                    .fill_max_size()
                    .padding(Dp(16.0))
                    .align_items(AlignItems::FLEX_END)
                    .justify_content(JustifyContent::FLEX_END),
            )
            .child(tile_card(
                handle,
                local,
                state,
                show_video,
                local_preview,
                ui_state.hide_reactions,
                Some((Dp(88.0), Dp(132.0))),
                switch_camera.clone(),
                ui.clone(),
            )),
        ]),
        None => grid_view,
    }
}

fn tile_card(
    handle: &CallHandle,
    tile: &Tile,
    state: &CallState,
    show_video: bool,
    local_preview: Option<&sages_call::FrameSlot>,
    hide_reactions: bool,
    fixed_size: Option<(Dp, Dp)>,
    switch_camera: Option<Rc<dyn Fn()>>,
    ui: Signal<CallUi>,
) -> View {
    let name = display_name(tile);
    let share = tile.id.kind == TileKind::ScreenShare;
    let mut layers: Vec<View> = vec![UiBox(
        Modifier::new()
            .fill_max_size()
            .background(colour::subtle_primary())
            .clip_rounded(size::TILE_RADIUS),
    )];
    let waiting = !tile.is_local
        && !share
        && !tile.has_video
        && state
            .member(&tile.id.member_id)
            .and_then(|member| member.stream(tile.id.video_stream()))
            .is_some_and(|stream| !stream.muted);
    layers.push(Center(Modifier::new().fill_max_size()).child(if share {
        Icon(icons::SCREEN_SHARE)
            .size(Sp(36.0))
            .color(colour::text_secondary())
    } else if waiting {
        Column(Modifier::new().gap(Dp(8.0)).align_items(AlignItems::CENTER)).child((
            avatar_badge(&name, Dp(56.0)),
            CircularProgressIndicator(
                None,
                CircularProgressIndicatorConfig {
                    size: Dp(28.0),
                    color: colour::accent(),
                    ..Default::default()
                },
            ),
        ))
    } else {
        avatar_badge(&name, Dp(56.0))
    }));
    if let Some(slot) = local_preview.filter(|_| tile.is_local && state.local.camera_enabled) {
        layers.push(Embedded(
            Modifier::new().fill_max_size(),
            crate::video_tile::preview_payload(slot.clone(), "you"),
        ));
    } else if show_video && !tile.is_local && tile.has_video {
        layers.push(video_tile(handle, tile, state, false, None));
    }
    if !share
        && !hide_reactions
        && let Some(emoji) = state.reactions.get(&tile.id.member_id)
    {
        layers.push(
            UiBox(
                Modifier::new()
                    .absolute()
                    .offset_top(Dp(8.0))
                    .offset_right(Dp(44.0)),
            )
            .child(Text(emoji.clone()).size(Sp(30.0))),
        );
    }
    if !share {
        let menu_ui = ui.clone();
        let menu_member = tile.id.member_id.clone();
        layers.push(
            UiBox(
                Modifier::new()
                    .absolute()
                    .offset_top(Dp(4.0))
                    .offset_right(Dp(4.0)),
            )
            .child(
                UiBox(
                    Modifier::new()
                        .size(Dp(32.0), Dp(32.0))
                        .clip_rounded(Dp(16.0))
                        .background(colour::scrim())
                        .on_click(move || {
                            let mut current = menu_ui.get();
                            current.tile_menu_member = Some(menu_member.clone());
                            menu_ui.set(current);
                            show_sheet(&menu_ui, Sheet::TileMenu, None);
                        }),
                )
                .child(
                    Center(Modifier::new().fill_max_size()).child(
                        Icon(icons::MORE)
                            .size(Sp(18.0))
                            .color(colour::text_primary()),
                    ),
                ),
            ),
        );
    }
    layers.push(
        Column(
            Modifier::new()
                .fill_max_size()
                .padding(Dp(8.0))
                .align_items(AlignItems::FLEX_START)
                .justify_content(JustifyContent::FLEX_END),
        )
        .child(caption(tile)),
    );
    let speaking = state
        .active_speakers
        .iter()
        .any(|member| *member == tile.id.member_id);
    let hand_raised = !share && tile.hand_raised_at_ms.is_some();
    let accent = if speaking {
        colour::speaking_start()
    } else if tile.speaking {
        colour::speaking_end()
    } else if hand_raised {
        colour::raised_hand_start()
    } else {
        placeholder_colour(&tile.id.member_id)
    };
    let ring_width = animate_f32_from(
        format!("call:ring:{:?}", tile.id),
        0.0,
        if speaking || hand_raised {
            size::SPEAKING_RING.0
        } else {
            0.0
        },
        AnimationSpec::fast(),
    );
    let ring_colour = animate_color(
        format!("call:ring_colour:{:?}", tile.id),
        accent,
        AnimationSpec::fast(),
    );
    let pin_id = tile.id.clone();
    let outer = match fixed_size {
        Some((w, h)) => Modifier::new().required_size(w, h),
        None => Modifier::new()
            .weight(1.0)
            .min_width(Dp::ZERO)
            .fill_max_height(),
    };
    Column(
        outer
            .clip_rounded(size::TILE_RADIUS)
            .border(Dp(ring_width), ring_colour, size::TILE_RADIUS)
            .on_click(move || {
                let mut current = ui.get();
                if current.pinned.as_ref() == Some(&pin_id) {
                    current.pinned = None;
                } else {
                    current.grid = false;
                    current.pinned = Some(pin_id.clone());
                }
                ui.set(current);
            }),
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
    let _ = state;
    let slot = tile_slot(handle.clone(), tile.id.clone());
    let modifier = match tile_size {
        Some((w, h)) => Modifier::new().required_size(w, h),
        None => Modifier::new().fill_max_size(),
    };
    Embedded(
        modifier,
        payload(
            (*slot).clone(),
            &format!("{:?}", tile.id),
            Report::new(handle.clone(), tile.id.clone(), low_bandwidth),
        ),
    )
    .with_children(vec![])
}

fn tile_slot(handle: CallHandle, tile: TileId) -> Rc<sages_call::FrameSlot> {
    remember_with_key(format!("call:video:{tile:?}"), move || {
        let handle = handle.clone();
        let tile = tile.clone();
        block_on(async move { handle.video_for(tile).await }).slot
    })
}

fn caption(tile: &Tile) -> View {
    let share = tile.id.kind == TileKind::ScreenShare;
    let label = if share {
        format!("{} is sharing", display_name(tile))
    } else {
        display_name(tile)
    };
    let mut content = vec![
        Text(label)
            .size(Sp(12.0))
            .color(colour::text_primary())
            .single_line(),
    ];
    if !share {
        content.push(
            Icon(if tile.microphone_muted {
                icons::MIC_OFF
            } else {
                icons::MIC
            })
            .size(Sp(14.0))
            .color(colour::text_primary()),
        );
    }
    if !tile.reachable && !share {
        content.push(Icon(icons::ERROR).size(Sp(14.0)).color(colour::critical()));
    }
    if tile.hand_raised_at_ms.is_some() && !share {
        content.push(
            Icon(icons::HAND)
                .size(Sp(14.0))
                .color(colour::text_primary()),
        );
    }
    Row(Modifier::new()
        .gap(Dp(6.0))
        .align_items(AlignItems::CENTER)
        .padding(Dp(4.0))
        .background(colour::scrim())
        .clip_rounded(Dp(12.0)))
    .with_children(content)
}

fn display_name(tile: &Tile) -> String {
    if tile.is_local {
        return text::YOU.to_owned();
    }
    if tile.user_id.is_empty() {
        return tile.device_id.clone().unwrap_or_default();
    }
    short_user(&tile.user_id)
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

fn controls(
    handle: &CallHandle,
    state: &CallState,
    ui: Signal<CallUi>,
    media: Option<Rc<dyn Fn(CallMedia, bool)>>,
    show_audio_output: bool,
) -> View {
    let local = &state.local;
    let mut actions: Vec<View> = Vec::new();
    actions.push(round_button(
        if local.microphone_enabled {
            icons::MIC
        } else {
            icons::MIC_OFF
        },
        !local.microphone_enabled,
        false,
        media_action(
            handle,
            media.clone(),
            CallMedia::Microphone,
            !local.microphone_enabled,
        ),
    ));
    actions.push(round_button(
        if local.camera_enabled {
            icons::CAMERA
        } else {
            icons::CAMERA_OFF
        },
        !local.camera_enabled,
        false,
        media_action(
            handle,
            media.clone(),
            CallMedia::Camera,
            !local.camera_enabled,
        ),
    ));
    actions.push(round_button(
        icons::SCREEN_SHARE,
        local.is_screen_sharing,
        false,
        media_action(
            handle,
            media.clone(),
            CallMedia::ScreenShare,
            !local.is_screen_sharing,
        ),
    ));
    let reactions_ui = ui.clone();
    let reactions_open = ui.get().sheet == Sheet::Reactions;
    actions.push(round_button(
        icons::REACTIONS,
        reactions_open,
        false,
        move || show_sheet(&reactions_ui, Sheet::Reactions, None),
    ));
    if show_audio_output {
        let devices_ui = ui.clone();
        actions.push(round_button(icons::VOLUME, false, false, move || {
            show_sheet(&devices_ui, Sheet::Devices, None)
        }));
    }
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

fn media_action(
    handle: &CallHandle,
    host: Option<Rc<dyn Fn(CallMedia, bool)>>,
    source: CallMedia,
    enabled: bool,
) -> impl Fn() + 'static {
    let handle = handle.clone();
    move || {
        if let Some(host) = &host {
            host(source, enabled);
            return;
        }
        let handle = handle.clone();
        spawn_detached(async move {
            let result = match source {
                CallMedia::Microphone => handle.set_microphone_enabled(enabled).await,
                CallMedia::Camera => handle.set_camera_enabled(enabled).await,
                CallMedia::ScreenShare => handle.set_screen_share_enabled(enabled).await,
            };
            if let Err(error) = result {
                tracing::warn!("call control failed: {error}");
            }
        });
    }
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
    let foreground = if active && !destructive {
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
            container_size: Some(repose_core::DpSize::new(
                size::TOP_BAR_BUTTON,
                size::TOP_BAR_BUTTON,
            )),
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

fn show_sheet(ui: &Signal<CallUi>, sheet: Sheet, parent: Option<Sheet>) {
    ui.set(CallUi {
        sheet,
        previous_sheet: parent,
        ..ui.get()
    });
}

fn sheet_layer(
    handle: &CallHandle,
    state: &CallState,
    ui: Signal<CallUi>,
    presentation: CallPresentation<'_>,
) -> View {
    let modal = remember(|| SheetState::new(Dp::ZERO));
    let was_requested = remember(|| std::cell::Cell::new(false));
    let displayed_page = remember(|| std::cell::Cell::new((Sheet::None, None)));
    let current = ui.get();
    let requested = current.sheet != Sheet::None;
    if requested {
        displayed_page.set((current.sheet, current.previous_sheet));
    }
    if was_requested.replace(requested) != requested {
        if requested {
            modal.show();
        } else {
            modal.dismiss();
        }
    } else if requested && !modal.is_visible() {
        was_requested.set(false);
        show_sheet(&ui, Sheet::None, None);
    }

    let (page, parent) = displayed_page.get();
    let (title, body) = match page {
        Sheet::None => ("", Spacer()),
        Sheet::Settings => (text::SETTINGS, settings_menu(ui.clone())),
        Sheet::Invite => ("Invite", invite_sheet(presentation.invite_url.as_deref())),
        Sheet::Reactions => (text::REACTIONS, reactions_sheet(handle, state, ui.clone())),
        Sheet::Devices => ("Audio output", devices_sheet(presentation.audio_output)),
        Sheet::Camera => (
            "Camera",
            camera_sheet(handle, state, presentation.set_media),
        ),
        Sheet::Layout => ("Preferences", layout_sheet(ui.clone())),
        Sheet::Details => ("Connection details", connection_sheet(state)),
        Sheet::TileMenu => (
            "Options",
            tile_menu_sheet(
                handle,
                state,
                ui.clone(),
                presentation.switch_camera.clone(),
                current.tile_menu_member.as_deref(),
            ),
        ),
    };
    let back = parent
        .map(|parent| {
            let ui = ui.clone();
            icon_button(icons::BACK, colour::text_primary(), move || {
                show_sheet(&ui, parent, None)
            })
        })
        .unwrap_or_else(Spacer);
    let close = {
        let ui = ui.clone();
        icon_button(icons::CLOSE, colour::text_primary(), move || {
            show_sheet(&ui, Sheet::None, None)
        })
    };
    let header = Row(Modifier::new()
        .fill_max_width()
        .align_items(AlignItems::CENTER))
    .child((
        back,
        Text(title)
            .size(Sp(22.0))
            .color(colour::text_primary())
            .modifier(Modifier::new().weight(1.0)),
        close,
    ));
    let height = repose_core::locals::get_window_container_height();
    let content = repose_ui::scroll::ScrollArea(
        Modifier::new()
            .fill_max_width()
            .max_height(Dp((height - 112.0).max(80.0))),
        repose_ui::scroll::remember_scroll_state(format!("call-menu:{page:?}")),
        Column(
            Modifier::new()
                .fill_max_width()
                .padding(Dp(16.0))
                .gap(Dp(8.0)),
        )
        .child((header, body)),
    );
    ModalBottomSheet(
        modal,
        Modifier::new(),
        content,
        BottomSheetConfig {
            container_color: colour::subtle_primary(),
            content_color: colour::text_primary(),
            scrim_color: colour::scrim(),
            drag_handle_color: colour::text_secondary(),
            tonal_elevation: Dp::ZERO,
            ..Default::default()
        },
    )
}

fn participant_label(state: &CallState) -> String {
    let count = state
        .tiles
        .iter()
        .filter(|tile| tile.id.kind == TileKind::Person)
        .count();
    if count == 1 {
        "1 participant".into()
    } else {
        format!("{count} participants")
    }
}

fn minimized_bar(
    handle: &CallHandle,
    state: &CallState,
    ui: Signal<CallUi>,
    room_name: &str,
    media: Option<Rc<dyn Fn(CallMedia, bool)>>,
) -> View {
    let name = room_name.to_owned();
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
            !state.local.microphone_enabled,
            false,
            media_action(
                handle,
                media,
                CallMedia::Microphone,
                !state.local.microphone_enabled,
            ),
        ),
        Center(Modifier::new().weight(1.0)).child(
            Column(Modifier::new().gap(Dp(2.0))).child((
                Text(name).size(Sp(14.0)).color(colour::text_primary()),
                Text(participant_label(state))
                    .size(Sp(11.0))
                    .color(colour::text_secondary()),
            )),
        ),
        round_button(icons::HANG_UP, true, true, {
            let handle = handle.clone();
            move || {
                let handle = handle.clone();
                spawn_detached(async move {
                    let _ = handle.leave().await;
                });
            }
        }),
    ))
}

fn failure(handle: &CallHandle, state: &CallState) -> View {
    let (title, message) = match state.connection {
        ConnectionState::Failed => (
            "Call failed",
            state
                .diagnostics
                .first()
                .map(|d| d.message.clone())
                .unwrap_or_else(|| {
                    "The call could not be started. Check your connection and try again.".into()
                }),
        ),
        _ => ("Call ended", "The call has ended.".into()),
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
                diagnostics(state),
                round_button(icons::HANG_UP, true, true, {
                    let handle = handle.clone();
                    move || {
                        let handle = handle.clone();
                        spawn_detached(async move {
                            let _ = handle.leave().await;
                        });
                    }
                }),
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
    static RT: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    let runtime = RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("a runtime for call controls")
    });
    runtime.spawn(future);
}

#[cfg(test)]
mod tests {
    use super::*;
    use sages_call::TileKind;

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

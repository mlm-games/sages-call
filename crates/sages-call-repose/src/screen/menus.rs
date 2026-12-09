use super::*;

fn action_row(
    icon: Symbol,
    title: impl Into<String>,
    subtitle: &str,
    trailing: Option<Symbol>,
    click: impl Fn() + 'static,
) -> View {
    let label = Column(Modifier::new().weight(1.0).min_width(Dp::ZERO).gap(Dp(3.0))).child(
        Text(title.into())
            .size(Sp(15.0))
            .color(colour::text_primary()),
    );
    let label = if subtitle.is_empty() {
        label
    } else {
        label.child(
            Text(subtitle.to_owned())
                .size(Sp(12.0))
                .color(colour::text_secondary()),
        )
    };
    let indicator = trailing
        .map(|icon| Icon(icon).size(Sp(18.0)).color(colour::text_secondary()))
        .unwrap_or_else(Spacer);
    Row(Modifier::new()
        .fill_max_width()
        .min_height(Dp(56.0))
        .padding(Dp(12.0))
        .gap(Dp(12.0))
        .align_items(AlignItems::CENTER)
        .clip_rounded(Dp(12.0))
        .background(colour::subtle_secondary())
        .indication(repose_material::ripple::default_ripple())
        .on_click(click))
    .child((
        Icon(icon).size(Sp(22.0)).color(colour::text_primary()),
        label,
        indicator,
    ))
}

pub(super) fn settings_menu(ui: Signal<CallUi>) -> View {
    let links = [
        (
            Sheet::Devices,
            icons::VOLUME,
            "Audio output",
            "Choose where call audio plays",
        ),
        (Sheet::Camera, icons::CAMERA, "Camera", "Control your video"),
        (
            Sheet::Layout,
            icons::GRID,
            "Preferences",
            "Call layout and reactions",
        ),
        (
            Sheet::Details,
            icons::INFO,
            "Connection details",
            "Call status and diagnostics",
        ),
    ];
    Column(Modifier::new().fill_max_width().gap(Dp(6.0))).with_children(
        links
            .into_iter()
            .map(|(page, icon, title, subtitle)| {
                let ui = ui.clone();
                action_row(
                    icon,
                    title,
                    subtitle,
                    Some(icons::CHEVRON_RIGHT),
                    move || show_sheet(&ui, page, Some(Sheet::Settings)),
                )
            })
            .collect(),
    )
}

pub(super) fn more_sheet(
    handle: &CallHandle,
    state: &CallState,
    ui: Signal<CallUi>,
    media: Option<Rc<dyn Fn(CallMedia, bool)>>,
) -> View {
    let raised = state
        .members
        .iter()
        .any(|member| member.is_local && member.hand_raised_at_ms.is_some());
    let sharing = state.local.is_screen_sharing;
    let share = media_action(handle, media, CallMedia::ScreenShare, !sharing);
    let share_ui = ui.clone();
    let hand_ui = ui.clone();
    let handle = handle.clone();
    Column(Modifier::new().fill_max_width().gap(Dp(6.0))).child((
        action_row(
            icons::SCREEN_SHARE,
            if sharing {
                text::STOP_SHARING
            } else {
                text::SHARE
            },
            if sharing {
                ""
            } else {
                "Share an app or your entire screen"
            },
            None,
            move || {
                show_sheet(&share_ui, Sheet::None, None);
                share();
            },
        ),
        action_row(
            icons::HAND,
            if raised {
                text::LOWER_HAND
            } else {
                text::RAISE_HAND
            },
            "",
            None,
            move || {
                show_sheet(&hand_ui, Sheet::None, None);
                let handle = handle.clone();
                spawn_detached(async move {
                    if let Err(error) = handle.set_hand_raised(!raised).await {
                        tracing::warn!("could not change raised hand: {error}");
                    }
                });
            },
        ),
        action_row(
            icons::REACTIONS,
            text::REACTIONS,
            "",
            Some(icons::CHEVRON_RIGHT),
            move || show_sheet(&ui, Sheet::Reactions, Some(Sheet::More)),
        ),
    ))
}

pub(super) fn reactions_sheet(handle: &CallHandle, ui: Signal<CallUi>) -> View {
    let reactions = [
        ("👍", "thumbsup"),
        ("🎉", "party"),
        ("👏", "clapping"),
        ("🥰", "heart"),
        ("😄", "laugh"),
        ("👋", "wave"),
        ("👌", "ok"),
        ("💡", "lightbulb"),
    ];
    Column(Modifier::new().fill_max_width().gap(Dp(8.0))).with_children(
        reactions
            .chunks(4)
            .map(|row| {
                Row(Modifier::new().fill_max_width().gap(Dp(8.0))).with_children(
                    row.iter()
                        .map(|&(emoji, name)| {
                            let handle = handle.clone();
                            let ui = ui.clone();
                            Button(
                                Modifier::new().weight(1.0).height(Dp(54.0)),
                                move || {
                                    show_sheet(&ui, Sheet::None, None);
                                    let handle = handle.clone();
                                    spawn_detached(async move {
                                        if let Err(error) = handle.send_reaction(emoji, name).await
                                        {
                                            tracing::warn!("could not send reaction: {error}");
                                        }
                                    });
                                },
                                ButtonConfig {
                                    container_color: Some(colour::subtle_secondary()),
                                    state_elevation: None,
                                    ..Default::default()
                                },
                                move || Text(emoji).size(Sp(24.0)),
                            )
                        })
                        .collect(),
                )
            })
            .collect(),
    )
}

pub(super) fn devices_sheet(controls: Option<AudioOutputControls>) -> View {
    let Some(controls) = controls else {
        return Text("Call audio follows your system’s current output.")
            .color(colour::text_secondary());
    };
    let list = controls.list.clone();
    let devices = (*remember(move || signal(list()))).clone();
    let error = (*remember(|| signal(None::<String>))).clone();
    let mut rows: Vec<_> = devices
        .get()
        .into_iter()
        .map(|device| {
            let controls = controls.clone();
            let devices = devices.clone();
            let error = error.clone();
            action_row(
                icons::VOLUME,
                device.name,
                if device.selected { "Selected" } else { "" },
                device.selected.then_some(icons::CHECK),
                move || {
                    error.set((controls.select)(device.id.clone()).err());
                    devices.set((controls.list)());
                },
            )
        })
        .collect();
    if let Some(error) = error.get() {
        rows.push(Text(error).color(colour::critical()));
    }
    Column(Modifier::new().fill_max_width().gap(Dp(6.0))).with_children(rows)
}

pub(super) fn camera_sheet(
    handle: &CallHandle,
    state: &CallState,
    media: Option<Rc<dyn Fn(CallMedia, bool)>>,
) -> View {
    let enabled = state.local.camera_enabled;
    action_row(
        if enabled {
            icons::CAMERA
        } else {
            icons::CAMERA_OFF
        },
        if enabled {
            "Turn camera off"
        } else {
            "Turn camera on"
        },
        if enabled {
            "Your video is visible to others"
        } else {
            "Your video is off"
        },
        None,
        media_action(handle, media, CallMedia::Camera, !enabled),
    )
}

pub(super) fn layout_sheet(ui: Signal<CallUi>) -> View {
    let grid = ui.get().grid;
    let hide = ui.get().hide_reactions;
    let spotlight_ui = ui.clone();
    let grid_ui = ui.clone();
    Column(Modifier::new().fill_max_width().gap(Dp(8.0))).child((
        Text("Layout")
            .size(Sp(13.0))
            .color(colour::text_secondary()),
        action_row(
            icons::SCREEN_SHARE,
            "Spotlight",
            "Give shared screens more room",
            (!grid).then_some(icons::CHECK),
            move || {
                spotlight_ui.set(CallUi {
                    grid: false,
                    ..spotlight_ui.get()
                });
            },
        ),
        action_row(
            icons::GRID,
            "Grid",
            "Give all tiles equal space",
            grid.then_some(icons::CHECK),
            move || {
                grid_ui.set(CallUi {
                    grid: true,
                    ..grid_ui.get()
                });
            },
        ),
        HorizontalDivider(Default::default()),
        action_row(
            icons::REACTIONS,
            "Show reactions",
            "Display emoji on participant tiles",
            (!hide).then_some(icons::CHECK),
            move || {
                ui.set(CallUi {
                    hide_reactions: !hide,
                    ..ui.get()
                });
            },
        ),
    ))
}

pub(super) fn connection_sheet(state: &CallState) -> View {
    let status = match state.connection {
        ConnectionState::Connected => "Connected",
        ConnectionState::Joining | ConnectionState::OpeningSlot => "Connecting",
        ConnectionState::Reconnecting => "Reconnecting",
        ConnectionState::Failed => "Connection failed",
        ConnectionState::Idle | ConnectionState::Ended => "Disconnected",
    };
    Column(Modifier::new().fill_max_width().gap(Dp(8.0))).child((
        Text(status).size(Sp(16.0)).color(colour::text_primary()),
        Text(participant_label(state))
            .size(Sp(13.0))
            .color(colour::text_secondary()),
        diagnostics(state),
    ))
}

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

pub(super) fn invite_sheet(url: Option<&str>) -> View {
    let Some(url) = url else {
        return UiBox(Modifier::new());
    };
    Column(
        Modifier::new()
            .fill_max_width()
            .gap(Dp(12.0))
            .align_items(AlignItems::CENTER),
    )
    .child((
        crate::qr::invite_qr(url, Dp(6.0)),
        Text(url.to_owned())
            .size(Sp(13.0))
            .color(colour::text_secondary()),
    ))
}

pub(super) fn reactions_sheet(handle: &CallHandle, state: &CallState, ui: Signal<CallUi>) -> View {
    let raised = state
        .members
        .iter()
        .any(|member| member.is_local && member.hand_raised_at_ms.is_some());
    let hand_ui = ui.clone();
    let hand_handle = handle.clone();
    let hand_row = action_row(
        icons::HAND,
        if raised {
            text::LOWER_HAND
        } else {
            text::RAISE_HAND
        },
        "",
        raised.then_some(icons::CHECK),
        move || {
            show_sheet(&hand_ui, Sheet::None, None);
            let handle = hand_handle.clone();
            spawn_detached(async move {
                if let Err(error) = handle.set_hand_raised(!raised).await {
                    tracing::warn!("could not change raised hand: {error}");
                }
            });
        },
    );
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
    let mut rows: Vec<View> = vec![hand_row];
    rows.extend(reactions.chunks(4).map(|row| {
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
                                if let Err(error) = handle.send_reaction(emoji, name).await {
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
    }));
    Column(Modifier::new().fill_max_width().gap(Dp(8.0))).with_children(rows)
}

pub(super) fn devices_sheet(controls: Option<AudioOutputControls>) -> View {
    let Some(controls) = controls else {
        return Text("Call audio follows your system’s current output.")
            .color(colour::text_secondary());
    };
    let devices = (controls.list)();
    // Re-remembered whenever the sheet reopens, so an old error is not shown.
    let error = (*repose_core::runtime::remember(|| signal(None::<String>))).clone();
    let mut rows: Vec<_> = devices
        .into_iter()
        .map(|device| {
            let controls = controls.clone();
            let error = error.clone();
            action_row(
                icons::VOLUME,
                device.name,
                if device.selected { "Selected" } else { "" },
                device.selected.then_some(icons::CHECK),
                move || {
                    error.set((controls.select)(device.id.clone()).err());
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

pub(super) fn tile_menu_sheet(
    handle: &CallHandle,
    state: &CallState,
    ui: Signal<CallUi>,
    switch_camera: Option<Rc<dyn Fn()>>,
    member_id: Option<&str>,
) -> View {
    use repose_material::material3::{Slider, SliderConfig};

    let Some(member_id) = member_id else {
        return UiBox(Modifier::new());
    };
    let Some(member) = state.members.iter().find(|m| m.member_id == member_id) else {
        return UiBox(Modifier::new());
    };
    let name = if member.is_local {
        text::YOU.to_owned()
    } else {
        short_user(&member.user_id)
    };
    let header = Text(name).size(Sp(15.0)).color(colour::text_primary());
    if member.is_local {
        let facing = match state.local.camera_facing {
            sages_call::CameraFacing::Front => "Front camera",
            sages_call::CameraFacing::Back => "Back camera",
        };
        return Column(Modifier::new().fill_max_width().gap(Dp(6.0))).child((
            header,
            match switch_camera {
                Some(switch) => {
                    let switch_ui = ui.clone();
                    action_row(icons::CAMERA, "Switch camera", facing, None, move || {
                        show_sheet(&switch_ui, Sheet::None, None);
                        switch();
                    })
                }
                None => Text("Camera switching is not available on this device.")
                    .size(Sp(14.0))
                    .color(colour::text_secondary()),
            },
        ));
    }
    let muted = state.playback_muted(member_id);
    let volume = state.playback_volume(member_id);
    let member_id = member_id.to_owned();
    let mute_ui = ui.clone();
    let mute_handle = handle.clone();
    let mute_member = member_id.clone();
    let mute_row = action_row(
        if muted { icons::MIC_OFF } else { icons::VOLUME },
        if muted {
            "Unmute for me"
        } else {
            "Mute for me"
        },
        "",
        muted.then_some(icons::CHECK),
        move || {
            show_sheet(&mute_ui, Sheet::None, None);
            let handle = mute_handle.clone();
            let member_id = mute_member.clone();
            spawn_detached(async move {
                if let Err(error) = handle.set_member_playback_muted(&member_id, !muted).await {
                    tracing::warn!("could not change playback mute: {error}");
                }
            });
        },
    );
    let volume_handle = handle.clone();
    let volume_member = member_id.to_owned();
    let volume_draft = (*repose_core::runtime::remember_with_key(
        format!("call:volume-draft:{member_id}"),
        || signal(volume),
    ))
    .clone();
    let volume_pending = std::sync::Arc::new(std::sync::Mutex::new(None::<f32>));
    let volume_in_flight = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let volume_row = Row(Modifier::new()
        .fill_max_width()
        .min_height(Dp(56.0))
        .padding(Dp(12.0))
        .gap(Dp(12.0))
        .align_items(AlignItems::CENTER))
    .child((
        Icon(icons::VOLUME)
            .size(Sp(22.0))
            .color(colour::text_primary()),
        Text("Volume").size(Sp(15.0)).color(colour::text_primary()),
        Slider(
            volume_draft.get(),
            (0.0, 1.0),
            Some(0.05),
            move |value| {
                volume_draft.set(value);
                *volume_pending.lock().expect("volume") = Some(value);
                if volume_in_flight.swap(true, std::sync::atomic::Ordering::AcqRel) {
                    return;
                }
                let handle = volume_handle.clone();
                let member_id = volume_member.clone();
                let pending = volume_pending.clone();
                let in_flight = volume_in_flight.clone();
                spawn_detached(async move {
                    loop {
                        let next = pending.lock().expect("volume").take();
                        let Some(value) = next else {
                            in_flight.store(false, std::sync::atomic::Ordering::Release);
                            if pending.lock().expect("volume").is_some()
                                && !in_flight
                                    .swap(true, std::sync::atomic::Ordering::AcqRel)
                            {
                                continue;
                            }
                            break;
                        };
                        if let Err(error) =
                            handle.set_member_playback_volume(&member_id, value).await
                        {
                            tracing::warn!("could not change playback volume: {error}");
                        }
                    }
                });
            },
            SliderConfig {
                modifier: Modifier::new().weight(1.0).min_width(Dp::ZERO),
                ..Default::default()
            },
        ),
    ));
    Column(Modifier::new().fill_max_width().gap(Dp(6.0))).child((header, mute_row, volume_row))
}

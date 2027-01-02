use super::*;

pub(super) fn sharing(state: &CallState, presentation: &CallPresentation<'_>) -> bool {
    state.local.is_screen_sharing
        || matches!(
            presentation.share.as_ref().map(|c| &c.state),
            Some(ShareState::Starting | ShareState::Sharing(_))
        )
}

pub(super) fn stop_share(
    handle: &CallHandle,
    presentation: &CallPresentation<'_>,
) -> impl Fn() + 'static {
    let controls = presentation.share.clone();
    let stop = media_action(
        handle,
        presentation.set_media.clone(),
        CallMedia::ScreenShare,
        false,
    );
    move || match &controls {
        Some(c) => (c.dispatch)(ShareAction::Stop),
        None => stop(),
    }
}

pub(super) fn banner(
    handle: &CallHandle,
    state: &CallState,
    presentation: &CallPresentation<'_>,
) -> View {
    let (label, action, failed) = match presentation.share.as_ref().map(|c| &c.state) {
        Some(ShareState::Starting) => ("Waiting for screen capture…".to_owned(), "Cancel", false),
        Some(ShareState::Sharing(name)) => (format!("Sharing: {name}"), "Stop", false),
        Some(ShareState::Failed(reason)) => (reason.clone(), "Dismiss", true),
        _ if state.local.is_screen_sharing => (text::SHARING_BANNER.to_owned(), "Stop", false),
        _ => return UiBox(Modifier::new()),
    };
    let stop = stop_share(handle, presentation);
    Center(Modifier::new().fill_max_width().padding(Dp(8.0))).child(
        Row(Modifier::new()
            .background(if failed {
                colour::subtle_primary()
            } else {
                colour::sharing_banner()
            })
            .clip_rounded(Dp(24.0))
            .max_width(Dp(360.0))
            .padding(Dp(8.0))
            .align_items(AlignItems::CENTER)
            .gap(Dp(10.0)))
        .child((
            Icon(if failed {
                icons::ERROR
            } else {
                icons::SCREEN_SHARE
            })
            .size(Sp(20.0))
            .color(if failed {
                colour::critical()
            } else {
                colour::text_primary()
            }),
            Text(label)
                .single_line()
                .size(Sp(14.0))
                .color(colour::text_primary())
                .modifier(Modifier::new().weight(1.0).min_width(Dp::ZERO)),
            Button(
                Modifier::new()
                    .background(colour::bar_background())
                    .clip_rounded(Dp(16.0))
                    .padding(Dp(8.0)),
                stop,
                ButtonConfig::default(),
                move || Text(action).size(Sp(14.0)).color(colour::text_primary()),
            ),
        )),
    )
}

#[derive(Clone, Copy)]
enum Tone {
    Normal,
    Off,
    Sharing,
    Leave,
}

fn tool(
    label: &str,
    description: &str,
    icon: Symbol,
    tone: Tone,
    wide: bool,
    click: impl Fn() + 'static,
) -> View {
    let (surface, ink) = match tone {
        Tone::Normal => (colour::subtle_primary(), colour::text_primary()),
        Tone::Off => (
            colour::control_active_background(),
            colour::control_active_content(),
        ),
        Tone::Sharing => (colour::sharing_banner(), colour::text_primary()),
        Tone::Leave => (colour::hang_up(), colour::text_primary()),
    };
    let size = if wide {
        (Dp(68.0), Dp(60.0))
    } else {
        (Dp(48.0), Dp(48.0))
    };
    let mut children = vec![Icon(icon).size(Sp(22.0)).color(ink)];
    if wide {
        children.push(
            Text(label.to_owned())
                .size(Sp(12.0))
                .color(ink)
                .single_line(),
        );
    }
    Column(
        Modifier::new()
            .required_size(size.0, size.1)
            .clip_rounded(if wide { Dp(14.0) } else { Dp(24.0) })
            .background(surface)
            .gap(Dp(3.0))
            .align_items(AlignItems::CENTER)
            .justify_content(JustifyContent::CENTER)
            .semantics(
                repose_core::Semantics::new(repose_core::Role::Button)
                    .with_label(description.to_owned()),
            )
            .indication(repose_material::ripple::default_ripple())
            .clickable()
            .on_click(click),
    )
    .with_children(children)
}

pub(super) fn controls(
    handle: &CallHandle,
    state: &CallState,
    ui: Signal<CallUi>,
    presentation: &CallPresentation<'_>,
) -> View {
    let width = repose_core::locals::get_window_container_width();
    let wide = width >= 640.0;
    let mic = state.local.microphone_enabled;
    let video = state.local.camera_enabled;
    let media = presentation.set_media.clone();
    let mut actions = vec![
        tool(
            if mic { "Mute" } else { "Unmute" },
            if mic { text::LABEL } else { text::UNMUTE },
            if mic { icons::MIC } else { icons::MIC_OFF },
            if mic { Tone::Normal } else { Tone::Off },
            wide,
            media_action(handle, media.clone(), CallMedia::Microphone, !mic),
        ),
        tool(
            if video { "Stop video" } else { "Video" },
            if video {
                text::STOP_VIDEO
            } else {
                text::START_VIDEO
            },
            if video {
                icons::CAMERA
            } else {
                icons::CAMERA_OFF
            },
            if video { Tone::Normal } else { Tone::Off },
            wide,
            media_action(handle, media.clone(), CallMedia::Camera, !video),
        ),
    ];
    if sharing(state, presentation) {
        actions.push(tool(
            "Stop",
            text::STOP_SHARING,
            icons::STOP_SHARING,
            Tone::Sharing,
            wide,
            stop_share(handle, presentation),
        ));
    } else if let Some(controls) = &presentation.share {
        let dispatch = controls.dispatch.clone();
        let ui = ui.clone();
        actions.push(tool(
            "Share",
            text::SHARE,
            icons::SCREEN_SHARE,
            Tone::Normal,
            wide,
            move || {
                dispatch(ShareAction::List);
                show_sheet(&ui, Sheet::Share, None);
            },
        ));
    } else if media.is_some() {
        actions.push(tool(
            "Share",
            text::SHARE,
            icons::SCREEN_SHARE,
            Tone::Normal,
            wide,
            media_action(handle, media, CallMedia::ScreenShare, true),
        ));
    }
    let open = |sheet| {
        let ui = ui.clone();
        move || show_sheet(&ui, sheet, None)
    };
    if wide {
        actions.push(tool(
            "People",
            "Participants",
            icons::GROUP,
            Tone::Normal,
            true,
            open(Sheet::Participants),
        ));
    }
    if width >= 360.0 {
        actions.push(tool(
            "React",
            text::REACTIONS,
            icons::REACTIONS,
            Tone::Normal,
            wide,
            open(Sheet::Reactions),
        ));
    }
    if width >= 430.0 && presentation.audio_output.is_some() {
        actions.push(tool(
            "Audio",
            "Audio output",
            icons::VOLUME,
            Tone::Normal,
            wide,
            open(Sheet::Devices),
        ));
    }
    actions.push(tool(
        "More",
        "More call options",
        icons::MORE,
        Tone::Normal,
        wide,
        open(Sheet::Settings),
    ));
    let leave = handle.clone();
    let stop = stop_share(handle, presentation);
    let active = sharing(state, presentation);
    actions.push(tool(
        "Leave",
        text::HANG_UP,
        icons::HANG_UP,
        Tone::Leave,
        wide,
        move || {
            if active {
                stop();
            }
            let leave = leave.clone();
            spawn_detached(async move {
                let _ = leave.leave().await;
            });
        },
    ));
    let gap =
        ((width - 24.0 - actions.len() as f32 * 48.0) / (actions.len() - 1) as f32).clamp(2.0, 8.0);
    Center(Modifier::new().fill_max_width().padding(Dp(14.0))).child(
        Row(Modifier::new()
            .gap(Dp(gap))
            .background(colour::subtle_secondary())
            .padding(Dp(8.0))
            .clip_rounded(if wide { Dp(22.0) } else { Dp(36.0) }))
        .with_children(actions),
    )
}

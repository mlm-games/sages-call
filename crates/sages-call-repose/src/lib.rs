//! The Sages call screen, as Repose views.
//!
//! The video tile is Repose's own raw-wgpu seam — a
//! `repose_render_wgpu::Callback` payload placed by `repose_canvas::Embedded` —
//! so this crate adds no view type to Repose and forks no renderer. What it does
//! add is the part Repose deliberately does not have: the I420 upload path, the
//! aspect fit, and the report from the painted rect back to the media engine.
//!
//! One caveat that is a product decision, not a code one: a standalone Repose
//! Android runner is not proof that this surface embeds inside Sages' Compose
//! `Activity`. Both need proving separately.

pub mod devices;
pub mod icons;
pub mod qr;
pub mod screen;
pub mod tokens;
pub mod video_tile;

pub use screen::{
    AudioOutput, AudioOutputControls, CallMedia, CallPresentation, ConnectingCall, ShareAction,
    ShareControls, ShareSource, ShareSourceKind, ShareState, call_screen, call_screen_avatar_only,
    call_screen_with_local_preview, connecting_call_screen, minimize_active_call,
    reset_active_call_ui, room_call_screen,
};
pub use video_tile::{
    Report, VideoTileCallback, fit_rect as fit_video, payload, placeholder_colour, preview_tile,
    render_hint,
};

/// Fit a video rect inside a tile rect. See [`video_tile::fit_rect`].
pub fn fit(video: repose_core::Rect, tile: repose_core::Rect, fill: bool) -> repose_core::Rect {
    video_tile::fit_rect(video, tile, fill)
}

use sages_call::{CallHandle, TileKind};

/// A call screen over a handle.
///
/// The handle carries the call; this carries only the presentation. A Repose
/// runner supplies the loop.
#[cfg(not(target_os = "android"))]
pub fn run_desktop(handle: CallHandle) -> anyhow::Result<()> {
    use repose_core::RenderContext;
    use repose_core::runtime::Scheduler;
    use repose_platform::{AppConfig, run_desktop_app_with_config};

    let mut config = AppConfig::default();
    config.window_title = "Sages call".to_owned();
    config.enable_inspector = cfg!(debug_assertions);
    run_desktop_app_with_config(
        move |_scheduler: &mut Scheduler, _context: &RenderContext| call_screen(handle.clone()),
        config,
    )
}

/// The same screen on Android, from a `winit` native activity.
///
/// The `android_main` symbol is the `winit` entry point; Sages' Kotlin side has
/// no special knowledge of Repose beyond loading the library and letting the
/// activity be found.
#[cfg(target_os = "android")]
pub fn run_android(
    app: winit::platform::android::activity::AndroidApp,
    handle: CallHandle,
) -> anyhow::Result<()> {
    use repose_core::RenderContext;
    use repose_core::runtime::Scheduler;
    use repose_platform::android::{AndroidOptions, run_android_app_with_options};

    run_android_app_with_options(
        app,
        move |_scheduler: &mut Scheduler, _context: &RenderContext| call_screen(handle.clone()),
        AndroidOptions {
            // Frames arrive from the call, so a static repaint would be a redraw
            // loop with nothing to draw. The call's redraw closure asks for one.
            continuous_redraw: false,
            ..AndroidOptions::default()
        },
    )
}

/// The tile kinds a call can render, so a host can pre-size its layouts.
pub fn tile_kinds() -> [TileKind; 2] {
    TileKind::ALL
}

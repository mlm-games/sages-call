//! `call-lab`: the Mages call screen with no server, no SFU and no C++ toolchain.
//!
//! This is milestone 0, and its job is to make every renderer question
//! answerable without a homeserver: is the I420 upload right, does the generation
//! skip actually skip, is the aspect fit right, does the rank order survive, does
//! a tile report its painted size, does an audio-only participant still get a
//! tile.
//!
//! The fake backend is not a stub: it is the production actor, fed a local
//! roster. A bug found here is a real bug, and swapping in `matrixrtc` changes
//! what feeds the actor rather than the actor itself.

use std::sync::Arc;

use mages_call::{FakeConfig, NullAudioSink};

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            std::env::var("RUST_LOG").unwrap_or_else(|_| "mages_call=debug".to_owned()),
        )
        .init();

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;

    let handle = runtime.block_on(open())?;
    mages_call_repose::run_desktop(handle)
}

async fn open() -> anyhow::Result<mages_call::CallHandle> {
    let runtime = tokio::runtime::Handle::current();
    let config = FakeConfig {
        members: 4,
        // One member shares a screen, so the two-tiles-per-person layout is
        // exercised. One of the rest has no camera, so the avatar path is too.
        screen_sharer: true,
        width: 640,
        height: 360,
        fps: 30,
        publish_camera: true,
    };
    let sink = Arc::new(NullAudioSink::default());
    let handle = mages_call::open_fake_call(runtime, config, sink).await?;
    report_lifecycle(handle.clone());
    Ok(handle)
}

/// Report the app as foregrounded, so the tiles keep asking for detail and the
/// constraint path is visible rather than short-circuited.
///
/// A real host reports this from its lifecycle callbacks; toggling it here would
/// be how you watch a tile's simulcast layer drop when the window is hidden.
fn report_lifecycle(handle: mages_call::CallHandle) {
    let runtime = tokio::runtime::Handle::current();
    runtime.spawn(async move {
        handle.set_lifecycle(mages_call::SessionLifecycle {
            foreground_service: true,
            app_in_foreground: true,
            screen_off: false,
            network_changed: false,
        });
        // Nothing further to report; the task ends so it does not spin.
    });
}

//! The renderer's decisions that no GPU is present to verify: the aspect fit, the
//! render hint a painted rect produces, and the placeholder colour.
//!
//! The pixel path itself is verified by `call-lab` against a real GPU. What is
//! checked here is the arithmetic, because it is where the silent bugs are: a fit
//! that letterboxes a screen share, or a hint that asks for 0x0, looks like a
//! network problem rather than a maths one.

use repose_core::Rect;
use sages_call_repose::render_hint;

fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect { x, y, w, h }
}

#[test]
fn a_wide_video_in_a_square_tile_letterboxes() {
    // Contain, not cover: a 4:3 camera in a square tile gets bars above and below
    // rather than having the top of somebody's head cropped off.
    let tile = rect(0.0, 0.0, 400.0, 400.0);
    let video = rect(0.0, 0.0, 640.0, 480.0);
    let fitted = sages_call_repose::fit(video, tile, false);

    assert_eq!(fitted.w, tile.w, "the video fills the tile's width");
    assert!(fitted.h < tile.h, "and is shorter than the tile");
    assert_eq!(fitted.h, 400.0 * 480.0 / 640.0);
    assert!((fitted.x - tile.x).abs() < 0.01, "no horizontal bar");
    assert!(
        (fitted.y - (tile.y + (tile.h - fitted.h) / 2.0)).abs() < 0.01,
        "and is centred vertically"
    );
}

#[test]
fn a_tall_video_in_a_wide_tile_pillboxes() {
    let tile = rect(0.0, 0.0, 800.0, 400.0);
    let video = rect(0.0, 0.0, 480.0, 640.0);
    let fitted = sages_call_repose::fit(video, tile, false);

    assert_eq!(fitted.h, tile.h, "the video fills the tile's height");
    assert!(fitted.w < tile.w);
    assert_eq!(fitted.w, 400.0 * 480.0 / 640.0);
    assert!((fitted.x - (tile.x + (tile.w - fitted.w) / 2.0)).abs() < 0.01);
}

#[test]
fn a_share_fills_its_tile() {
    // A screen is already the shape it is being shown at; letterboxing wastes most
    // of the tile and makes a shared window unreadable.
    let tile = rect(0.0, 0.0, 400.0, 400.0);
    let video = rect(0.0, 0.0, 1920.0, 1080.0);
    let filled = sages_call_repose::fit(video, tile, true);

    assert!(filled.w >= tile.w, "a cover overflows the tile's width");
    assert_eq!(filled.h, tile.h);
    // Symmetric overflow: it clips the same amount on both sides rather than
    // lopping off the top of the shared window.
    assert!(
        (filled.x - (tile.x - (filled.w - tile.w) / 2.0)).abs() < 0.01,
        "overflow is centred"
    );
}

#[test]
fn a_fit_never_leaves_its_tile() {
    // Whatever the aspect ratio, the result must be inside the tile. A rect that
    // escapes its parent clips against the wrong scissor and shows a neighbouring
    // tile's pixels.
    let tile = rect(10.0, 20.0, 640.0, 360.0);
    for (w, h) in [
        (640.0, 360.0),
        (1920.0, 1080.0),
        (480.0, 640.0),
        (1.0, 1000.0),
        (1000.0, 1.0),
        (321.0, 241.0),
    ] {
        let fitted = sages_call_repose::fit(rect(0.0, 0.0, w, h), tile, false);
        assert!(
            fitted.x >= tile.x - 0.01 && fitted.y >= tile.y - 0.01,
            "{w}x{h} escaped the top-left"
        );
        assert!(
            fitted.x + fitted.w <= tile.x + tile.w + 0.01
                && fitted.y + fitted.h <= tile.y + tile.h + 0.01,
            "{w}x{h} escaped the bottom-right: {fitted:?} inside {tile:?}"
        );
    }
}

#[test]
fn an_unmeasured_tile_is_the_tile_itself() {
    // A zero-sized video rect during first layout must not produce a
    // divide-by-zero NaN rect, which propagates into the scissor and blanks the
    // whole tile.
    let tile = rect(5.0, 6.0, 100.0, 50.0);
    let fitted = sages_call_repose::fit(rect(0.0, 0.0, 0.0, 0.0), tile, false);
    assert_eq!(fitted, tile);
}

#[test]
fn a_painted_rect_becomes_a_physical_pixel_hint() {
    // The engine's simulcast selection is in physical pixels. A dp-sized hint
    // would ask for a third of the pixels a 3x-DPI display needs.
    let hint = render_hint(rect(0.0, 0.0, 640.0, 360.0), false);
    assert_eq!(hint.width_px, 640);
    assert_eq!(hint.height_px, 360);
    assert!(hint.visible);
    assert!(!hint.low_bandwidth);
}

#[test]
fn an_unmeasured_tile_asks_for_nothing() {
    // Before the first layout pass there is no size. Asking for a 0x0 simulcast
    // layer is worse than asking for none.
    let hint = render_hint(rect(0.0, 0.0, 0.0, 0.0), false);
    assert!(!hint.visible);
    assert_eq!(hint.width_px, 0);
    assert_eq!(hint.height_px, 0);
}

#[test]
fn a_bandwidth_saver_hint_is_still_enabled() {
    // Low bandwidth pauses video, never the stream: audio must survive it, or
    // "saving bandwidth" silences the call.
    let hint = render_hint(rect(0.0, 0.0, 320.0, 180.0), true);
    assert!(hint.low_bandwidth);
    let constraints = hint.constraints();
    assert!(constraints.enabled);
    assert!(!constraints.visible);
    assert!(constraints.low_bandwidth);
}

#[test]
fn a_tile_keeps_its_colour_across_recomposition() {
    // The placeholder must be stable per member, or a tile changes colour every
    // time the state updates and the grid looks like it is flickering.
    let first = sages_call_repose::placeholder_colour("!abc:example.org");
    for _ in 0..8 {
        assert_eq!(
            sages_call_repose::placeholder_colour("!abc:example.org"),
            first
        );
    }
    assert_ne!(
        sages_call_repose::placeholder_colour("!other:example.org"),
        first,
        "different members get different placeholders, so a mis-keyed tile is visible"
    );
}

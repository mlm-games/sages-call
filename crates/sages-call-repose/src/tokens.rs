//! Element Call design tokens, shared by the lobby and the in-call UI.
//!
//! Values come from Element Call's Android `ElementCallColors.kt` and web
//! Compound dark theme. Keeping them here means the two call surfaces cannot
//! drift into two slightly different greys.

use repose_core::Color;

pub mod colour {
    use super::Color;

    pub fn canvas() -> Color {
        Color::from_rgb(0x10, 0x13, 0x17)
    }

    pub fn subtle_primary() -> Color {
        Color::from_rgb(0x26, 0x28, 0x2D)
    }

    pub fn subtle_secondary() -> Color {
        Color::from_rgb(0x1D, 0x1F, 0x24)
    }

    pub fn bar_background() -> Color {
        Color::from_rgb(0x15, 0x19, 0x1E)
    }

    pub fn text_primary() -> Color {
        Color::from_rgb(0xEB, 0xEE, 0xF2)
    }

    pub fn text_secondary() -> Color {
        Color::from_rgb(0x80, 0x89, 0x94)
    }

    pub fn critical() -> Color {
        Color::from_rgb(0xFD, 0x3E, 0x3C)
    }

    pub fn accent() -> Color {
        Color::from_rgb(0x12, 0x9A, 0x78)
    }

    pub fn hang_up() -> Color {
        Color::from_rgb(0xE5, 0x48, 0x4D)
    }

    pub fn sharing_accent() -> Color {
        Color::from_rgb(0x25, 0xB3, 0x9A)
    }

    pub fn sharing_banner() -> Color {
        Color::from_rgb(0x0F, 0x7B, 0x6C)
    }

    pub fn control_active_background() -> Color {
        Color::from_rgb(0xFF, 0xFF, 0xFF)
    }

    pub fn control_active_content() -> Color {
        Color::from_rgb(0x10, 0x13, 0x17)
    }

    pub fn control_border() -> Color {
        Color::from_rgb(0x3C, 0x3F, 0x44)
    }

    pub fn scrim() -> Color {
        Color(0x15, 0x19, 0x1E, 0xCC)
    }

    pub fn speaking_start() -> Color {
        Color::from_rgb(0x0D, 0x5C, 0xBD)
    }

    pub fn speaking_end() -> Color {
        Color::from_rgb(0x0D, 0xBD, 0xA8)
    }

    pub fn raised_hand_start() -> Color {
        Color::from_rgb(0xDC, 0x67, 0x00)
    }

    pub fn raised_hand_end() -> Color {
        Color::from_rgb(0xF1, 0xBD, 0x00)
    }

    pub fn avatar_palette(index: usize) -> Color {
        match index % 6 {
            0 => Color::from_rgb(0x0B, 0x6F, 0x7A),
            1 => Color::from_rgb(0x7A, 0x3F, 0x0B),
            2 => Color::from_rgb(0x6B, 0x2F, 0xA3),
            3 => Color::from_rgb(0x0B, 0x5C, 0x3F),
            4 => Color::from_rgb(0x8A, 0x1C, 0x3F),
            _ => Color::from_rgb(0x2F, 0x4F, 0xA3),
        }
    }
}

pub mod size {
    use repose_core::Dp;

    pub const CONTROL: Dp = Dp(48.0);
    pub const CONTROL_GAP: Dp = Dp(8.0);
    pub const PILL_PADDING: Dp = Dp(8.0);
    pub const BAR_VERTICAL_PADDING: Dp = Dp(14.0);
    pub const CONTROLS_HEIGHT: Dp = Dp(92.0);
    pub const TOP_BAR_HEIGHT: Dp = Dp(56.0);
    pub const TOP_BAR_BUTTON: Dp = Dp(52.0);
    pub const TILE_SPACING: Dp = Dp(16.0);
    pub const TILE_RADIUS: Dp = Dp(16.0);
    pub const FLOATING_RADIUS: Dp = Dp(12.0);
    pub const SPEAKING_RING: Dp = Dp(4.0);
    pub const RAISED_HAND_BADGE: Dp = Dp(28.0);
    pub const AVATAR_TILE: Dp = Dp(52.0);
    pub const AVATAR_SPOTLIGHT: Dp = Dp(96.0);
    pub const DIALOG_RADIUS: Dp = Dp(16.0);
    pub const DEVICE_MENU_WIDTH: Dp = Dp(296.0);
}

pub mod text {
    pub const LABEL: &str = "Mute microphone";
    pub const UNMUTE: &str = "Unmute microphone";
    pub const START_VIDEO: &str = "Start video";
    pub const STOP_VIDEO: &str = "Stop video";
    pub const SHARE: &str = "Share screen";
    pub const STOP_SHARING: &str = "Stop sharing screen";
    pub const SHARING_BANNER: &str = "You're sharing your screen";
    pub const HANG_UP: &str = "Hang up";
    pub const SETTINGS: &str = "Settings";
    pub const REACTIONS: &str = "Reactions";
    pub const RAISE_HAND: &str = "Raise hand";
    pub const LOWER_HAND: &str = "Lower hand";
    pub const RECONNECTING: &str = "Reconnecting…";
    pub const CONNECTING: &str = "Connecting…";
    pub const JOIN_CALL: &str = "Join call";
    pub const YOU: &str = "You";
    pub const WAITING: &str = "Waiting for others…";
    pub const SHARE_FAILED: &str = "Could not start screen sharing";
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn element_call_palette_matches_reference() {
        assert_eq!(colour::canvas(), Color(0x10, 0x13, 0x17, 0xFF));
        assert_eq!(colour::hang_up(), Color(0xE5, 0x48, 0x4D, 0xFF));
        assert_eq!(colour::accent(), Color(0x12, 0x9A, 0x78, 0xFF));
    }

    #[test]
    fn control_metrics_match_reference() {
        assert_eq!(size::CONTROL.0, 48.0);
        assert_eq!(size::CONTROLS_HEIGHT.0, 92.0);
        assert_eq!(size::TOP_BAR_HEIGHT.0, 56.0);
    }
}

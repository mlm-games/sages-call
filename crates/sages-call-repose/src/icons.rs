//! Material Symbols codepoints used by the call UI.
//!
//! Sages already ships the font that contains these glyphs; declaring the
//! codepoints here keeps sages-call independent of the Sages app's symbol
//! table while rendering identical icons.

use repose_material::Symbol;

pub const MIC: Symbol = Symbol::new("mic", '\u{E31D}');
pub const MIC_OFF: Symbol = Symbol::new("mic_off", '\u{E02B}');
pub const CAMERA: Symbol = Symbol::new("videocam", '\u{E04B}');
pub const CAMERA_OFF: Symbol = Symbol::new("videocam_off", '\u{E04C}');
pub const SCREEN_SHARE: Symbol = Symbol::new("screen_share", '\u{E0E2}');
pub const STOP_SHARING: Symbol = Symbol::new("stop_screen_share", '\u{E0E3}');
pub const GROUP: Symbol = Symbol::new("group", '\u{E7EF}');
pub const WINDOW: Symbol = Symbol::new("web_asset", '\u{E069}');
pub const EXIT_FULLSCREEN: Symbol = Symbol::new("fullscreen_exit", '\u{E5D1}');
pub const HANG_UP: Symbol = Symbol::new("call_end", '\u{F0BC}');
pub const SETTINGS: Symbol = Symbol::new("settings", '\u{E8B8}');
pub const CLOSE: Symbol = Symbol::new("close", '\u{E5CD}');
pub const CHEVRON_RIGHT: Symbol = Symbol::new("chevron_right", '\u{E5CC}');
pub const MORE: Symbol = Symbol::new("more_horiz", '\u{E5D3}');
pub const PERSON: Symbol = Symbol::new("person", '\u{F0D3}');
pub const VOLUME: Symbol = Symbol::new("volume_up", '\u{E050}');
pub const HEADPHONES: Symbol = Symbol::new("headphones", '\u{E310}');
pub const ERROR: Symbol = Symbol::new("error", '\u{F8B6}');
pub const BACK: Symbol = Symbol::new("arrow_back", '\u{E5C4}');
pub const GRID: Symbol = Symbol::new("grid_view", '\u{E9B0}');
pub const CHECK: Symbol = Symbol::new("check", '\u{E5CA}');
pub const INFO: Symbol = Symbol::new("info", '\u{E88E}');
pub const HAND: Symbol = Symbol::new("back_hand", '\u{E764}');
pub const REACTIONS: Symbol = Symbol::new("add_reaction", '\u{E1D3}');

pub const MINIMIZE: Symbol = Symbol::new("keyboard_arrow_down", '\u{E313}');
pub const INVITE: Symbol = Symbol::new("person_add", '\u{EA4D}');

pub const FULLSCREEN: Symbol = Symbol::new("fullscreen", '\u{E5D0}');

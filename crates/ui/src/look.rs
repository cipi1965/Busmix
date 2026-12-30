//! Colours and sizes, from the design (FigCraft, "Version 2 - dynamic").

pub const WINDOW: u32 = 0x17181b;
pub const TITLE_BAR: u32 = 0x1d1f23;
pub const STRIP: u32 = 0x222428;
pub const POPUP: u32 = 0x2a2d33;
pub const POPUP_BORDER: u32 = 0x454a54;
pub const HIGHLIGHT: u32 = 0x3a3e47;
pub const BUTTON: u32 = 0x2e3138;
pub const LINE: u32 = 0x3a3e47;
pub const TRACK: u32 = 0x0f1012;
pub const TEXT: u32 = 0xecedef;
pub const SECONDARY: u32 = 0xa3a7af;
/// What a colour's button has as text
pub const PHYSICAL: (u32, u32) = (0x5aa9ff, 0x0b1725);
pub const VIRTUAL: (u32, u32) = (0xb79cff, 0x181029);
/// What a route's button has beyond its level: the colour over a strip, at 72%
pub fn dimmed(colour: u32) -> u32 {
    let part = |shift: u32| {
        let (over, under) = ((colour >> shift) & 0xff, (STRIP >> shift) & 0xff);
        ((over * 72 + under * 28 + 50) / 100) << shift
    };
    part(16) | part(8) | part(0)
}
pub const MUTED: (u32, u32) = (0xd93a40, 0xffffff);
pub const SOLOED: (u32, u32) = (0xf2c14b, 0x241a00);
pub const METER: [u32; 3] = [0x3fb984, 0xf2c14b, 0xe5484d];
/// Of the equalizer's bands, from low to high
pub const BANDS: [u32; 6] = [0xf0787c, 0xf2a04b, 0xe6d04f, 0x4fc98f, 0x5aa9ff, 0xb79cff];
pub const PROBLEM: u32 = 0xff8a8e;
pub const KNOB: u32 = 0xd5d8dd;

pub const STRIP_WIDTH: f32 = 156.0;
pub const STRIP_HEIGHT: f32 = 540.0;
/// The length of a fader's path
pub const TRAVEL: f32 = 235.0;
pub const KNOB_HEIGHT: f32 = 24.0;
/// What can't be chosen now
pub const OFF: u32 = 0x6b707b;
/// What effects that are on look like
pub const LIT: (u32, u32) = (0xd5d8dd, 0x17181b);

/// The width of a route's button, which is also the length of its volume
pub const ROUTE_WIDTH: f32 = 72.0;
/// The length of a source's volume
pub const VOLUME: f32 = 44.0;

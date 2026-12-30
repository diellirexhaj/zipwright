//! Colours, type and sizes. Greys for everything that can be used, one yellow-green for what is
//! chosen, and strong colours only where they are data.

use egui::{Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Shadow, Stroke, TextStyle, Vec2};
use std::sync::Arc;

const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

/// Between the panels.
pub const G0: Color32 = rgb(0x131313);
pub const G1: Color32 = rgb(0x1d1d1d);
pub const G2: Color32 = rgb(0x262626);
pub const G3: Color32 = rgb(0x313131);
pub const G4: Color32 = rgb(0x3e3e3e);
pub const LINE: Color32 = rgb(0x2f2f2f);
pub const HOVER: Color32 = rgb(0x252525);
pub const POPUP: Color32 = rgb(0x2a2a2a);
pub const EDGE: Color32 = rgb(0x474747);
pub const INK: Color32 = rgb(0xe4e4e4);
pub const MID: Color32 = rgb(0xaeaeae);
pub const LOW: Color32 = rgb(0x949494);
pub const ACCENT: Color32 = rgb(0xcfe35a);
/// Behind the switch that is on, with `ON_LIGHT` as the colour of its text.
pub const LIGHT: Color32 = rgb(0xd9d9d9);
pub const ON_LIGHT: Color32 = rgb(0x161616);
pub const WARN: Color32 = rgb(0xf0b45a);
pub const BAD: Color32 = rgb(0xf0836e);

/// `a` with a share of `b`
pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let m = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round() as u8;
    Color32::from_rgb(m(a.r(), b.r()), m(a.g(), b.g()), m(a.b(), b.b()))
}

const MEDIUM: &str = "medium";

pub fn text() -> FontId {
    FontId::new(12.0, FontFamily::Proportional)
}

pub fn medium() -> FontId {
    FontId::new(12.0, FontFamily::Name(MEDIUM.into()))
}

pub fn mono() -> FontId {
    FontId::new(11.0, FontFamily::Monospace)
}

pub fn big() -> FontId {
    FontId::new(15.0, FontFamily::Monospace)
}

pub fn title() -> FontId {
    FontId::new(22.0, FontFamily::Name(MEDIUM.into()))
}

pub const ROW: f32 = 21.0;

fn fonts() -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    let mut add = |name: &str, bytes: &'static [u8]| {
        fonts.font_data.insert(name.into(), Arc::new(FontData::from_static(bytes)));
    };
    add("inter", include_bytes!("../assets/Inter-Regular.ttf"));
    add(MEDIUM, include_bytes!("../assets/Inter-Medium.ttf"));
    fonts.families.insert(FontFamily::Proportional, vec!["inter".into(), "Hack".into()]);
    fonts.families.insert(FontFamily::Name(MEDIUM.into()), vec![MEDIUM.into(), "inter".into(), "Hack".into()]);
    fonts.families.insert(FontFamily::Monospace, vec!["Hack".into(), "inter".into()]);
    fonts
}

pub fn install(ctx: &egui::Context) {
    ctx.set_fonts(fonts());
    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|style| {
        style.text_styles = [
            (TextStyle::Small, FontId::new(11.0, FontFamily::Proportional)),
            (TextStyle::Body, text()),
            (TextStyle::Button, text()),
            (TextStyle::Monospace, mono()),
            (TextStyle::Heading, medium()),
        ]
        .into();
        let s = &mut style.spacing;
        s.item_spacing = Vec2::ZERO;
        s.button_padding = Vec2::new(8.0, 1.0);
        s.interact_size = Vec2::new(20.0, 19.0);
        s.menu_margin = Margin::symmetric(0, 4);
        s.window_margin = Margin::same(0);
        s.scroll.bar_width = 8.0;
        s.scroll.floating = true;
        s.scroll.floating_width = 4.0;
        s.scroll.foreground_color = false;
        style.animation_time = 0.0;
        style.interaction.selectable_labels = false;
        style.interaction.tooltip_delay = 0.4;
        let v = &mut style.visuals;
        v.dark_mode = true;
        v.window_fill = POPUP;
        v.panel_fill = G0;
        v.extreme_bg_color = G0;
        v.faint_bg_color = G2;
        v.selection.bg_fill = Color32::from_rgb(0x4c, 0x55, 0x1c);
        v.selection.stroke = Stroke::new(1.0, INK);
        v.window_stroke = Stroke::new(1.0, EDGE);
        v.window_shadow = Shadow { offset: [0, 4], blur: 14, spread: 0, color: Color32::from_black_alpha(110) };
        v.popup_shadow = v.window_shadow;
        // A blinking cursor would wake the window twice a second.
        v.text_cursor.blink = false;
        v.text_cursor.stroke = Stroke::new(1.5, ACCENT);
        let round = CornerRadius::ZERO;
        v.window_corner_radius = round;
        v.menu_corner_radius = round;
        let w = &mut v.widgets;
        for (state, fill, line, ink) in [
            (&mut w.noninteractive, G1, LINE, MID),
            (&mut w.inactive, G3, LINE, INK),
            (&mut w.hovered, G4, EDGE, INK),
            (&mut w.active, G4, ACCENT, INK),
            (&mut w.open, G4, EDGE, INK),
        ] {
            state.bg_fill = fill;
            state.weak_bg_fill = fill;
            state.bg_stroke = Stroke::new(1.0, line);
            state.fg_stroke = Stroke::new(1.0, ink);
            state.corner_radius = round;
            state.expansion = 0.0;
        }
    });
}

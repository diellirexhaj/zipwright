//! Rows, tables, buttons and switches, all drawn the same way.

use crate::theme::*;
use egui::{Align, Align2, Color32, FontId, Galley, Layout, Painter, Pos2, Rect, Response, Role, Sense, Stroke, Ui, UiBuilder, WidgetInfo, pos2, vec2};
use std::sync::Arc;

pub fn galley(p: &Painter, text: &str, font: FontId, color: Color32) -> Arc<Galley> {
    p.layout_no_wrap(text.to_string(), font, color)
}

/// Text with its middle at the height of `at`. Returns its width.
pub fn write(p: &Painter, at: Pos2, align: Align, text: &str, font: FontId, color: Color32) -> f32 {
    let a = match align {
        Align::Min => Align2::LEFT_CENTER,
        Align::Center => Align2::CENTER_CENTER,
        Align::Max => Align2::RIGHT_CENTER,
    };
    p.text(at, a, text, font, color).width()
}

/// The start of a text that has to fit into a width, with "…" where it was cut.
pub fn fitted(p: &Painter, text: &str, font: FontId, width: f32) -> String {
    if galley(p, text, font.clone(), INK).size().x <= width {
        return text.to_string();
    }
    let all: Vec<char> = text.chars().collect();
    let (mut lo, mut hi) = (0, all.len());
    while lo + 1 < hi {
        let m = (lo + hi) / 2;
        let t: String = all[..m].iter().chain(&['…']).collect();
        if galley(p, &t, font.clone(), INK).size().x <= width { lo = m } else { hi = m }
    }
    all[..lo].iter().chain(&['…']).collect()
}

/// A value and its unit in a quieter grey, ending at `right`.
pub fn value(p: &Painter, right: Pos2, text: &str, unit: &str, color: Color32) -> f32 {
    let mut x = right.x;
    if !unit.is_empty() {
        x -= write(p, pos2(x, right.y), Align::Max, unit, mono(), LOW) + 6.0;
    }
    x -= write(p, pos2(x, right.y), Align::Max, text, mono(), color);
    right.x - x
}

/// A panel at a place of the window.
pub fn dock<R>(ui: &mut Ui, rect: Rect, name: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    ui.painter().rect_filled(rect, 0.0, G1);
    let mut child = ui.new_child(UiBuilder::new().id_salt(name).max_rect(rect).layout(Layout::top_down(Align::Min)));
    child.set_clip_rect(rect.intersect(ui.clip_rect()));
    add(&mut child)
}

pub fn strip(ui: &mut Ui, height: f32, sense: Sense) -> (Rect, Response) {
    ui.allocate_exact_size(vec2(ui.available_width(), height), sense)
}

/// The title line of a panel. Returns its rectangle for things on the right.
pub fn head(ui: &mut Ui, title: &str, right: &str) -> Rect {
    let (r, _) = strip(ui, 22.0, Sense::hover());
    let p = ui.painter();
    p.rect_filled(r, 0.0, G2);
    let w = write(p, pos2(r.left() + 9.0, r.center().y), Align::Min, title, medium(), INK);
    if !right.is_empty() {
        let room = r.width() - w - 34.0;
        if room > 30.0 {
            let t = fitted(p, right, mono(), room);
            write(p, pos2(r.right() - 9.0, r.center().y), Align::Max, &t, mono(), LOW);
        }
    }
    r
}

pub fn named(a: &Response, label: &str) {
    a.widget_info(|| WidgetInfo::labeled(Role::Button, true, label));
}

/// A flat button. `on` fills it.
pub fn button(ui: &mut Ui, rect: Rect, label: &str, on: bool) -> Response {
    let a = blank_button(ui, rect, label, on);
    write(ui.painter(), rect.center(), Align::Center, label, text(), INK);
    a
}

fn blank_button(ui: &mut Ui, rect: Rect, label: &str, on: bool) -> Response {
    let a = ui.interact(rect, ui.scope_id().with(("button", label, rect.left() as i32, rect.top() as i32)), Sense::click());
    named(&a, label);
    let fill = if a.hovered() || a.has_focus() {
        G4
    } else if on {
        G3
    } else {
        G2
    };
    let p = ui.painter();
    p.rect_filled(rect, 0.0, fill);
    if a.has_focus() {
        p.rect_stroke(rect, 0.0, Stroke::new(1.0, ACCENT), egui::StrokeKind::Inside);
    }
    a
}

/// The same with a longer name for screen readers, where several buttons have the same words.
pub fn head_button_for(ui: &mut Ui, head: Rect, label: &str, name: &str) -> bool {
    let w = galley(ui.painter(), label, text(), INK).size().x + 16.0;
    let r = Rect::from_min_max(pos2(head.right() - w, head.top()), head.max);
    let a = blank_button(ui, r, name, true);
    write(ui.painter(), r.center(), Align::Center, label, text(), INK);
    a.clicked()
}

/// Width that a row of switches needs.
pub fn switch_width(ui: &Ui, labels: &[&str]) -> f32 {
    labels.iter().map(|l| galley(ui.painter(), l, text(), INK).size().x + 16.0).sum::<f32>() + labels.len() as f32 + 1.0
}

/// Switches of which one is on. Stretched to `width` if that is given. `what` they are about is for
/// screen readers.
pub fn switch(ui: &mut Ui, what: &str, left: Pos2, width: Option<f32>, labels: &[&str], on: Option<usize>) -> Option<usize> {
    let need = switch_width(ui, labels);
    let more = width.map_or(0.0, |w| (w - need) / labels.len() as f32);
    let mut x = left.x + 1.0;
    let mut hit = None;
    ui.painter().rect_filled(Rect::from_min_size(pos2(left.x, left.y - 10.0), vec2(width.unwrap_or(need), 20.0)), 0.0, G0);
    for (i, l) in labels.iter().enumerate() {
        let w = galley(ui.painter(), l, text(), INK).size().x + 16.0 + more;
        let r = Rect::from_min_size(pos2(x, left.y - 9.0), vec2(w, 18.0));
        let a = ui.interact(r, ui.scope_id().with(("switch", l, i, left.x as i32)), Sense::click());
        a.widget_info(|| WidgetInfo::selected(Role::RadioButton, true, on == Some(i), format!("{what}: {l}")));
        let (fill, ink) = if on == Some(i) {
            (LIGHT, ON_LIGHT)
        } else if a.hovered() {
            (G3, INK)
        } else {
            (G2, MID)
        };
        let p = ui.painter();
        p.rect_filled(r, 0.0, fill);
        if a.has_focus() {
            p.rect_stroke(r, 0.0, Stroke::new(1.0, ACCENT), egui::StrokeKind::Inside);
        }
        write(p, r.center(), Align::Center, l, text(), ink);
        if a.clicked() {
            hit = Some(i);
        }
        x += w + 1.0;
    }
    hit
}

/// Name on the left, value and unit on the right.
pub fn pair(ui: &mut Ui, name: &str, text: &str, unit: &str) {
    pair_in(ui, name, text, unit, INK);
}

pub fn pair_in(ui: &mut Ui, name: &str, words: &str, unit: &str, ink: Color32) {
    let (r, _) = strip(ui, 20.0, Sense::hover());
    let p = ui.painter();
    let w = value(p, pos2(r.right() - 9.0, r.center().y), words, unit, ink);
    let name = fitted(p, name, text(), r.width() - w - 26.0);
    write(p, pos2(r.left() + 9.0, r.center().y), Align::Min, &name, text(), MID);
}

/// A few lines of running text.
pub fn note(ui: &mut Ui, words: &str) {
    note_in(ui, words, MID);
}

pub fn note_in(ui: &mut Ui, words: &str, ink: Color32) {
    let width = ui.available_width();
    let g = ui.painter().layout(words.to_string(), text(), ink, width - 18.0);
    let (r, _) = strip(ui, g.size().y + 7.0, Sense::hover());
    ui.painter().galley(pos2(r.left() + 9.0, r.top() + 3.0), g, ink);
}

/// Empty room.
pub fn gap(ui: &mut Ui, height: f32) {
    strip(ui, height, Sense::hover());
}

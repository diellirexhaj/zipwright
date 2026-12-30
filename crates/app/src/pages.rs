//! What the window shows: the start, an archive, things to pack, a job, and its result.

use crate::browse::What;
use crate::chart::{self, Disk, FILES};
use crate::desk::{Archive, Closed, Column, Desk, Do, Done, Packing, Page, Running, Work, name_of};
use crate::icons::{self, Icon};
use crate::theme::*;
use crate::widgets::*;
use egui::{Align, Color32, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2};
use std::sync::atomic::Ordering::Relaxed;
use zipwright_engine::other::Format;
use zipwright_engine::pack::Level;
use zipwright_engine::progress::CELLS;
use zipwright_engine::text::{self as t, count, files, size, time};
use zipwright_engine::unpack::show as path;

const SIDE: f32 = 340.0;

pub fn show(desk: &mut Desk, ui: &mut Ui) -> Option<Do> {
    let all = ui.max_rect();
    ui.painter().rect_filled(all, 0.0, G0);
    let top = Rect::from_min_size(all.min, vec2(all.width(), 34.0));
    let mut hit = bar(desk, ui, top);
    let mut body = Rect::from_min_max(pos2(all.left(), top.bottom() + 1.0), all.max);
    if let Some(m) = &desk.message {
        let r = Rect::from_min_size(body.min, vec2(body.width(), 26.0));
        ui.painter().rect_filled(r, 0.0, mix(G1, BAD, 0.18));
        icons::draw(ui.painter(), pos2(r.left() + 16.0, r.center().y), 12.0, 1.6, Icon::Warn, BAD);
        let m = fitted(ui.painter(), m, text(), r.width() - 44.0);
        write(ui.painter(), pos2(r.left() + 30.0, r.center().y), Align::Min, &m, text(), INK);
        body.min.y = r.bottom() + 1.0;
    }
    if let Some(m) = &desk.info {
        let r = Rect::from_min_size(body.min, vec2(body.width(), 26.0));
        ui.painter().rect_filled(r, 0.0, G2);
        let m = fitted(ui.painter(), m, text(), r.width() - 24.0);
        write(ui.painter(), pos2(r.left() + 14.0, r.center().y), Align::Min, &m, text(), MID);
        body.min.y = r.bottom() + 1.0;
    }
    let back = desk.back.is_some();
    let side = Rect::from_min_max(pos2(body.right() - SIDE, body.top()), body.max);
    let main = Rect::from_min_max(body.min, pos2(side.left() - 1.0, body.bottom()));
    let h = match &mut desk.page {
        Page::Start => start(ui, body),
        Page::Archive(a) => {
            let h = dock(ui, main, "list", |ui| list(a, ui));
            h.or(dock(ui, side, "side", |ui| unpacking(a, ui)))
        }
        Page::Closed(c) => dock(ui, body, "closed page", |ui| closed(c, ui)),
        Page::Pack(p) => {
            dock(ui, main, "what", |ui| sources(p, ui));
            dock(ui, side, "side", |ui| packing(p, ui))
        }
        Page::Running(r) => running(r, ui, body),
        Page::Done(d) => done(d, back, ui, body),
    };
    hit = hit.or(h);
    // Something is held over the window
    if !matches!(desk.page, Page::Running(_)) && ui.ctx().input(|i| !i.raw.hovered_files.is_empty()) {
        let p = ui.painter();
        p.rect_filled(body, 0.0, Color32::from_black_alpha(150));
        p.rect_stroke(body.shrink(10.0), 0.0, Stroke::new(2.0, ACCENT), StrokeKind::Inside);
        write(p, body.center(), Align::Center, "Drop it here", title(), INK);
    }
    hit
}

fn bar(desk: &Desk, ui: &mut Ui, r: Rect) -> Option<Do> {
    ui.painter().rect_filled(r, 0.0, G1);
    let mark = Rect::from_center_size(pos2(r.left() + 19.0, r.center().y), vec2(14.0, 14.0));
    icons::mark(ui.painter(), mark);
    write(ui.painter(), pos2(r.left() + 35.0, r.center().y), Align::Min, "Zipwright", medium(), INK);
    if matches!(desk.page, Page::Start | Page::Running(_)) {
        return None;
    }
    let mut x = r.right() - 7.0;
    let mut hit = None;
    for (label, d) in [("Pack a folder…", Do::AskFolder), ("Pack files…", Do::AskFiles), ("Open an archive…", Do::AskArchive), ("Start page", Do::Home)] {
        let w = galley(ui.painter(), label, text(), INK).size().x + 20.0;
        if button(ui, Rect::from_min_size(pos2(x - w, r.top() + 6.0), vec2(w, 22.0)), label, true).clicked() {
            hit = Some(d);
        }
        x -= w + 5.0;
    }
    hit
}

fn start(ui: &mut Ui, r: Rect) -> Option<Do> {
    let p = ui.painter();
    p.rect_filled(r, 0.0, G1);
    p.rect_stroke(r.shrink(14.0), 0.0, Stroke::new(1.0, G3), StrokeKind::Inside);
    let c = r.center() - vec2(0.0, 6.0);
    // An archive that is half eaten, as a sign for what the program does
    let map: Vec<f32> = (0..CELLS / 2)
        .map(|i| {
            let (x, y) = ((i % 64) as f32, (i / 64) as f32);
            let edge = 30.0 + 9.0 * (y * 0.9).sin() + 5.0 * (y * 2.3 + 1.0).sin();
            ((edge - x) / 5.0).clamp(0.0, 1.0)
        })
        .collect();
    chart::field(p, Rect::from_center_size(c - vec2(0.0, 130.0), vec2(576.0, 72.0)), &map);
    write(p, c - vec2(0.0, 56.0), Align::Center, "Drop an archive here to open it", title(), INK);
    write(p, c - vec2(0.0, 26.0), Align::Center, "zip, RAR or 7z. Or files and folders to pack them.", text(), MID);
    let labels = [("Open an archive…", Do::AskArchive), ("Pack files…", Do::AskFiles), ("Pack a folder…", Do::AskFolder)];
    let mut hit = None;
    let mut x = c.x - 0.5 * (3.0 * 126.0 + 2.0 * 8.0);
    for (l, d) in labels {
        if button(ui, Rect::from_min_size(pos2(x, c.y + 2.0), vec2(126.0, 26.0)), l, true).clicked() {
            hit = Some(d);
        }
        x += 134.0;
    }
    let p = ui.painter();
    for (k, l) in
        ["Little space left? Zipwright can free a zip file piece by piece while its files come out.", "Then both never have to fit on the disk together."]
            .iter()
            .enumerate()
    {
        write(p, c + vec2(0.0, 66.0 + 18.0 * k as f32), Align::Center, l, text(), LOW);
    }
    if cfg!(windows) && button(ui, Rect::from_center_size(c + vec2(0.0, 128.0), vec2(260.0, 26.0)), "Open archives with Zipwright always…", true).clicked() {
        hit = Some(Do::Standard);
    }
    hit
}

// An archive

fn list(a: &mut Archive, ui: &mut Ui) -> Option<Do> {
    let mut hit = None;
    let kind = if a.parts > 1 { format!("{} in {} parts", a.format.name(), a.parts) } else { a.format.name().to_string() };
    head(ui, &name_of(&a.path), &format!("{kind}, {}, {}", files(a.files()), size(a.size)));
    let (r, _) = strip(ui, 26.0, Sense::hover());
    let field = Rect::from_min_max(r.min + vec2(28.0, 3.0), r.max - vec2(9.0, 3.0));
    icons::draw(ui.painter(), pos2(r.left() + 16.0, r.center().y), 12.0, 1.5, Icon::Find, LOW);
    let edit = egui::TextEdit::singleline(&mut a.search).frame(egui::Frame::NONE).hint_text("Search in all folders").font(text());
    let e = ui.put(field, edit);
    named(&e, "Search");
    if e.changed() {
        a.arrange();
    }
    if ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::F)) {
        e.request_focus();
    }
    let searching = !a.search.is_empty();
    if !searching {
        hit = hit.or(crumbs(a, ui));
    }
    let (r, _) = strip(ui, 20.0, Sense::hover());
    ui.painter().rect_filled(r, 0.0, G2);
    let right = r.right() - 12.0;
    let (size_at, packed_at, changed_at, how_at) = (right - 288.0, right - 206.0, right - 194.0, right - 76.0);
    let columns = [
        ("Name", Column::Name, r.left(), size_at - 80.0),
        ("Size", Column::Size, size_at - 80.0, size_at),
        ("Packed", Column::Packed, size_at, packed_at),
        ("Changed", Column::Changed, packed_at, how_at),
    ];
    for (label, c, x0, x1) in columns {
        let cell = Rect::from_min_max(pos2(x0, r.top()), pos2(x1, r.bottom()));
        let click = ui.interact(cell, ui.scope_id().with(("sort", label)), Sense::click());
        named(&click, &format!("Sort by {label}"));
        let on = a.sort.0 == c;
        let ink = if on || click.hovered() { INK } else { LOW };
        let words = if on { format!("{label} {}", if a.sort.1 { "↑" } else { "↓" }) } else { label.to_string() };
        match c {
            Column::Name => write(ui.painter(), pos2(cell.left() + 30.0, cell.center().y), Align::Min, &words, text(), ink),
            Column::Changed => write(ui.painter(), pos2(changed_at, cell.center().y), Align::Min, &words, text(), ink),
            _ => write(ui.painter(), pos2(cell.right(), cell.center().y), Align::Max, &words, text(), ink),
        };
        if click.clicked() {
            a.sort = (c, on && !a.sort.1);
            a.arrange();
        }
    }
    write(ui.painter(), pos2(how_at, r.center().y), Align::Min, "Method", text(), LOW);
    hit = hit.or(keys(a, ui));
    if a.rows.is_empty() {
        gap(ui, 8.0);
        note(ui, if searching { "No file has this in its name." } else { "There is nothing in this folder." });
        return hit;
    }
    let mut area = egui::ScrollArea::vertical().auto_shrink(false).id_salt((&a.folder, searching));
    if let Some(k) = a.show_row.take() {
        // Only as far as needed
        let (id, high) = (ui.scope_id().with("rows seen"), ui.available_height());
        let seen: f32 = ui.data(|d| d.get_temp(id)).unwrap_or(0.0);
        let y = k as f32 * ROW;
        area = area.vertical_scroll_offset(seen.clamp((y + ROW - high).max(0.0), y.max((y + ROW - high).max(0.0))));
    }
    let seen = ui.scope_id().with("rows seen");
    let out = area.show_rows(ui, ROW, a.rows.len(), |ui, rows| {
        for k in rows {
            let (r, row) = strip(ui, ROW, Sense::click());
            let on = a.picked.contains(&k);
            let e = &a.rows[k];
            row.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, on, &e.name));
            let p = ui.painter();
            if on {
                p.rect_filled(r, 0.0, G4);
            } else if row.hovered() {
                p.rect_filled(r, 0.0, HOVER);
            }
            let y = r.center().y;
            let entry = match e.what {
                What::File(i) => Some(&a.entries[i]),
                What::Folder => None,
            };
            icons::draw(
                p,
                pos2(r.left() + 17.0, y),
                13.0,
                1.4,
                if entry.is_some() { Icon::File } else { Icon::Folder },
                if entry.is_some() { LOW } else { ACCENT },
            );
            let room = size_at - 80.0 - r.left() - 34.0;
            let name = fitted(p, &e.name, text(), room);
            let w = write(p, pos2(r.left() + 30.0, y), Align::Min, &name, text(), INK);
            let behind = match e.what {
                What::File(i) if searching => a.names[i].rsplit_once('/').map_or(String::new(), |(f, _)| f.to_string()),
                What::Folder => files(e.files),
                _ => String::new(),
            };
            if !behind.is_empty() && room - w > 60.0 {
                let f = fitted(p, &behind, text(), room - w - 10.0);
                write(p, pos2(r.left() + 40.0 + w, y), Align::Min, &f, text(), LOW);
            }
            write(p, pos2(size_at, y), Align::Max, &size(e.size), mono(), INK);
            write(p, pos2(packed_at, y), Align::Max, &size(e.packed), mono(), MID);
            if let Some(m) = e.modified {
                write(p, pos2(changed_at, y), Align::Min, &t::date(m), mono(), MID);
            }
            if let Some(e) = entry {
                let how = fitted(p, &e.method.name(), text(), 60.0);
                write(p, pos2(how_at, y), Align::Min, &how, text(), LOW);
                if e.encrypted {
                    icons::draw(p, pos2(right - 2.0, y), 12.0, 1.5, Icon::Lock, WARN);
                }
            }
            // Two quick clicks on two rows are not a double click.
            if row.double_clicked() && a.anchor == Some(k) && ui.input(|i| i.modifiers.is_none()) {
                hit = Some(Do::Enter(k));
            } else if row.clicked() {
                let m = ui.input(|i| i.modifiers);
                a.pick(k, m.command, m.shift);
                ui.memory_mut(|m| m.stop_text_input());
            } else if row.secondary_clicked() && !on {
                a.pick(k, false, false);
            }
            row.context_menu(|ui| {
                if ui.button("Open").clicked() {
                    hit = Some(Do::Enter(k));
                    ui.close();
                }
                if ui.button("Unpack what is picked").clicked() {
                    hit = Some(Do::UnpackPicked);
                    ui.close();
                }
            });
        }
    });
    ui.data_mut(|d| d.insert_temp(seen, out.state.clamped_offset().y));
    hit
}

/// The way to the folder that is shown. Every part of it can be clicked.
fn crumbs(a: &Archive, ui: &mut Ui) -> Option<Do> {
    let (r, _) = strip(ui, 24.0, Sense::hover());
    let mut hit = None;
    let up = Rect::from_min_size(pos2(r.left() + 9.0, r.top() + 2.0), vec2(34.0, 20.0));
    if button(ui, up, "Up", !a.folder.is_empty()).clicked() {
        hit = Some(Do::Up);
    }
    let mut x = up.right() + 9.0;
    let mut to = String::new();
    let parts: Vec<&str> = a.folder.split_terminator('/').collect();
    let words: Vec<(String, String)> = std::iter::once((name_of(&a.path), String::new()))
        .chain(parts.iter().map(|p| {
            to = format!("{to}{p}/");
            (p.to_string(), to.clone())
        }))
        .collect();
    // If it is too long, the beginning is left away.
    let wide = |s: &str| galley(ui.painter(), s, text(), INK).size().x + 18.0;
    let mut first = 0;
    while first + 1 < words.len() && words[first..].iter().map(|w| wide(&w.0)).sum::<f32>() > r.right() - x {
        first += 1;
    }
    for (k, (name, to)) in words.iter().enumerate().skip(first) {
        if k > first {
            write(ui.painter(), pos2(x - 9.0, r.center().y), Align::Center, "/", text(), LOW);
        }
        let last = k + 1 == words.len();
        let name = fitted(ui.painter(), name, text(), (r.right() - x).max(20.0));
        let w = galley(ui.painter(), &name, text(), INK).size().x;
        let click = ui.interact(Rect::from_min_size(pos2(x, r.top()), vec2(w, r.height())), ui.scope_id().with(("crumb", k)), Sense::click());
        named(&click, &format!("Go to {name}"));
        write(ui.painter(), pos2(x, r.center().y), Align::Min, &name, text(), if last || click.hovered() { INK } else { MID });
        if click.clicked() && !last {
            hit = Some(Do::Folder(to.clone()));
        }
        x += w + 18.0;
    }
    hit
}

fn keys(a: &mut Archive, ui: &Ui) -> Option<Do> {
    use egui::{Key, Modifiers};
    if ui.ctx().text_edit_focused() {
        return None;
    }
    let mut hit = None;
    ui.input_mut(|i| {
        let page = 20;
        let at = a.anchor.unwrap_or(0);
        let last = a.rows.len().saturating_sub(1);
        for (key, to) in [
            (Key::ArrowDown, if a.picked.is_empty() { 0 } else { at + 1 }),
            (Key::ArrowUp, at.saturating_sub(1)),
            (Key::PageDown, at + page),
            (Key::PageUp, at.saturating_sub(page)),
            (Key::Home, 0),
            (Key::End, last),
        ] {
            if i.consume_key(Modifiers::NONE, key) {
                a.pick_one(to.min(last));
            }
        }
        if i.consume_key(Modifiers::COMMAND, Key::A) {
            a.picked = (0..a.rows.len()).collect();
        }
        if i.consume_key(Modifiers::NONE, Key::Escape) {
            a.picked.clear();
        }
        if i.consume_key(Modifiers::NONE, Key::Backspace) {
            hit = Some(Do::Up);
        }
        if i.consume_key(Modifiers::NONE, Key::Enter) && a.picked.len() == 1 {
            hit = a.picked.first().map(|&k| Do::Enter(k));
        }
    });
    hit
}

/// A field for a password. True if Enter was pressed in it.
fn password(ui: &mut Ui, words: &mut String, wrong: bool, focus: bool) -> bool {
    let (r, _) = strip(ui, 26.0, Sense::hover());
    let field = Rect::from_min_max(r.min + vec2(9.0, 1.0), r.max - vec2(9.0, 1.0));
    ui.painter().rect_filled(field, 0.0, G0);
    if wrong {
        ui.painter().rect_stroke(field, 0.0, Stroke::new(1.0, BAD), StrokeKind::Inside);
    }
    icons::draw(ui.painter(), pos2(field.left() + 13.0, field.center().y), 12.0, 1.5, Icon::Lock, if wrong { BAD } else { WARN });
    let edit = egui::TextEdit::singleline(words).password(true).frame(egui::Frame::NONE).hint_text("Password").font(text());
    let e = ui.put(Rect::from_min_max(field.min + vec2(26.0, 3.0), field.max - vec2(6.0, 2.0)), edit);
    named(&e, "Password");
    if focus {
        e.request_focus();
    }
    e.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))
}

fn closed(c: &mut Closed, ui: &mut Ui) -> Option<Do> {
    let all = ui.max_rect();
    let box_ = Rect::from_center_size(all.center() - vec2(0.0, 40.0), vec2(360.0, 150.0));
    dock(ui, box_, "closed", |ui| {
        let name = fitted(ui.painter(), &name_of(&c.path), medium(), 330.0);
        head(ui, &name, "");
        gap(ui, 6.0);
        note(ui, if c.wrong { "This password is wrong." } else { "Even the names in this archive are behind a password." });
        gap(ui, 4.0);
        if c.password.is_empty() && ui.ctx().memory(|m| m.focused().is_none()) {
            c.focus = true;
        }
        let enter = password(ui, &mut c.password, c.wrong, std::mem::take(&mut c.focus));
        gap(ui, 8.0);
        (main_button(ui, "Open", !c.password.is_empty()) || enter).then_some(Do::Unlock)
    })
}

/// A path that is cut at its beginning, because the end says more
fn end_of(p: &egui::Painter, s: &str, width: f32) -> String {
    if galley(p, s, text(), INK).size().x <= width {
        return s.to_string();
    }
    let all: Vec<char> = s.chars().collect();
    (1..all.len())
        .map(|k| std::iter::once('…').chain(all[k..].iter().copied()).collect::<String>())
        .find(|s| galley(p, s, text(), INK).size().x <= width)
        .unwrap_or_default()
}

/// A path with a button to change it
fn place(ui: &mut Ui, label: &str, p: &str, button_name: &str, fixed: bool) -> bool {
    gap(ui, 9.0);
    let (r, _) = strip(ui, 18.0, Sense::hover());
    write(ui.painter(), pos2(r.left() + 9.0, r.center().y), Align::Min, label, text(), MID);
    let (r, hover) = strip(ui, 24.0, Sense::hover());
    let field = Rect::from_min_max(r.min + vec2(9.0, 1.0), r.max - vec2(if fixed { 9.0 } else { 78.0 }, 1.0));
    ui.painter().rect_filled(field, 0.0, G0);
    let words = end_of(ui.painter(), p, field.width() - 14.0);
    write(ui.painter(), pos2(field.left() + 7.0, field.center().y), Align::Min, &words, text(), INK);
    if words != p {
        hover.on_hover_text(p);
    }
    !fixed && button_for(ui, Rect::from_min_max(pos2(field.right() + 1.0, field.top()), pos2(r.right() - 9.0, field.bottom())), "Change…", button_name)
}

fn button_for(ui: &mut Ui, r: Rect, label: &str, name: &str) -> bool {
    let a = ui.interact(r, ui.scope_id().with(name), Sense::click());
    named(&a, name);
    ui.painter().rect_filled(r, 0.0, if a.hovered() { G4 } else { G3 });
    if a.has_focus() {
        ui.painter().rect_stroke(r, 0.0, Stroke::new(1.0, ACCENT), StrokeKind::Inside);
    }
    write(ui.painter(), r.center(), Align::Center, label, text(), INK);
    a.clicked()
}

/// The one button that starts the work
fn main_button(ui: &mut Ui, label: &str, can: bool) -> bool {
    let (r, _) = strip(ui, 36.0, Sense::hover());
    let r = r.shrink2(vec2(9.0, 1.0));
    let a = ui.interact(r, ui.scope_id().with("main"), if can { Sense::click() } else { Sense::hover() });
    a.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, can, label));
    let fill = match (can, a.hovered()) {
        (false, _) => G2,
        (true, false) => ACCENT,
        (true, true) => mix(ACCENT, Color32::WHITE, 0.3),
    };
    ui.painter().rect_filled(r, 0.0, fill);
    if a.has_focus() {
        ui.painter().rect_stroke(r, 0.0, Stroke::new(2.0, INK), StrokeKind::Inside);
    }
    write(ui.painter(), r.center(), Align::Center, label, medium(), if can { ON_LIGHT } else { LOW });
    can && a.clicked()
}

/// How much the disk has to hold at the worst moment, both ways
fn compare(ui: &mut Ui, normal: u64, now: u64, free: bool) {
    let (r, _) = strip(ui, 84.0, Sense::hover());
    let p = ui.painter();
    let long = r.width() - 18.0;
    for (k, (label, v, c)) in
        [("Archive and files, both whole", normal, if free { LOW } else { FILES }), ("Freed while unpacking, at most", now, if free { ACCENT } else { LOW })]
            .into_iter()
            .enumerate()
    {
        let y = r.top() + 6.0 + 39.0 * k as f32;
        let ink = if free == (k == 1) { INK } else { MID };
        write(p, pos2(r.left() + 9.0, y + 8.0), Align::Min, label, text(), ink);
        write(p, pos2(r.right() - 9.0, y + 8.0), Align::Max, &size(v), mono(), ink);
        let bar = Rect::from_min_size(pos2(r.left() + 9.0, y + 19.0), vec2(long, 8.0));
        p.rect_filled(bar, 0.0, G2);
        let share = v as f32 / normal.max(now).max(1) as f32;
        p.rect_filled(Rect::from_min_size(bar.min, vec2(long * share, 8.0)), 0.0, c);
    }
}

fn unpacking(a: &mut Archive, ui: &mut Ui) -> Option<Do> {
    let mut hit = None;
    let h = head(ui, "Unpack", "");
    if !a.begun && head_button_for(ui, h, "Test", "Test the archive") {
        hit = Some(Do::Test);
    }
    if place(ui, "Into the folder", &path(&a.target), "Change the folder", a.begun) {
        hit = Some(Do::AskTarget);
    }
    gap(ui, 10.0);
    if a.locked {
        let enter = password(ui, &mut a.password, a.wrong, false);
        if ui.ctx().text_edit_focused() && !enter {
            a.wrong = false;
        }
        gap(ui, 8.0);
        if enter {
            hit = Some(Do::Unpack);
        }
    }
    let can_free = a.format == Format::Zip && !a.locked;
    let (r, _) = strip(ui, if can_free { 20.0 } else { 0.0 }, Sense::hover());
    let left = pos2(r.left() + 9.0, r.center().y);
    if can_free && let Some(k) = switch(ui, "Archive", left, Some(r.width() - 18.0), &["Keep the archive", "Free it meanwhile"], Some(usize::from(a.free))) {
        hit = Some(Do::Free(k == 1));
    }
    gap(ui, 8.0);
    if a.begun {
        note_in(ui, "This archive is already partly unpacked. Zipwright goes on where it was.", WARN);
    } else if a.free {
        note(ui, "Every part of the archive is freed as soon as its files are checked and safe on the disk. At the end the archive is gone.");
    } else {
        note(ui, "The archive stays as it is.");
    }
    let total: u64 = a.entries.iter().map(|e| e.size).fold(0, u64::saturating_add);
    let mut can = false;
    match &a.plan {
        None => note_in(ui, "Looking at the archive…", LOW),
        Some(Err(e)) => note_in(ui, e, BAD),
        Some(Ok(p)) => {
            can = p.need <= p.have;
            if !a.begun && can_free {
                // Without freeing the room is not known yet, then it is the usual tenth.
                let least = a.size.max(total) + (a.size / 10).max(64 << 20);
                let freed = if a.free { p.peak() } else { least };
                gap(ui, 4.0);
                compare(ui, a.size.saturating_add(total), freed.min(a.size.saturating_add(total)), a.free);
            }
            pair(ui, "Files to write", &count(p.files), "");
            pair(ui, "Their size", &size(p.size), "");
            pair_in(ui, "Free space needed", &size(p.need), "", if can { INK } else { BAD });
            pair(ui, "Free space there is", &size(p.have), "");
            if !can {
                note_in(
                    ui,
                    if a.free {
                        "Not even this way there is enough space."
                    } else if can_free {
                        "Not enough space. Try it with \"Free it meanwhile\"."
                    } else {
                        "Not enough space."
                    },
                    BAD,
                );
            }
        }
    }
    gap(ui, 8.0);
    if a.target.is_dir() && !a.begun {
        let (r, hit_box) = strip(ui, 22.0, Sense::click());
        hit_box.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, a.overwrite, "Replace files that are there"));
        let b = Rect::from_center_size(pos2(r.left() + 16.0, r.center().y), vec2(13.0, 13.0));
        ui.painter().rect_filled(b, 0.0, if a.overwrite { ACCENT } else { G3 });
        if a.overwrite {
            icons::draw(ui.painter(), b.center(), 11.0, 2.0, Icon::Ok, ON_LIGHT);
        }
        if hit_box.has_focus() {
            ui.painter().rect_stroke(b.expand(2.0), 0.0, Stroke::new(1.0, ACCENT), StrokeKind::Inside);
        }
        write(ui.painter(), pos2(r.left() + 30.0, r.center().y), Align::Min, "Replace files that are there", text(), INK);
        if hit_box.clicked() {
            hit = Some(Do::Overwrite(!a.overwrite));
        }
        gap(ui, 6.0);
    }
    let label = match (a.begun, a.free) {
        (true, _) => "Go on",
        (_, true) => "Unpack and free the archive",
        _ => "Unpack all",
    };
    let can = can && (!a.locked || !a.password.is_empty());
    if main_button(ui, label, can) {
        hit = Some(Do::Unpack);
    }
    if !a.picked.is_empty() && !a.begun {
        let n: u64 = a.picked.iter().filter_map(|&k| a.rows.get(k)).map(|r| r.files).sum();
        let (r, _) = strip(ui, 30.0, Sense::hover());
        let r = Rect::from_min_max(r.min + vec2(9.0, 4.0), r.max - vec2(9.0, 0.0));
        if button_for(ui, r, &format!("Unpack only what is picked ({})", files(n)), "Unpack only what is picked") {
            hit = Some(Do::UnpackPicked);
        }
    }
    hit
}

// Packing

fn sources(k: &Packing, ui: &mut Ui) {
    head(ui, "To pack", &if k.what.len() == 1 { "1 thing".to_string() } else { format!("{} things", count(k.what.len() as u64)) });
    egui::ScrollArea::vertical().auto_shrink(false).show_rows(ui, ROW, k.what.len(), |ui, rows| {
        for w in &k.what[rows] {
            let (r, _) = strip(ui, ROW, Sense::hover());
            let p = ui.painter();
            let y = r.center().y;
            let name = fitted(p, &name_of(w), text(), r.width() * 0.5);
            let x = write(p, pos2(r.left() + 9.0, y), Align::Min, &name, text(), INK);
            let folder = w.parent().map(path).unwrap_or_default();
            let f = fitted(p, &folder, text(), r.width() - x - 40.0);
            write(p, pos2(r.left() + x + 22.0, y), Align::Min, &f, text(), LOW);
        }
    });
}

const LEVELS: [(Level, &str, &str); 4] = [
    (Level::Store, "None", "Only puts the files together. For photos, videos and music, which do not get smaller."),
    (Level::Fast, "Fast", "Quick, and a little larger."),
    (Level::Normal, "Normal", "Good for almost everything."),
    (Level::Small, "Small", "As small as zip allows. Takes much longer."),
];

fn packing(k: &Packing, ui: &mut Ui) -> Option<Do> {
    let mut hit = None;
    head(ui, "Pack", "");
    if place(ui, "Zip file", &path(&k.out), "Change the zip file", false) {
        hit = Some(Do::AskOut);
    }
    gap(ui, 10.0);
    let (r, _) = strip(ui, 20.0, Sense::hover());
    let on = LEVELS.iter().position(|l| l.0 == k.level);
    if let Some(i) = switch(ui, "Compression", pos2(r.left() + 9.0, r.center().y), Some(r.width() - 18.0), &LEVELS.map(|l| l.1), on) {
        hit = Some(Do::Level(LEVELS[i].0));
    }
    gap(ui, 8.0);
    note(ui, LEVELS[on.unwrap_or(2)].2);
    gap(ui, 4.0);
    let mut can = false;
    match &k.found {
        None => note_in(ui, "Counting the files…", LOW),
        Some(Err(e)) => note_in(ui, e, BAD),
        Some(Ok((n, s))) => {
            can = *n > 0;
            pair(ui, "Files", &count(*n), "");
            pair(ui, "Their size", &size(*s), "");
            if *n == 0 {
                note(ui, "There are no files in it.");
            }
        }
    }
    gap(ui, 8.0);
    if main_button(ui, "Pack", can) {
        hit = Some(Do::Pack);
    }
    gap(ui, 8.0);
    note_in(ui, "Every program that can open zip files can open this one.", LOW);
    hit
}

// A job

fn stat(ui: &Ui, at: egui::Pos2, label: &str, v: &str) {
    write(ui.painter(), at, Align::Min, label, text(), LOW);
    write(ui.painter(), at + vec2(0.0, 19.0), Align::Min, v, big(), INK);
}

/// The archive and the disk, one above the other
fn pictures(ui: &Ui, r: Rect, work: Work, map: Option<&[f32]>, looks: &[crate::desk::Look], archive: u64, total: u64, done: u64) {
    let p = ui.painter();
    let mut chart = r;
    if let (Work::Unpack { free }, Some(map)) = (work, map) {
        let field = Rect::from_min_size(r.min, vec2(r.width(), (r.height() * 0.48).min(230.0)));
        p.rect_filled(field, 0.0, G1);
        write(p, pos2(field.left() + 9.0, field.top() + 12.0), Align::Min, "The archive, from its beginning to its end", text(), MID);
        write(p, pos2(field.right() - 9.0, field.top() + 12.0), Align::Max, if free { "dark: freed" } else { "dark: unpacked" }, mono(), LOW);
        chart::field(p, Rect::from_min_max(field.min + vec2(9.0, 26.0), field.max - vec2(7.0, 7.0)), map);
        chart.min.y = field.bottom() + 1.0;
    }
    p.rect_filled(chart, 0.0, G1);
    if work == (Work::Unpack { free: true }) {
        Disk { looks, archive, total, done }.show(p, chart);
    } else {
        chart::speed(p, chart, looks);
    }
}

fn running(j: &Running, ui: &mut Ui, r: Rect) -> Option<Do> {
    let p = &j.progress;
    let (done, total) = (p.done.load(Relaxed), p.total.load(Relaxed));
    let share = if total > 0 { (done as f32 / total as f32).min(1.0) } else { 0.0 };
    let top = Rect::from_min_size(r.min, vec2(r.width(), 116.0));
    ui.painter().rect_filled(top, 0.0, G1);
    let what = match j.work {
        Work::Unpack { .. } => "Unpacking",
        Work::Pack => "Packing",
        Work::Test => "Testing",
    };
    let words = fitted(ui.painter(), &format!("{what} {}", j.title), title(), top.width() - 300.0);
    write(ui.painter(), pos2(top.left() + 14.0, top.top() + 24.0), Align::Min, &words, title(), INK);
    let percent = format!("{:.0} %", (share * 100.0).floor());
    write(ui.painter(), pos2(top.right() - 118.0, top.top() + 24.0), Align::Max, &percent, title(), INK);
    let stopping = p.stopped();
    let label = if stopping { "Stopping…" } else { "Stop" };
    let mut hit = None;
    if button(ui, Rect::from_min_size(pos2(top.right() - 104.0, top.top() + 12.0), vec2(90.0, 24.0)), label, !stopping).clicked() && !stopping {
        hit = Some(Do::Stop);
    }
    let bar = Rect::from_min_size(pos2(top.left() + 14.0, top.top() + 46.0), vec2(top.width() - 28.0, 6.0));
    ui.painter().rect_filled(bar, 0.0, G3);
    ui.painter().rect_filled(Rect::from_min_size(bar.min, vec2(bar.width() * share, 6.0)), 0.0, ACCENT);
    let y = top.top() + 71.0;
    let to_test = p.to_test.load(Relaxed);
    let mut stats = vec![
        ("Done", format!("{} of {}", size(done), size(total))),
        ("Files", format!("{} of {}", count(p.files_done.load(Relaxed)), count(p.files_total.load(Relaxed)))),
        ("Speed", format!("{}/s", size(j.speed() as u64))),
        ("Left", j.left().unwrap_or("…".into())),
    ];
    if j.work == (Work::Unpack { free: true }) {
        stats.push(("Freed", size(p.freed.load(Relaxed))));
    }
    let step = (top.width() - 28.0) / 5.0;
    for (k, (l, v)) in stats.iter().enumerate() {
        stat(ui, pos2(top.left() + 14.0 + step * k as f32, y), l, v);
    }
    let foot = Rect::from_min_max(pos2(r.left(), r.bottom() - 24.0), r.max);
    ui.painter().rect_filled(foot, 0.0, G1);
    let now = if to_test > 0 {
        format!("Testing all of {} before its first part is freed: {:.0} %", p.now(), p.testing.load(Relaxed) as f64 * 100.0 / to_test as f64)
    } else {
        p.now()
    };
    let now = fitted(ui.painter(), &now, text(), foot.width() - 24.0);
    write(ui.painter(), pos2(foot.left() + 14.0, foot.center().y), Align::Min, &now, text(), MID);
    let middle = Rect::from_min_max(pos2(r.left(), top.bottom() + 1.0), pos2(r.right(), foot.top() - 1.0));
    pictures(ui, middle, j.work, Some(&p.map()), &j.looks, j.archive, total, done);
    hit
}

fn done(d: &Done, back: bool, ui: &mut Ui, r: Rect) -> Option<Do> {
    let bad = !d.failed.is_empty() || d.error.is_some();
    let top = Rect::from_min_size(r.min, vec2(r.width(), 116.0));
    ui.painter().rect_filled(top, 0.0, G1);
    let words = match (d.work, d.stopped, &d.error, d.failed.len()) {
        (_, true, ..) => "Stopped".to_string(),
        (_, _, Some(_), _) => "It did not work".to_string(),
        (_, _, _, n) if n > 0 => format!("Finished, but {} failed", files(n as u64)),
        (Work::Unpack { .. }, ..) => "Unpacked".to_string(),
        (Work::Pack, ..) => "Packed".to_string(),
        (Work::Test, ..) => "Everything in this archive is good".to_string(),
    };
    let (icon, ink) = if bad {
        (Icon::Warn, WARN)
    } else if d.stopped {
        (Icon::No, MID)
    } else {
        (Icon::Ok, ACCENT)
    };
    icons::draw(ui.painter(), pos2(top.left() + 25.0, top.top() + 25.0), 20.0, 1.8, icon, ink);
    let w = write(ui.painter(), pos2(top.left() + 44.0, top.top() + 24.0), Align::Min, &words, title(), INK);
    let name = fitted(ui.painter(), &d.title, text(), top.width() - w - 360.0);
    write(ui.painter(), pos2(top.left() + 56.0 + w, top.top() + 26.0), Align::Min, &name, text(), LOW);
    let mut hit = None;
    if let Some(o) = d.open.as_ref().filter(|o| d.error.is_none() && o.is_dir())
        && button(ui, Rect::from_min_size(pos2(top.right() - 144.0, top.top() + 12.0), vec2(130.0, 24.0)), "Open the folder", true).clicked()
    {
        hit = Some(Do::Show(o.clone()));
    }
    if back && button(ui, Rect::from_min_size(pos2(top.right() - 284.0, top.top() + 12.0), vec2(134.0, 24.0)), "Back to the archive", true).clicked() {
        hit = Some(Do::Back);
    }
    let free = d.work == (Work::Unpack { free: true });
    let sentence = match (&d.error, d.stopped, free, d.gone, d.work) {
        (Some(e), ..) => e.clone(),
        (_, true, true, ..) => "Nothing is lost. Open the archive again to go on.".into(),
        (_, true, _, _, Work::Unpack { .. }) => "Finished files stay in the folder. The archive is as it was.".into(),
        (_, true, ..) => "Nothing was written.".into(),
        (_, _, true, true, _) => "The archive is gone, its files are all there.".into(),
        (_, _, true, false, _) => "What could not be unpacked is still in the archive.".into(),
        _ => String::new(),
    };
    if d.error.is_some() || d.stopped {
        let g = ui.painter().layout(sentence, text(), if d.error.is_some() { INK } else { MID }, top.width() - 28.0);
        ui.painter().galley(pos2(top.left() + 14.0, top.top() + 52.0), g, INK);
    } else {
        let mut stats = vec![
            ("Files", count(d.files)),
            ("Size", size(d.size)),
            ("Time", time(d.seconds)),
            ("Speed", format!("{}/s", size((d.size as f64 / d.seconds.max(0.001)) as u64))),
        ];
        if d.work == Work::Pack {
            let share = if d.size == 0 { 100.0 } else { d.packed as f64 * 100.0 / d.size as f64 };
            stats.push(("Zip file", format!("{}, {share:.0} %", size(d.packed))));
        } else if free {
            stats.push(("Extra space, at most", size(d.peak)));
        }
        let step = (top.width() - 28.0) / 5.0;
        for (k, (l, v)) in stats.iter().enumerate() {
            stat(ui, pos2(top.left() + 14.0 + step * k as f32, top.top() + 52.0), l, v);
        }
        write(ui.painter(), pos2(top.left() + 14.0, top.top() + 101.0), Align::Min, &sentence, text(), MID);
    }
    let mut middle = Rect::from_min_max(pos2(r.left(), top.bottom() + 1.0), r.max);
    if !d.failed.is_empty() || !d.notes.is_empty() {
        let lines = d.failed.len() + d.notes.len();
        let h = (22.0 + ROW * lines as f32 + 4.0).min(middle.height() * 0.5);
        let box_ = Rect::from_min_size(middle.min, vec2(middle.width(), h));
        middle.min.y = box_.bottom() + 1.0;
        dock(ui, box_, "failed", |ui| {
            head(ui, if d.failed.is_empty() { "Notes" } else { "Failed" }, &t::count(lines as u64));
            egui::ScrollArea::vertical().auto_shrink(false).show_rows(ui, ROW, lines, |ui, rows| {
                for k in rows {
                    let (r, _) = strip(ui, ROW, Sense::hover());
                    let (words, ink) = match d.failed.get(k) {
                        Some((name, why)) => (format!("{name}: {why}"), WARN),
                        None => (d.notes[k - d.failed.len()].clone(), MID),
                    };
                    let words = fitted(ui.painter(), &words, text(), r.width() - 20.0);
                    write(ui.painter(), pos2(r.left() + 9.0, r.center().y), Align::Min, &words, text(), ink);
                }
            });
        });
    }
    if d.looks.len() > 1 && d.error.is_none() {
        let last = d.looks.last().map_or(0, |l| l.done);
        pictures(ui, middle, d.work, Some(&d.map), &d.looks, d.archive, d.size.max(last), d.size.max(last));
    } else {
        ui.painter().rect_filled(middle, 0.0, G1);
    }
    hit
}

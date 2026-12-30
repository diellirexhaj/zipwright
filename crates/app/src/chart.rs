//! The two pictures of a job: the archive as a field of small squares, and the disk over time.

use crate::desk::Look;
use crate::theme::*;
use crate::widgets::write;
use egui::epaint::{Mesh, PathStroke};
use egui::{Align, Color32, Painter, Pos2, Rect, Shape, Stroke, pos2, vec2};
use zipwright_engine::text;

/// Colour of what is written to the disk
pub const FILES: Color32 = Color32::from_rgb(0xe4, 0xe4, 0xe4);

/// The archive from its beginning to its end, row by row. What is done with goes out.
pub fn field(p: &Painter, r: Rect, map: &[f32]) {
    let columns = 64;
    let rows = map.len().div_ceil(columns);
    let (w, h) = (r.width() / columns as f32, r.height() / rows as f32);
    let mut mesh = Mesh::default();
    for (i, v) in map.iter().enumerate() {
        let (x, y) = ((i % columns) as f32 * w, (i / columns) as f32 * h);
        let cell = Rect::from_min_max(pos2(r.left() + x, r.top() + y), pos2(r.left() + x + w - 2.0, r.top() + y + h - 2.0));
        mesh.add_colored_rect(cell, mix(ACCENT, G2, *v));
    }
    p.add(Shape::mesh(mesh));
}

fn dashed(p: &Painter, a: Pos2, b: Pos2, c: Color32) {
    p.add(Shape::dashed_line(&[a, b], Stroke::new(1.0, c), 4.0, 4.0));
}

pub struct Disk<'a> {
    pub looks: &'a [Look],
    pub archive: u64,
    pub total: u64,
    pub done: u64,
}

impl Disk<'_> {
    /// Archive and files together, over time, and what it would be with both of them whole
    pub fn show(&self, p: &Painter, r: Rect) {
        let plot = Rect::from_min_max(r.min + vec2(9.0, 24.0), r.max - vec2(9.0, 22.0));
        let normal = self.archive + self.total;
        let top = (normal as f32 * 1.08).max(1.0);
        let last = self.looks.last().map_or(0.0, |l| l.at);
        // The time that it will probably take, so that the line moves to the right end
        let share = if self.total > 0 { (self.done as f32 / self.total as f32).clamp(0.02, 1.0) } else { 1.0 };
        let long = (last / share).max(0.5);
        let at = |t: f32, v: f32| pos2(plot.left() + (t / long).min(1.0) * plot.width(), plot.bottom() - v / top * plot.height());
        for k in 0..=4 {
            let y = plot.bottom() - k as f32 / 4.0 * plot.height();
            p.line_segment([pos2(plot.left(), y), pos2(plot.right(), y)], Stroke::new(1.0, LINE));
        }
        let mut low = Mesh::default();
        let mut high = Mesh::default();
        let mut line = Vec::with_capacity(self.looks.len());
        for (i, l) in self.looks.iter().enumerate() {
            let left = self.archive.saturating_sub(l.freed) as f32;
            let sum = left + l.written as f32;
            for (m, a, b, c) in [(&mut low, 0.0, left, mix(G1, ACCENT, 0.55)), (&mut high, left, sum, mix(G1, FILES, 0.42))] {
                m.colored_vertex(at(l.at, a), c);
                m.colored_vertex(at(l.at, b), c);
                if i > 0 {
                    let n = 2 * i as u32;
                    m.add_triangle(n - 2, n - 1, n);
                    m.add_triangle(n - 1, n, n + 1);
                }
            }
            line.push(at(l.at, sum));
        }
        p.add(Shape::mesh(low));
        p.add(Shape::mesh(high));
        if line.len() > 1 {
            p.add(Shape::line(line, PathStroke::new(1.5, INK)));
        }
        let y = at(0.0, normal as f32).y;
        dashed(p, pos2(plot.left(), y), pos2(plot.right(), y), WARN);
        write(p, pos2(plot.right(), y + 10.0), Align::Max, &format!("a normal unzip: {}", text::size(normal)), mono(), WARN);
        write(p, pos2(plot.left(), r.bottom() - 9.0), Align::Min, "0 s", mono(), LOW);
        write(p, pos2(plot.right(), r.bottom() - 9.0), Align::Max, &text::time(long.into()), mono(), LOW);
        let mut x = plot.left();
        for (c, name) in [(mix(G1, ACCENT, 0.55), "Archive"), (mix(G1, FILES, 0.42), "Files")] {
            p.rect_filled(Rect::from_center_size(pos2(x + 4.0, r.top() + 11.0), vec2(8.0, 8.0)), 0.0, c);
            x += 14.0 + write(p, pos2(x + 14.0, r.top() + 11.0), Align::Min, name, text_font(), MID) + 14.0;
        }
        if let Some(l) = self.looks.last() {
            let now = self.archive.saturating_sub(l.freed) + l.written;
            write(p, pos2(plot.right(), r.top() + 11.0), Align::Max, &format!("now {}", text::size(now)), mono(), INK);
        }
    }
}

fn text_font() -> egui::FontId {
    crate::theme::text()
}

/// Bytes for each second over time, for jobs that free nothing
pub fn speed(p: &Painter, r: Rect, looks: &[Look]) {
    let plot = Rect::from_min_max(r.min + vec2(9.0, 24.0), r.max - vec2(9.0, 22.0));
    for k in 0..=4 {
        let y = plot.bottom() - k as f32 / 4.0 * plot.height();
        p.line_segment([pos2(plot.left(), y), pos2(plot.right(), y)], Stroke::new(1.0, LINE));
    }
    let Some(long) = looks.last().map(|l| l.at.max(0.1)) else { return };
    const N: usize = 160;
    // The amount at a time, between two looks
    let mut k = 0;
    let mut amount = |t: f32| {
        while k + 1 < looks.len() && looks[k + 1].at < t {
            k += 1;
        }
        let (a, b) = (looks[k], looks[(k + 1).min(looks.len() - 1)]);
        let f = if b.at > a.at { ((t - a.at) / (b.at - a.at)).clamp(0.0, 1.0) } else { 0.0 };
        a.done as f32 + (b.done as f32 - a.done as f32) * f
    };
    let sums: Vec<f32> = (0..=N).map(|i| amount(long * i as f32 / N as f32)).collect();
    let step = long / N as f32;
    let wide = 6;
    let speeds: Vec<f32> = (0..=N)
        .map(|i| {
            let (a, b) = (i.saturating_sub(wide), (i + wide).min(N));
            ((sums[b] - sums[a]) / ((b - a) as f32 * step)).max(0.0)
        })
        .collect();
    let top = speeds.iter().copied().fold(1.0, f32::max) * 1.1;
    let points: Vec<Pos2> =
        speeds.iter().enumerate().map(|(i, v)| pos2(plot.left() + i as f32 / N as f32 * plot.width(), plot.bottom() - v / top * plot.height())).collect();
    let mut m = Mesh::default();
    for (i, q) in points.iter().enumerate() {
        m.colored_vertex(pos2(q.x, plot.bottom()), mix(G1, ACCENT, 0.12));
        m.colored_vertex(*q, mix(G1, ACCENT, 0.42));
        if i > 0 {
            let n = 2 * i as u32;
            m.add_triangle(n - 2, n - 1, n);
            m.add_triangle(n - 1, n, n + 1);
        }
    }
    p.add(Shape::mesh(m));
    p.add(Shape::line(points, PathStroke::new(1.5, ACCENT)));
    write(p, pos2(plot.left(), r.top() + 11.0), Align::Min, "Speed", text_font(), MID);
    write(p, pos2(plot.right(), r.top() + 11.0), Align::Max, &format!("top of the chart {}/s", text::size(top as u64)), mono(), LOW);
    write(p, pos2(plot.left(), r.bottom() - 9.0), Align::Min, "0 s", mono(), LOW);
    write(p, pos2(plot.right(), r.bottom() - 9.0), Align::Max, &text::time(long.into()), mono(), LOW);
}

//! Draws the window into picture files, without a person in front of it. A script moves the mouse,
//! presses keys and types, on the same way into the program that a person has.
//!
//!     zipwright --script steps.txt
//!
//! Lines of a script:
//!
//!     size 1360x860          size of the window
//!     do example             commands
//!     wait                   until everything is worked out and drawn
//!     frames 60              a second, for what moves on its own
//!     press Compare          click on what has this name for a screen reader
//!     twice photos           a double click on it
//!     click 700 300          also: move, double, right, shift
//!     drag 700 300 760 320   also: slide, with the right button
//!     wheel 700 300 -3
//!     key F5                 also: ctrl K
//!     type wood  
//!     drop scene.blend       a file, dropped on the window
//!     expect 8 items         fails when no text on the screen contains it
//!     without broken         fails when a text on the screen contains it
//!     shot out.png
//!     snap out.png           without waiting until everything is done

use crate::desk::Desk;
use crate::theme;
use eframe::egui::{self, Context, Event, Key, Modifiers, MouseWheelUnit, PointerButton, Pos2, RawInput, Rect, Vec2, pos2, vec2};
use eframe::egui_glow::Painter;
use eframe::glow::{self, HasContext};
use glutin::config::ConfigTemplateBuilder;
use glutin::context::{ContextApi, ContextAttributesBuilder, NotCurrentGlContext, PossiblyCurrentContext};
use glutin::display::{GetGlDisplay, GlDisplay};
use glutin::surface::{Surface, WindowSurface};
use glutin_winit::{DisplayBuilder, GlWindow};
use std::sync::Arc;
use std::time::{Duration, Instant};
use winit::raw_window_handle::HasWindowHandle as _;

type Try<T> = Result<T, String>;

fn told(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// A graphics card without anything on the screen. The hidden window has to stay for it.
struct Card {
    gl: Arc<glow::Context>,
    _context: PossiblyCurrentContext,
    _surface: Surface<WindowSurface>,
    _window: winit::window::Window,
    _events: winit::event_loop::EventLoop<()>,
}

impl Card {
    fn new() -> Try<Self> {
        let events = winit::event_loop::EventLoop::new().map_err(told)?;
        let look =
            winit::window::Window::default_attributes().with_visible(false).with_title("Zipwright").with_inner_size(winit::dpi::PhysicalSize::new(64, 64));
        let (window, config) = DisplayBuilder::new()
            .with_window_attributes(Some(look))
            .build(&events, ConfigTemplateBuilder::new(), |mut all| all.next().expect("a way to draw"))
            .map_err(told)?;
        let window = window.ok_or("no window")?;
        let handle = window.window_handle().map_err(told)?.as_raw();
        let display = config.display();
        let surface = window.build_surface_attributes(Default::default()).map_err(told)?;
        // SAFETY: the window lives as long as the context and the surface, see the fields.
        unsafe {
            let ways = [None, Some(ContextApi::Gles(None))].map(|api| {
                let b = ContextAttributesBuilder::new();
                api.map_or(b.clone(), |a| b.with_context_api(a)).build(Some(handle))
            });
            let context = ways.iter().find_map(|w| display.create_context(&config, w).ok()).ok_or("the graphics card gives no context")?;
            let surface = display.create_window_surface(&config, &surface).map_err(told)?;
            let context = context.make_current(&surface).map_err(told)?;
            let gl = glow::Context::from_loader_function_cstr(|name| display.get_proc_address(name));
            Ok(Self { gl: Arc::new(gl), _context: context, _surface: surface, _window: window, _events: events })
        }
    }
}

/// A picture on the card that takes the place of the window.
struct Canvas {
    buffer: glow::Framebuffer,
    texture: glow::Texture,
    size: [u32; 2],
}

impl Canvas {
    fn new(gl: &glow::Context, size: [u32; 2]) -> Try<Self> {
        // SAFETY: the context is current as long as the program runs.
        unsafe {
            let texture = gl.create_texture()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                size[0] as i32,
                size[1] as i32,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(None),
            );
            for k in [glow::TEXTURE_MIN_FILTER, glow::TEXTURE_MAG_FILTER] {
                gl.tex_parameter_i32(glow::TEXTURE_2D, k, glow::NEAREST as i32);
            }
            let buffer = gl.create_framebuffer()?;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(buffer));
            gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(texture), 0);
            Ok(Self { buffer, texture, size })
        }
    }

    fn clear(&self, gl: &glow::Context) {
        // SAFETY: as above.
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.buffer));
            gl.disable(glow::SCISSOR_TEST);
            gl.viewport(0, 0, self.size[0] as i32, self.size[1] as i32);
            gl.clear_color(0.0, 0.0, 0.0, 1.0);
            gl.clear(glow::COLOR_BUFFER_BIT);
        }
    }

    fn drop(self, gl: &glow::Context) {
        // SAFETY: both were made in `new`.
        unsafe {
            gl.delete_framebuffer(self.buffer);
            gl.delete_texture(self.texture);
        }
    }

    /// Red, green and blue, from the top.
    fn read(&self, gl: &glow::Context) -> Vec<u8> {
        let (w, h) = (self.size[0] as usize, self.size[1] as usize);
        let mut data = vec![0; 4 * w * h];
        // SAFETY: the vector has room for all points.
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.buffer));
            gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
            gl.read_pixels(0, 0, w as i32, h as i32, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(&mut data)));
        }
        data.chunks_exact(4 * w).rev().flat_map(|row| row.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]])).collect()
    }
}

fn store(path: &str, size: [u32; 2], rgb: &[u8]) -> Try<()> {
    let file = std::fs::File::create(path).map_err(|e| format!("{path}: {e}"))?;
    let mut e = png::Encoder::new(std::io::BufWriter::new(file), size[0], size[1]);
    e.set_color(png::ColorType::Rgb);
    e.set_depth(png::BitDepth::Eight);
    e.set_compression(png::Compression::High);
    e.write_header().and_then(|mut w| w.write_image_data(rgb)).map_err(told)
}

/// Something on the screen with a name.
struct Named {
    name: String,
    rect: Rect,
    acts: bool,
}

struct Play {
    ctx: Context,
    desk: Desk,
    painter: Painter,
    canvas: Canvas,
    card: Card,
    events: Vec<Event>,
    dropped: Vec<egui::DroppedFileHandle>,
    time: f64,
    held: Modifiers,
    names: Vec<Named>,
    /// Everything that is written on the screen now.
    words: Vec<String>,
    slowest: f64,
}

/// Collects the texts of a drawing that lie within the part that is shown.
fn words_of(shape: &egui::Shape, clip: Rect, out: &mut Vec<String>) {
    match shape {
        egui::Shape::Vec(all) => all.iter().for_each(|s| words_of(s, clip, out)),
        egui::Shape::Text(t) if clip.intersects(t.visual_bounding_rect()) => out.push(t.galley.text().to_string()),
        _ => {}
    }
}

impl Play {
    fn new(size: [u32; 2]) -> Try<Self> {
        let card = Card::new()?;
        let painter = Painter::new(card.gl.clone(), "", None, true).map_err(told)?;
        let ctx = Context::default();
        ctx.enable_accesskit();
        theme::install(&ctx);
        let mut desk = Desk::new(&ctx);
        desk.dialogs = false;
        let canvas = Canvas::new(&card.gl, size)?;
        Ok(Self {
            ctx,
            desk,
            painter,
            canvas,
            card,
            events: Vec::new(),
            dropped: Vec::new(),
            time: 0.0,
            held: Modifiers::NONE,
            names: Vec::new(),
            words: Vec::new(),
            slowest: 0.0,
        })
    }

    fn frame(&mut self) {
        self.time += 1.0 / 60.0;
        let size = vec2(self.canvas.size[0] as f32, self.canvas.size[1] as f32);
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
            time: Some(self.time),
            predicted_dt: 1.0 / 60.0,
            focused: true,
            max_texture_side: Some(self.painter.max_texture_side()),
            events: std::mem::take(&mut self.events),
            dropped_files: std::mem::take(&mut self.dropped),
            ..RawInput::default()
        };
        self.canvas.clear(&self.card.gl);
        let begun = Instant::now();
        let desk = &mut self.desk;
        let mut out = self.ctx.run_ui(input, |ui| {
            desk.tick(ui.ctx());
            desk.show(ui);
        });
        self.slowest = self.slowest.max(begun.elapsed().as_secs_f64());
        if let Some(u) = out.platform_output.accesskit_update {
            self.names = u
                .nodes
                .iter()
                .filter_map(|(_, n)| {
                    let b = n.bounds()?;
                    let name = n.label().or(n.value())?.to_string();
                    let rect = Rect::from_min_max(pos2(b.x0 as f32, b.y0 as f32), pos2(b.x1 as f32, b.y1 as f32));
                    Some(Named { name, rect, acts: n.supports_action(egui::accesskit::Action::Click) })
                })
                .collect();
        }
        self.words.clear();
        out.shapes.iter().for_each(|s| words_of(&s.shape, s.clip_rect, &mut self.words));
        let shapes = self.ctx.tessellate(out.shapes, out.pixels_per_point);
        self.canvas.clear(&self.card.gl);
        self.painter.paint_and_update_textures(self.canvas.size, out.pixels_per_point, &shapes, &mut out.textures_delta);
    }

    fn event(&mut self, e: Event) {
        self.events.push(e);
        self.frame();
    }

    fn hold(&mut self, m: Modifiers) {
        self.held = m;
        self.event(Event::ModifiersChanged(m));
    }

    fn button(&mut self, pos: Pos2, button: PointerButton, pressed: bool) {
        self.event(Event::PointerButton { pos, button, pressed, modifiers: self.held });
    }

    fn click(&mut self, p: Pos2, b: PointerButton) {
        self.event(Event::PointerMoved(p));
        self.button(p, b, true);
        self.button(p, b, false);
        self.frame();
    }

    fn drag(&mut self, a: Pos2, b: Pos2, button: PointerButton) {
        self.event(Event::PointerMoved(a));
        self.button(a, button, true);
        for i in 1..=12 {
            self.event(Event::PointerMoved(a + (b - a) * (i as f32 / 12.0)));
        }
        self.button(b, button, false);
        self.frame();
    }

    fn wait(&mut self) -> Try<()> {
        let begun = Instant::now();
        loop {
            self.frame();
            if self.desk.resting() {
                break;
            }
            if begun.elapsed() > Duration::from_secs(1200) {
                return Err("it did not get ready in 20 minutes".into());
            }
            if !self.desk.resting() {
                std::thread::sleep(Duration::from_millis(15));
            }
        }
        // Words that a picture brought with it, and the place of the mouse
        self.frame();
        self.frame();
        Ok(())
    }

    fn step(&mut self, line: &str) -> Try<()> {
        let (name, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let rest = rest.trim();
        let n: Vec<f32> = rest.split_whitespace().map_while(|w| w.parse().ok()).collect();
        let at = |i: usize| match n.get(2 * i..2 * i + 2) {
            Some(p) => Ok(pos2(p[0], p[1])),
            None => Err(format!("{name} needs a place: {name} 700 300")),
        };
        match name {
            "size" => {
                let size = size(rest)?;
                std::mem::replace(&mut self.canvas, Canvas::new(&self.card.gl, size)?).drop(&self.card.gl);
                self.frame();
            }
            "do" => {
                self.desk.run(rest)?;
                self.frame();
            }
            "wait" => self.wait()?,
            "frames" => (0..n.first().map_or(1, |n| *n as usize)).for_each(|_| self.frame()),
            "press" | "twice" => {
                let same = |x: &&Named| x.acts && x.name == rest;
                let like = |x: &&Named| x.acts && x.name.starts_with(rest);
                let r = self.names.iter().find(same).or(self.names.iter().find(like)).map(|x| x.rect).ok_or_else(|| {
                    let all: Vec<&str> = self.names.iter().filter(|n| n.acts).map(|n| n.name.as_str()).collect();
                    format!("nothing to press is called {rest:?}. There are: {}", all.join(" | "))
                })?;
                if !Rect::from_min_size(Pos2::ZERO, vec2(self.canvas.size[0] as f32, self.canvas.size[1] as f32)).contains(r.center()) {
                    return Err(format!("{rest:?} is outside of the window at {:?}", r.center()));
                }
                self.click(r.center(), PointerButton::Primary);
                if name == "twice" {
                    self.click(r.center(), PointerButton::Primary);
                }
            }
            "click" => self.click(at(0)?, PointerButton::Primary),
            "right" => self.click(at(0)?, PointerButton::Secondary),
            "double" => {
                self.click(at(0)?, PointerButton::Primary);
                self.click(at(0)?, PointerButton::Primary);
            }
            "shift" => {
                self.hold(Modifiers::SHIFT);
                self.click(at(0)?, PointerButton::Primary);
                self.hold(Modifiers::NONE);
            }
            "move" => {
                self.event(Event::PointerMoved(at(0)?));
                self.frame();
            }
            "leave" => self.event(Event::PointerGone),
            "drag" => self.drag(at(0)?, at(1)?, PointerButton::Primary),
            "slide" => self.drag(at(0)?, at(1)?, PointerButton::Secondary),
            "wheel" => {
                self.event(Event::PointerMoved(at(0)?));
                let delta = Vec2::new(0.0, n.get(2).copied().unwrap_or(1.0));
                self.event(Event::MouseWheel {
                    unit: MouseWheelUnit::Line,
                    delta,
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Unknown,
                    modifiers: self.held,
                });
                for _ in 0..20 {
                    self.frame();
                }
            }
            "key" => {
                let (m, k) = rest.strip_prefix("ctrl ").map_or((Modifiers::NONE, rest), |k| (Modifiers::COMMAND | Modifiers::CTRL, k));
                let key = Key::from_name(k).ok_or_else(|| format!("there is no key {k:?}"))?;
                self.hold(m);
                for pressed in [true, false] {
                    self.event(Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: m });
                }
                self.hold(Modifiers::NONE);
            }
            "type" => self.event(Event::Text(rest.to_string())),
            "expect" => {
                self.frame();
                if !self.words.iter().any(|w| w.contains(rest)) {
                    return Err(format!("nothing on the screen says {rest:?}. It says: {}", self.words.join(" | ")));
                }
            }
            "without" => {
                self.frame();
                if self.words.iter().any(|w| w.contains(rest)) {
                    return Err(format!("the screen says {rest:?}"));
                }
            }
            "drop" => {
                self.dropped.push(Arc::new(Dropped(rest.into())));
                self.frame();
            }
            "names" => self.names.iter().for_each(|n| println!("{:?} {} {}", n.rect, if n.acts { "*" } else { " " }, n.name)),
            // In the middle of a job, where "shot" would wait for its end
            "snap" => {
                self.frame();
                store(rest, self.canvas.size, &self.canvas.read(&self.card.gl))?;
            }
            "shot" => {
                self.wait()?;
                store(rest, self.canvas.size, &self.canvas.read(&self.card.gl))?;
            }
            _ => return Err(format!("a script cannot {name:?}")),
        }
        Ok(())
    }
}

/// A file as it arrives when it is dropped on the window.
#[derive(Debug)]
struct Dropped(std::path::PathBuf);

impl egui::DroppedFile for Dropped {
    fn path(&self) -> &std::path::Path {
        &self.0
    }

    fn bytes(&self) -> Result<Vec<u8>, String> {
        std::fs::read(&self.0).map_err(|e| e.to_string())
    }
}

fn size(text: &str) -> Try<[u32; 2]> {
    let two: Vec<u32> = text.split('x').filter_map(|w| w.trim().parse().ok()).filter(|v| (200..=8000).contains(v)).collect();
    two.try_into().map_err(|_| format!("a size looks like 1440x810, not {text:?}"))
}

pub fn run(args: &[String]) -> Try<()> {
    let file = args.get(1).ok_or("--script steps.txt")?;
    let text = std::fs::read_to_string(file).map_err(|e| format!("{file}: {e}"))?;
    let mut p = Play::new([1360, 860])?;
    p.wait()?;
    let begun = Instant::now();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if !line.is_empty() && !line.starts_with('#') {
            println!("{:>6.1} s  {line}", begun.elapsed().as_secs_f64());
            p.step(line).map_err(|e| format!("line {}, {line}: {e}", i + 1))?;
        }
    }
    println!("{} steps, slowest frame {:.0} ms", text.lines().filter(|l| !l.trim().is_empty()).count(), 1e3 * p.slowest);
    Ok(())
}

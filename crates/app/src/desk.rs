//! What the window knows, and everything that can be done in it. Work happens in threads of its own,
//! the window only asks and listens.

use crate::browse::{Row, What, clean};
use crate::{pages, standard};
use egui::{Context, Ui};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use zipwright_engine::other::{self, Format, List};
use zipwright_engine::pack::{self, Level};
use zipwright_engine::progress::{CELLS, Stopped};
use zipwright_engine::secret::Locked;
use zipwright_engine::unpack::{self, Plan};
use zipwright_engine::zip::{Entry, Kind};
use zipwright_engine::{Progress, text};

pub struct Archive {
    pub path: PathBuf,
    pub entries: Vec<Entry>,
    pub size: u64,
    pub target: PathBuf,
    pub free: bool,
    pub overwrite: bool,
    /// Begun before and not finished
    pub begun: bool,
    pub plan: Option<Result<Plan, String>>,
    pub format: Format,
    pub parts: usize,
    /// Names with "/" everywhere, one for each entry
    pub names: Vec<String>,
    pub search: String,
    pub sort: (Column, bool),
    /// The folder that is shown, with "/" at its end, empty for the first one
    pub folder: String,
    pub rows: Vec<Row>,
    pub picked: BTreeSet<usize>,
    pub anchor: Option<usize>,
    /// Has to come into sight
    pub show_row: Option<usize>,
    /// Some of it needs a password.
    pub locked: bool,
    pub password: String,
    pub wrong: bool,
    /// A folder of the archive that is left away
    base: String,
}

/// An archive that does not even show its list without a password
pub struct Closed {
    pub path: PathBuf,
    /// The next letters go into the field.
    pub focus: bool,
    pub password: String,
    pub wrong: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Column {
    Name,
    Size,
    Packed,
    Changed,
}

pub struct Packing {
    pub what: Vec<PathBuf>,
    pub out: PathBuf,
    pub level: Level,
    /// Number of files and their size
    pub found: Option<Result<(u64, u64), String>>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Work {
    Unpack { free: bool },
    Pack,
    Test,
}

/// One look at the progress, for the chart
#[derive(Clone, Copy)]
pub struct Look {
    pub at: f32,
    pub done: u64,
    pub written: u64,
    pub freed: u64,
}

pub struct Running {
    pub work: Work,
    pub title: String,
    pub archive: u64,
    pub progress: Arc<Progress>,
    pub begun: Instant,
    pub looks: Vec<Look>,
    thread: Option<JoinHandle<()>>,
}

pub struct Done {
    pub work: Work,
    pub title: String,
    pub stopped: bool,
    pub error: Option<String>,
    pub files: u64,
    pub size: u64,
    pub packed: u64,
    pub archive: u64,
    pub seconds: f64,
    pub peak: u64,
    pub gone: bool,
    pub failed: Vec<(String, String)>,
    pub notes: Vec<String>,
    pub looks: Vec<Look>,
    pub map: Vec<f32>,
    /// To look at the result
    pub open: Option<PathBuf>,
    /// The password was missing or wrong.
    locked: Option<Locked>,
}

pub enum Page {
    Start,
    Archive(Box<Archive>),
    Closed(Closed),
    Pack(Packing),
    Running(Running),
    Done(Box<Done>),
}

enum Tell {
    Archive(u64, PathBuf, String, anyhow::Result<List>),
    /// A single file was unpacked to look at it.
    Look(u64, Result<PathBuf, String>),
    Plan(u64, Result<Plan, String>),
    Found(u64, Result<(u64, u64), String>),
    Done(Box<Done>),
}

pub struct Desk {
    pub page: Page,
    pub message: Option<String>,
    /// The same, but nothing bad
    pub info: Option<String>,
    /// The archive on which a job was started, to go back to it
    pub back: Option<Box<Archive>>,
    /// Unpack the next archive without a question, and close the window after it.
    pub at_once: bool,
    /// Copies of files that were opened
    copies: Vec<PathBuf>,
    /// Off in scripts, where nobody could answer them
    pub dialogs: bool,
    ctx: Context,
    send: Sender<Tell>,
    get: Receiver<Tell>,
    /// Only the answer to the last question counts.
    asked: u64,
    waiting: bool,
}

pub enum Do {
    AskArchive,
    AskFiles,
    AskFolder,
    AskTarget,
    AskOut,
    Free(bool),
    Overwrite(bool),
    /// A row was opened.
    Enter(usize),
    Up,
    Folder(String),
    Unlock,
    UnpackPicked,
    Back,
    Standard,
    Level(Level),
    Unpack,
    Pack,
    Test,
    Stop,
    Show(PathBuf),
    Home,
}

fn words(e: anyhow::Error) -> String {
    format!("{e:#}")
}

pub fn name_of(p: &Path) -> String {
    p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned())
}

impl Desk {
    pub fn new(ctx: &Context) -> Self {
        let (send, get) = channel();
        sweep();
        Self {
            page: Page::Start,
            message: None,
            info: None,
            back: None,
            at_once: false,
            copies: Vec::new(),
            dialogs: true,
            ctx: ctx.clone(),
            send,
            get,
            asked: 0,
            waiting: false,
        }
    }

    pub fn resting(&self) -> bool {
        !self.waiting && !matches!(self.page, Page::Running(_))
    }

    /// Does something in a thread and tells about it later.
    fn ask(&mut self, f: impl FnOnce(u64) -> Tell + Send + 'static) {
        self.asked += 1;
        self.waiting = true;
        let (n, send, ctx) = (self.asked, self.send.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let _ = send.send(f(n));
            ctx.request_repaint();
        });
    }

    /// One zip file is opened, everything else is packed.
    pub fn take(&mut self, files: Vec<PathBuf>) {
        if files.is_empty() || matches!(self.page, Page::Running(_)) {
            return;
        }
        self.message = None;
        self.info = None;
        if let [one] = &files[..]
            && other::is_archive(one)
        {
            let path = one.canonicalize().unwrap_or_else(|_| one.clone());
            self.read(path, String::new());
            return;
        }
        self.take_to_pack(files);
    }

    fn read(&mut self, path: PathBuf, password: String) {
        self.ask(move |n| {
            let r = other::list(&path, Some(&password[..]).filter(|p| !p.is_empty()));
            Tell::Archive(n, path, password, r)
        });
    }

    fn plan(&mut self) {
        let Page::Archive(a) = &mut self.page else { return };
        let (path, o) = (a.path.clone(), a.options());
        self.ask(move |n| Tell::Plan(n, unpack::check(&path, &o).map_err(words)));
    }

    pub fn tick(&mut self, ctx: &Context) {
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
        self.take(dropped);
        while let Ok(t) = self.get.try_recv() {
            self.hear(t);
        }
        if let Page::Running(r) = &mut self.page {
            r.look();
            ctx.request_repaint_after(Duration::from_millis(33));
        }
    }

    fn hear(&mut self, t: Tell) {
        let now = |n: u64| n == self.asked;
        match t {
            Tell::Archive(n, path, password, r) if now(n) => {
                self.waiting = false;
                match r {
                    Ok(List { format, entries, size, parts }) => {
                        let target = unpack::default_target(&path);
                        let begun = unpack::begun(&path);
                        let mut a = Archive {
                            path,
                            entries,
                            size,
                            target,
                            free: begun,
                            overwrite: false,
                            begun,
                            plan: None,
                            format,
                            parts,
                            names: Vec::new(),
                            search: String::new(),
                            sort: (Column::Name, false),
                            folder: String::new(),
                            rows: Vec::new(),
                            picked: BTreeSet::new(),
                            anchor: None,
                            show_row: None,
                            locked: false,
                            password,
                            wrong: false,
                            base: String::new(),
                        };
                        a.locked = a.entries.iter().any(|e| e.encrypted);
                        a.names = a.entries.iter().map(|e| clean(&e.name, e.kind)).collect();
                        // One folder in the archive and one around it would be one too many.
                        if self.at_once
                            && !begun
                            && let Some(f) = a.only_folder()
                        {
                            let named = a.path.with_file_name(f.trim_end_matches('/'));
                            if !named.exists() {
                                a.target = named;
                                a.base = f;
                            }
                        }
                        a.arrange();
                        self.page = Page::Archive(Box::new(a));
                        self.plan();
                    }
                    Err(e) => match e.downcast_ref::<Locked>() {
                        Some(l) => self.page = Page::Closed(Closed { path, focus: true, password, wrong: l.wrong }),
                        None => {
                            self.at_once = false;
                            self.message = Some(format!("{}: {e:#}", name_of(&path)));
                        }
                    },
                }
            }
            Tell::Plan(n, r) if now(n) => {
                self.waiting = false;
                if let Page::Archive(a) = &mut self.page {
                    let good = r.as_ref().is_ok_and(|p| p.need <= p.have);
                    a.plan = Some(r);
                    // A password is typed first.
                    if self.at_once && good && (!a.locked || !a.password.is_empty()) {
                        self.act(Do::Unpack);
                    }
                }
            }
            Tell::Look(n, r) if now(n) => {
                self.waiting = false;
                self.info = None;
                match r {
                    Ok(p) => {
                        self.info = Some(format!("{} is open as a copy. Changes to it do not get into the archive.", name_of(&p)));
                        self.open(&p);
                    }
                    Err(e) => self.message = Some(e),
                }
            }
            Tell::Found(n, r) if now(n) => {
                self.waiting = false;
                if let Page::Pack(p) = &mut self.page {
                    p.found = Some(r);
                }
            }
            Tell::Done(mut d) => {
                if let Page::Running(r) = &mut self.page {
                    r.look();
                    d.looks = std::mem::take(&mut r.looks);
                    d.map = r.progress.map();
                }
                if let Some(l) = d.locked
                    && let Some(mut a) = self.back.take()
                {
                    a.wrong = l.wrong;
                    self.message = Some(l.to_string());
                    self.page = Page::Archive(a);
                    return;
                }
                let clean = d.error.is_none() && !d.stopped && d.failed.is_empty() && d.notes.is_empty();
                if std::mem::take(&mut self.at_once) && clean {
                    self.ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                if d.gone || (d.work == Work::Unpack { free: true }) {
                    self.back = None;
                }
                self.page = Page::Done(d);
            }
            _ => {}
        }
    }

    fn start(&mut self, work: Work, title: String, archive: u64, f: impl FnOnce(&Progress, &mut Done) -> anyhow::Result<()> + Send + 'static) {
        let progress = Arc::new(Progress::default());
        let (p, send, ctx, t) = (progress.clone(), self.send.clone(), self.ctx.clone(), title.clone());
        let begun = Instant::now();
        let thread = std::thread::spawn(move || {
            let mut d = Done {
                work,
                title: t,
                stopped: false,
                error: None,
                files: 0,
                size: 0,
                packed: 0,
                archive,
                seconds: 0.0,
                peak: 0,
                gone: false,
                failed: Vec::new(),
                notes: Vec::new(),
                looks: Vec::new(),
                map: vec![0.0; CELLS],
                open: None,
                locked: None,
            };
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&p, &mut d)));
            d.seconds = begun.elapsed().as_secs_f64();
            match r {
                Ok(Ok(())) => {}
                Ok(Err(e)) if e.is::<Stopped>() => d.stopped = true,
                Ok(Err(e)) if e.is::<Locked>() => d.locked = e.downcast_ref().copied(),
                Ok(Err(e)) => d.error = Some(words(e)),
                Err(_) => d.error = Some("Zipwright made a mistake. Please report it".into()),
            }
            let _ = send.send(Tell::Done(Box::new(d)));
            ctx.request_repaint();
        });
        self.message = None;
        self.info = None;
        let from = std::mem::replace(&mut self.page, Page::Start);
        self.back = if let Page::Archive(a) = from { Some(a) } else { None };
        self.page = Page::Running(Running { work, title, archive, progress, begun, looks: Vec::new(), thread: Some(thread) });
    }

    pub fn act(&mut self, d: Do) {
        match d {
            Do::AskArchive => {
                if let Some(f) = self.dialog(|d| d.add_filter("Archives", &["zip", "rar", "7z"]).add_filter("All files", &["*"]).pick_file()) {
                    self.take(vec![f]);
                }
            }
            Do::AskFiles => {
                if let Some(f) = self.dialog(|d| d.pick_files()) {
                    self.take_to_pack(f);
                }
            }
            Do::AskFolder => {
                if let Some(f) = self.dialog(|d| d.pick_folders()) {
                    self.take_to_pack(f);
                }
            }
            Do::AskTarget => {
                let name = if let Page::Archive(a) = &self.page { a.path.file_stem().map(PathBuf::from).unwrap_or_default() } else { return };
                if let Some(f) = self.dialog(|d| d.set_title("The files go into a new folder in here").pick_folder())
                    && let Page::Archive(a) = &mut self.page
                {
                    a.target = f.join(name);
                    a.plan = None;
                    self.plan();
                }
            }
            Do::AskOut => {
                let Page::Pack(p) = &self.page else { return };
                let (folder, name) = (p.out.parent().map(Path::to_path_buf).unwrap_or_default(), name_of(&p.out));
                if let Some(f) = self.dialog(|d| d.set_directory(unpack::show(&folder)).set_file_name(name).add_filter("Zip files", &["zip"]).save_file())
                    && let Page::Pack(p) = &mut self.page
                {
                    p.out = f;
                }
            }
            Do::Free(free) => {
                if let Page::Archive(a) = &mut self.page
                    && a.free != free
                    && !a.begun
                {
                    a.free = free;
                    a.plan = None;
                    self.plan();
                }
            }
            Do::Overwrite(yes) => {
                if let Page::Archive(a) = &mut self.page {
                    a.overwrite = yes;
                }
            }
            Do::Level(l) => {
                if let Page::Pack(p) = &mut self.page {
                    p.level = l;
                }
            }
            Do::Enter(k) => {
                let Page::Archive(a) = &mut self.page else { return };
                match a.rows.get(k).map(|r| (&r.what, &r.name)) {
                    Some((What::Folder, name)) => {
                        let to = format!("{}{name}/", a.folder);
                        a.go(to);
                    }
                    Some((What::File(i), _)) => {
                        let i = *i;
                        self.look_at(i);
                    }
                    None => {}
                }
            }
            Do::Up => {
                if let Page::Archive(a) = &mut self.page
                    && !a.folder.is_empty()
                {
                    a.up();
                }
            }
            Do::Folder(f) => {
                if let Page::Archive(a) = &mut self.page {
                    a.go(f);
                }
            }
            Do::Unlock => {
                if let Page::Closed(c) = &self.page
                    && !c.password.is_empty()
                {
                    let (path, password) = (c.path.clone(), c.password.clone());
                    self.read(path, password);
                }
            }
            Do::Back => {
                if let Some(a) = self.back.take() {
                    self.message = None;
                    self.page = Page::Archive(a);
                    if let Page::Archive(a) = &mut self.page {
                        a.plan = None;
                        a.base.clear();
                    }
                    self.plan();
                }
            }
            Do::Standard => {
                if self.dialogs {
                    match standard::add() {
                        Ok(()) => {
                            self.info = Some("Now choose Zipwright for .zip, .rar and .7z in the Windows settings. Only you can do that step.".into());
                            let _ = std::process::Command::new("explorer").arg("ms-settings:defaultapps?registeredAppUser=Zipwright").spawn();
                        }
                        Err(e) => self.message = Some(e),
                    }
                }
            }
            Do::Unpack | Do::UnpackPicked => {
                let Page::Archive(a) = &self.page else { return };
                let (path, mut o) = (a.path.clone(), a.options());
                let (mut title, size) = (name_of(&path), a.size);
                if matches!(d, Do::UnpackPicked) {
                    let only = a.picked_entries();
                    if only.is_empty() {
                        return;
                    }
                    title = format!("{} of {title}", text::files(only.iter().filter(|&&i| a.entries[i].kind != Kind::Folder).count() as u64));
                    (o.only, o.free) = (Some(only), false);
                    o.base = if a.search.is_empty() { a.folder.clone() } else { String::new() };
                }
                self.start(Work::Unpack { free: o.free }, title, size, move |p, d| {
                    d.open = Some(o.target.clone());
                    let r = unpack::run(&path, &o, p)?;
                    (d.files, d.size, d.peak, d.gone, d.failed, d.notes) = (r.files, r.size, r.peak, r.archive_gone, r.failed, r.notes);
                    Ok(())
                });
            }
            Do::Test => {
                let Page::Archive(a) = &self.page else { return };
                let (path, password) = (a.path.clone(), a.options().password);
                self.start(Work::Test, name_of(&path), a.size, move |p, d| {
                    d.failed = unpack::test(&path, password.as_deref(), p)?;
                    (d.files, d.size) = (p.files_total.load(Relaxed), p.total.load(Relaxed));
                    Ok(())
                });
            }
            Do::Pack => {
                let Page::Pack(k) = &self.page else { return };
                let (what, out, level) = (k.what.clone(), k.out.clone(), k.level);
                // The dialog has already asked about a file that is there.
                let o = pack::Options { level, overwrite: true, threads: None };
                self.start(Work::Pack, name_of(&out), 0, move |p, d| {
                    let r = pack::run(&what, &out, &o, p)?;
                    (d.files, d.size, d.packed, d.failed, d.notes) = (r.files, r.size, r.packed, r.failed, r.notes);
                    d.open = out.parent().map(Path::to_path_buf);
                    Ok(())
                });
            }
            Do::Stop => {
                if let Page::Running(r) = &self.page {
                    r.progress.stop();
                }
            }
            Do::Show(p) => {
                self.open(&p);
            }
            Do::Home => {
                self.asked += 1;
                self.waiting = false;
                self.message = None;
                self.info = None;
                self.back = None;
                self.at_once = false;
                self.page = Page::Start;
            }
        }
    }

    fn open(&mut self, p: &Path) {
        let program = if cfg!(windows) {
            "explorer"
        } else if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        };
        if self.dialogs && std::process::Command::new(program).arg(unpack::show(p)).spawn().is_err() {
            self.message = Some(format!("{} could not be opened", name_of(p)));
        }
    }

    /// Unpacks one file into a folder for such copies and opens it.
    fn look_at(&mut self, i: usize) {
        let Page::Archive(a) = &self.page else { return };
        let mut o = a.options();
        if a.entries[i].encrypted && a.password.is_empty() {
            self.message = Some(Locked { wrong: false }.to_string());
            return;
        }
        let path = a.path.clone();
        let base = a.names[i].rsplit_once('/').map_or(String::new(), |(f, _)| format!("{f}/"));
        self.info = Some(format!("Unpacking {} to open it…", a.names[i]));
        self.message = None;
        let at = copies().join(format!("{}-{}", std::process::id(), self.copies.len()));
        self.copies.push(at.clone());
        (o.target, o.only, o.free, o.base, o.overwrite) = (at.clone(), Some(vec![i]), false, base, true);
        self.ask(move |n| {
            let get = || -> anyhow::Result<PathBuf> {
                let r = unpack::run(&path, &o, &Progress::default())?;
                if let Some((name, why)) = r.failed.first() {
                    anyhow::bail!("{name}: {why}");
                }
                let p = std::fs::read_dir(&at)?.next().ok_or_else(|| anyhow::anyhow!("The file did not come out"))??.path();
                let mut may = p.metadata()?.permissions();
                may.set_readonly(true);
                let _ = std::fs::set_permissions(&p, may);
                Ok(p)
            };
            Tell::Look(n, get().map_err(words))
        });
    }

    /// Chosen to be packed, so also an archive is packed.
    pub fn take_to_pack(&mut self, files: Vec<PathBuf>) {
        if !files.is_empty() {
            let out = pack::default_archive(&files);
            self.message = None;
            self.info = None;
            self.page = Page::Pack(Packing { what: files.clone(), out, level: Level::Normal, found: None });
            self.ask(move |n| Tell::Found(n, pack::find(&files, &Progress::default()).map(|f| (f.files(), f.size())).map_err(words)));
        }
    }

    fn dialog<T>(&self, f: impl FnOnce(rfd::FileDialog) -> Option<T>) -> Option<T> {
        if self.dialogs { f(rfd::FileDialog::new()) } else { None }
    }

    /// Commands of scripts
    pub fn run(&mut self, command: &str) -> Result<(), String> {
        let (word, rest) = command.split_once(' ').unwrap_or((command, ""));
        match (word, &mut self.page) {
            ("target", Page::Archive(a)) => {
                a.target = rest.into();
                a.plan = None;
                self.plan();
            }
            ("out", Page::Pack(p)) => p.out = rest.into(),
            // Waits until so much of a job is done
            ("until", Page::Running(r)) => {
                let share: f64 = rest.parse().map_err(|_| "until needs a number")?;
                while !r.thread.as_ref().is_none_or(JoinHandle::is_finished) {
                    r.look();
                    let p = &r.progress;
                    if p.total.load(Relaxed) > 0 && p.done.load(Relaxed) as f64 >= share * p.total.load(Relaxed) as f64 {
                        return Ok(());
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                return Err("the job was over before".into());
            }
            _ => return Err(format!("{command:?} is not possible here")),
        }
        Ok(())
    }

    pub fn show(&mut self, ui: &mut Ui) {
        if let Some(d) = pages::show(self, ui) {
            self.act(d);
        }
    }
}

impl Drop for Desk {
    /// Lets a job stop at a good place before the window goes.
    fn drop(&mut self) {
        if let Page::Running(r) = &mut self.page {
            r.progress.stop();
            if let Some(t) = r.thread.take() {
                let _ = t.join();
            }
        }
        for c in &self.copies {
            // One that is still open in another program stays until the next day.
            let _ = std::fs::remove_dir_all(c);
        }
    }
}

fn copies() -> PathBuf {
    std::env::temp_dir().join("zipwright-open")
}

/// Takes away copies that an earlier window could not.
fn sweep() {
    for e in std::fs::read_dir(copies()).into_iter().flatten().flatten() {
        let old = e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|e| e > Duration::from_secs(24 * 3600)));
        if old {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

impl Running {
    pub fn look(&mut self) {
        let at = self.begun.elapsed().as_secs_f32();
        // Less often in a long job, so that the chart stays small
        let step = (at / 600.0).max(0.03);
        if self.looks.last().is_some_and(|l| at - l.at < step) {
            return;
        }
        let p = &self.progress;
        self.looks.push(Look { at, done: p.done.load(Relaxed), written: p.written.load(Relaxed), freed: p.freed.load(Relaxed) });
        if self.looks.len() > 2400 {
            let mut k = 0;
            self.looks.retain(|_| {
                k += 1;
                k % 2 == 1
            });
        }
    }

    /// Bytes for each second, over the last three
    pub fn speed(&self) -> f64 {
        let Some(last) = self.looks.last() else { return 0.0 };
        let first = self.looks.iter().rev().find(|l| last.at - l.at > 3.0).or(self.looks.first()).unwrap_or(last);
        let t = f64::from(last.at - first.at);
        if t > 0.2 { last.done.saturating_sub(first.done) as f64 / t } else { 0.0 }
    }

    pub fn left(&self) -> Option<String> {
        let p = &self.progress;
        let left = p.total.load(Relaxed).saturating_sub(p.done.load(Relaxed));
        let v = self.speed();
        (v > 0.0 && self.begun.elapsed().as_secs() > 1).then(|| text::time((left as f64 / v).ceil()))
    }
}

impl Archive {
    pub fn options(&self) -> unpack::Options {
        unpack::Options {
            target: self.target.clone(),
            free: self.free,
            overwrite: self.overwrite,
            password: Some(self.password.clone()).filter(|p| !p.is_empty()),
            base: self.base.clone(),
            ..Default::default()
        }
    }

    pub fn files(&self) -> u64 {
        self.entries.iter().filter(|e| e.kind != Kind::Folder).count() as u64
    }
}

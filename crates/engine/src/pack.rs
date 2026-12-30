//! Packing on all cores. Small files are packed whole, large ones in pieces, many at the same time.
//! One thread writes them in the right order.

use crate::deflate::{Compressor, END, stored_piece};
use crate::disk;
use crate::progress::{Progress, Stopped};
use crate::text;
use crate::zip::{MOST_PIECES, Piece, Pieces, Written, ending};
use anyhow::{Context, Error, Result, bail, ensure};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Condvar, Mutex};
use std::time::SystemTime;

const PIECE: u64 = 1 << 20;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Level {
    /// No compression at all
    Store,
    Fast,
    #[default]
    Normal,
    /// Slow
    Small,
}

impl Level {
    fn number(self) -> u8 {
        match self {
            Self::Store => 0,
            Self::Fast => 1,
            Self::Normal => 5,
            Self::Small => 12,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Options {
    pub level: Level,
    pub overwrite: bool,
    pub threads: Option<usize>,
}

#[derive(Debug, Default)]
pub struct Report {
    pub files: u64,
    pub size: u64,
    pub packed: u64,
    pub failed: Vec<(String, String)>,
    pub notes: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    File,
    Folder,
    Link,
}

pub struct Source {
    path: PathBuf,
    name: String,
    kind: Kind,
    pub size: u64,
    modified: SystemTime,
    mode: Option<u32>,
}

/// All files and folders below some places
#[derive(Default)]
pub struct Found {
    pub list: Vec<Source>,
    pub failed: Vec<(String, String)>,
    pub notes: Vec<String>,
}

impl Found {
    pub fn size(&self) -> u64 {
        self.list.iter().map(|s| s.size).sum()
    }

    pub fn files(&self) -> u64 {
        self.list.iter().filter(|s| s.kind != Kind::Folder).count() as u64
    }
}

/// The name that an archive of these things gets if nobody says something else
pub fn default_archive(what: &[PathBuf]) -> PathBuf {
    let first = what.first().map(|p| p.canonicalize().unwrap_or_else(|_| p.clone())).unwrap_or_default();
    let folder = first.parent().unwrap_or(Path::new(".")).to_path_buf();
    let from = if what.len() == 1 { &first } else { &folder };
    let name = if what.len() == 1 && first.is_file() { from.file_stem() } else { from.file_name() };
    let name = name.map_or("archive".into(), |n| n.to_string_lossy().into_owned());
    let named = |n: u32| folder.join(if n == 1 { format!("{name}.zip") } else { format!("{name} ({n}).zip") });
    (1..).map(named).find(|p| !p.exists()).expect("some number is free")
}

pub fn find(what: &[PathBuf], progress: &Progress) -> Result<Found> {
    let mut out = Found::default();
    let mut tops = std::collections::HashSet::new();
    let mut links = 0;
    for top in what {
        let whole = top.canonicalize().with_context(|| format!("Cannot open {}", top.display()))?;
        // The root of a disk has no name, then its content goes in directly.
        let base = whole.file_name().map(|n| n.to_string_lossy().into_owned());
        if let Some(b) = &base {
            ensure!(tops.insert(b.to_lowercase()), "Two of the things to pack are called {b:?}. Pack them one by one");
        }
        for e in walkdir::WalkDir::new(&whole).sort_by_file_name() {
            if progress.stopped() {
                return Err(Stopped.into());
            }
            let e = match e {
                Ok(e) => e,
                Err(e) => {
                    let name = e.path().map(|p| p.display().to_string()).unwrap_or_default();
                    out.failed.push((name, e.io_error().map_or("cannot be read".into(), |e| e.to_string())));
                    continue;
                }
            };
            let below = e.path().strip_prefix(&whole).expect("it is below");
            let parts: Vec<_> = base.iter().cloned().chain(below.iter().map(|p| p.to_string_lossy().into_owned())).collect();
            let mut name = parts.join("/");
            if name.is_empty() {
                continue;
            }
            let t = e.file_type();
            let kind = if t.is_dir() {
                name.push('/');
                Kind::Folder
            } else if t.is_symlink() {
                if cfg!(windows) {
                    links += 1;
                    continue;
                }
                Kind::Link
            } else if t.is_file() {
                Kind::File
            } else {
                out.notes.push(format!("{name} is not a normal file, it was left out"));
                continue;
            };
            let m = match e.metadata() {
                Ok(m) => m,
                Err(e) => {
                    out.failed.push((name, e.to_string()));
                    continue;
                }
            };
            if name.len() > 65535 {
                out.failed.push((name, "its path is too long for a zip file".into()));
                continue;
            }
            #[cfg(unix)]
            let mode = Some(std::os::unix::fs::PermissionsExt::mode(&m.permissions()));
            #[cfg(not(unix))]
            let mode = None;
            let size = if kind == Kind::File { m.len() } else { 0 };
            out.list.push(Source { path: e.into_path(), name, kind, size, modified: m.modified().unwrap_or(SystemTime::UNIX_EPOCH), mode });
        }
    }
    if links > 0 {
        out.notes.push(format!("{} are links to other places, they were left out", text::files(links)));
    }
    Ok(out)
}

/// The size of the pieces of a large file, so that not too many are needed
fn piece_size(size: u64) -> u64 {
    let mut p = PIECE;
    while size.div_ceil(p) > MOST_PIECES && p < 64 << 20 {
        p *= 2;
    }
    p
}

/// A thing to pack: a whole file, or one piece of it
#[derive(Clone, Copy)]
struct Unit {
    source: usize,
    /// None for a whole file
    piece: Option<u64>,
}

struct Packed {
    data: Vec<u8>,
    plain: u64,
    crc: u32,
    deflate: bool,
}

struct Line {
    next: usize,
    /// How many units are already written
    written: usize,
    ready: BTreeMap<usize, Result<Packed>>,
}

/// Data that is already compressed does not get smaller. A few samples show that quickly.
fn dense(c: &mut Compressor, data: &[u8]) -> bool {
    const SAMPLE: usize = 8 * 1024;
    if data.len() < SAMPLE * 8 {
        return false;
    }
    let step = (data.len() - SAMPLE) / 3;
    let (mut before, mut after) = (0, 0);
    for k in 0..4 {
        let s = &data[k * step..][..SAMPLE];
        before += s.len();
        after += c.whole(s).len();
    }
    after * 100 > before * 98
}

fn units(list: &[Source]) -> Vec<Unit> {
    let mut out = Vec::new();
    for (i, s) in list.iter().enumerate() {
        if s.kind == Kind::File && s.size > PIECE {
            out.extend((0..s.size.div_ceil(piece_size(s.size))).map(|k| Unit { source: i, piece: Some(k) }));
        } else {
            out.push(Unit { source: i, piece: None });
        }
    }
    out
}

struct Tools {
    compress: Option<Compressor>,
    quick: Compressor,
    plain: Vec<u8>,
    /// The large file that this thread had last
    open: Option<(usize, File)>,
}

fn pack_unit(list: &[Source], u: Unit, t: &mut Tools) -> Result<Packed> {
    let s = &list[u.source];
    let Some(k) = u.piece else {
        let data = match s.kind {
            Kind::Folder => Vec::new(),
            Kind::Link => std::fs::read_link(&s.path)?.to_string_lossy().into_owned().into_bytes(),
            Kind::File => {
                let mut f = File::open(&s.path)?;
                let mut v = Vec::with_capacity(s.size as usize + 1);
                // It may have grown since it was found, but what is taken stays small.
                std::io::Read::read_to_end(&mut std::io::Read::take(&mut f, 64 << 20), &mut v)?;
                v
            }
        };
        let (crc, plain) = (crc32fast::hash(&data), data.len() as u64);
        if let Some(c) = t.compress.as_mut().filter(|_| s.kind == Kind::File && !data.is_empty())
            && !dense(&mut t.quick, &data)
        {
            let packed = c.whole(&data);
            if packed.len() < data.len() {
                return Ok(Packed { data: packed, plain, crc, deflate: true });
            }
        }
        return Ok(Packed { data, plain, crc, deflate: false });
    };
    if t.open.as_ref().is_none_or(|o| o.0 != u.source) {
        t.open = Some((u.source, File::open(&s.path)?));
    }
    let f = &t.open.as_ref().expect("just opened").1;
    let each = piece_size(s.size);
    let n = each.min(s.size - k * each) as usize;
    t.plain.resize(n, 0);
    disk::read_exact_at(f, &mut t.plain, k * each).context("it changed while it was packed")?;
    let crc = crc32fast::hash(&t.plain);
    let data = match &mut t.compress {
        None => return Ok(Packed { data: t.plain.clone(), plain: n as u64, crc, deflate: false }),
        Some(_) if dense(&mut t.quick, &t.plain) => stored_piece(&t.plain),
        Some(c) => c.piece(&t.plain),
    };
    Ok(Packed { data, plain: n as u64, crc, deflate: true })
}

pub fn run(what: &[PathBuf], archive: &Path, o: &Options, progress: &Progress) -> Result<Report> {
    ensure!(!what.is_empty(), "There is nothing to pack");
    ensure!(o.overwrite || !archive.exists(), "{} is already there", archive.display());
    let mut found = find(what, progress)?;
    let folder = match archive.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let folder = folder.canonicalize().with_context(|| format!("There is no folder {}", folder.display()))?;
    let name = archive.file_name().context("The archive needs a name")?;
    let archive = folder.join(name);
    let mut half = name.to_os_string();
    half.push(".part");
    let half = folder.join(half);
    // An archive cannot contain itself.
    found.list.retain(|s| s.path != archive && s.path != half);
    ensure!(!found.list.is_empty(), "There is nothing to pack");
    // Files that cannot be opened are left out now, in the middle of a large one it would be too late.
    let Found { mut list, mut failed, notes } = found;
    list.retain(|s| {
        if s.kind != Kind::File || s.size <= PIECE {
            return true;
        }
        match File::open(&s.path) {
            Ok(_) => true,
            Err(e) => {
                failed.push((s.name.clone(), e.to_string()));
                false
            }
        }
    });
    progress.total.store(list.iter().map(|s| s.size).sum(), Relaxed);
    progress.files_total.store(list.iter().filter(|s| s.kind != Kind::Folder).count() as u64, Relaxed);

    let r = write_all(&list, &half, o, progress, &mut failed);
    let mut report = match r {
        Ok(r) => r,
        Err(e) => {
            let _ = std::fs::remove_file(&half);
            return Err(e);
        }
    };
    std::fs::rename(&half, &archive).with_context(|| format!("Cannot write {}", archive.display()))?;
    report.failed = failed;
    report.notes = notes;
    Ok(report)
}

fn write_all(list: &[Source], path: &Path, o: &Options, progress: &Progress, failed: &mut Vec<(String, String)>) -> Result<Report> {
    let units = units(list);
    let threads = o.threads.unwrap_or_else(|| std::thread::available_parallelism().map_or(4, |n| n.get())).max(1);
    let ahead = threads * 6;
    let line = Mutex::new(Line { next: 0, written: 0, ready: BTreeMap::new() });
    let (done, room) = (Condvar::new(), Condvar::new());
    let halt = AtomicBool::new(false);
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                let level = o.level.number();
                let mut tools = Tools { compress: (level > 0).then(|| Compressor::new(level)), quick: Compressor::new(1), plain: Vec::new(), open: None };
                loop {
                    let mut l = line.lock().unwrap();
                    while !halt.load(Relaxed) && l.next < units.len() && l.next >= l.written + ahead {
                        l = room.wait(l).unwrap();
                    }
                    if halt.load(Relaxed) || l.next >= units.len() {
                        return;
                    }
                    let i = l.next;
                    l.next += 1;
                    drop(l);
                    // A mistake in here must reach the writer, or it would wait forever.
                    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| pack_unit(list, units[i], &mut tools)));
                    let r = r.unwrap_or_else(|_| Err(Error::msg("Zipwright made a mistake with this file")));
                    line.lock().unwrap().ready.insert(i, r);
                    done.notify_one();
                }
            });
        }
        let r = write_in_order(list, &units, path, o, progress, failed, |i| {
            let mut l = line.lock().unwrap();
            l.written = i;
            room.notify_all();
            loop {
                if let Some(r) = l.ready.remove(&i) {
                    return r;
                }
                l = done.wait(l).unwrap();
            }
        });
        halt.store(true, Relaxed);
        // Whoever is about to wait has to see it.
        drop(line.lock().unwrap());
        room.notify_all();
        r
    })
}

fn write_in_order(
    list: &[Source],
    units: &[Unit],
    path: &Path,
    o: &Options,
    progress: &Progress,
    failed: &mut Vec<(String, String)>,
    mut get: impl FnMut(usize) -> Result<Packed>,
) -> Result<Report> {
    let file = File::create(path).with_context(|| format!("Cannot write {}", path.display()))?;
    let mut out = BufWriter::with_capacity(1 << 20, file);
    let mut at = 0u64;
    let mut central = Vec::new();
    let mut report = Report::default();
    let mut entries = 0u64;
    let mut open: Option<Written> = None;
    let mut crc = crc32fast::Hasher::new();
    for (i, u) in units.iter().enumerate() {
        if progress.stopped() {
            return Err(Stopped.into());
        }
        let s = &list[u.source];
        let start = |deflate: bool, header: u64| Written {
            name: s.name.clone(),
            folder: s.kind == Kind::Folder,
            link: s.kind == Kind::Link,
            deflate,
            crc: 0,
            packed: 0,
            size: s.size,
            modified: s.modified,
            mode: s.mode,
            header,
            pieces: None,
        };
        if u.piece.unwrap_or(0) == 0 {
            progress.working_on(&s.name);
        }
        let p = match get(i) {
            Ok(p) => p,
            Err(e) if u.piece.is_none() => {
                failed.push((s.name.clone(), format!("{e:#}")));
                continue;
            }
            Err(e) => bail!("{}: {e:#}", s.name),
        };
        let mut finished = None;
        if let Some(k) = u.piece {
            if k == 0 {
                let mut w = start(o.level != Level::Store, at);
                if w.deflate {
                    w.pieces = Some(Pieces { size: piece_size(s.size) as u32, list: Vec::new() });
                }
                let h = w.local();
                out.write_all(&h)?;
                at += h.len() as u64;
                open = Some(w);
                crc = crc32fast::Hasher::new();
            }
            let w = open.as_mut().expect("the first piece opened it");
            if let Some(l) = &mut w.pieces {
                l.list.push(Piece { at: w.packed, packed: p.data.len() as u32, crc: p.crc });
            }
            crc.combine(&crc32fast::Hasher::new_with_initial_len(p.crc, p.plain));
            out.write_all(&p.data)?;
            w.packed += p.data.len() as u64;
            at += p.data.len() as u64;
            if units.get(i + 1).is_none_or(|n| n.source != u.source) {
                let mut w = open.take().expect("still open");
                if w.deflate {
                    out.write_all(&END)?;
                    w.packed += END.len() as u64;
                    at += END.len() as u64;
                }
                w.crc = std::mem::take(&mut crc).finalize();
                // Now the checksum and the size are known.
                out.seek(SeekFrom::Start(w.header))?;
                out.write_all(&w.local())?;
                out.seek(SeekFrom::Start(at))?;
                finished = Some(w);
            }
        } else {
            let mut w = start(p.deflate, at);
            (w.crc, w.size, w.packed) = (p.crc, p.plain, p.data.len() as u64);
            let h = w.local();
            out.write_all(&h)?;
            out.write_all(&p.data)?;
            at += h.len() as u64 + w.packed;
            finished = Some(w);
        }
        progress.done.fetch_add(p.plain, Relaxed);
        progress.written.store(at, Relaxed);
        if let Some(w) = finished {
            w.central(&mut central);
            entries += 1;
            if s.kind != Kind::Folder {
                report.files += 1;
                report.size += w.size;
                progress.files_done.fetch_add(1, Relaxed);
            }
        }
    }
    out.write_all(&central)?;
    out.write_all(&ending(entries, central.len() as u64, at))?;
    let file = out.into_inner().map_err(|e| e.into_error())?;
    report.packed = file.metadata()?.len();
    progress.written.store(report.packed, Relaxed);
    Ok(report)
}

pub fn free_enough(archive: &Path) -> Option<u64> {
    disk::free_space(archive.parent()?).ok()
}

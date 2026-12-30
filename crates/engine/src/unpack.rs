//! Unpacking on all cores. With `free`, the archive gets smaller while its files come out.
//!
//! In that mode the order is always: write the file, check it, make sure it is on the disk, note it
//! in the journal, and only then free its part of the archive.

use crate::deflate::{Decompressor, END};
use crate::disk::{self, Eater, From as Slice};
use crate::journal::{self, Journal, Part, State};
use crate::names;
use crate::other;
use crate::progress::{Progress, Stopped};
use crate::secret::{self, Locked};
use crate::text;
use crate::zip::{Entry, Kind, Lock, Method, Zip};
use crate::zone;
use anyhow::{Context, Error, Result, bail, ensure};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

const MIB: u64 = 1 << 20;
/// Files up to this size are unpacked in memory, in one go.
const SMALL: u64 = 16 * MIB;
/// Stored files from this size on are copied by all threads together.
const WIDE: u64 = 64 * MIB;
/// What two windows of a wide file may take in memory, each
const WINDOW: u64 = 128 * MIB;
/// The least extra space that `free` works with
pub const LEAST_ROOM: u64 = 64 * MIB;
/// How often finished files are noted at least. Work since then is lost if the computer goes off.
const NOTE: Duration = Duration::from_secs(1);
/// Space that is always left alone
pub(crate) const RESERVE: u64 = 32 * MIB;

#[derive(Clone, Debug, Default)]
pub struct Options {
    pub target: PathBuf,
    /// Free the archive while unpacking. It is gone at the end.
    pub free: bool,
    /// With `free`: how far the written files may be ahead of what was freed
    pub room: Option<u64>,
    pub overwrite: bool,
    pub threads: Option<usize>,
    pub password: Option<String>,
    /// Only these entries of the list
    pub only: Option<Vec<usize>>,
    /// A folder of the archive that is left away in front of the names, with a "/" at its end
    pub base: String,
}

impl Options {
    /// For every entry whether it is wanted
    pub(crate) fn wanted(&self, n: usize) -> Vec<bool> {
        let Some(only) = &self.only else { return vec![true; n] };
        let mut w = vec![false; n];
        only.iter().filter(|&&i| i < n).for_each(|&i| w[i] = true);
        w
    }
}

/// What would happen
#[derive(Debug, Clone)]
pub struct Plan {
    pub files: u64,
    /// Bytes that are still to be written
    pub size: u64,
    pub archive: u64,
    pub room: u64,
    /// Free space that is needed on the disk of the target
    pub need: u64,
    pub have: u64,
    /// Goes on with a job that was cut off
    pub resumed: bool,
}

impl Plan {
    /// The most that archive and files take together
    pub fn peak(&self) -> u64 {
        self.archive + self.need - if self.room > 0 { RESERVE } else { 0 }
    }
}

#[derive(Debug, Default)]
pub struct Report {
    pub files: u64,
    pub size: u64,
    /// Name and reason
    pub failed: Vec<(String, String)>,
    pub notes: Vec<String>,
    /// The most that was written ahead of what was freed
    pub peak: u64,
    pub archive_gone: bool,
}

/// How an entry comes out
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Way {
    /// One thread for the whole file, many files at the same time
    Alone,
    /// All threads for one file
    Together,
    /// The file is larger than the room: test all of it, then unpack and free it bit by bit
    Bites,
    Folder,
    Link,
    /// Finished in an earlier run
    Done,
    /// Cannot be unpacked
    Not,
}

/// The nearest folder that is already there
pub(crate) fn existing(p: &Path) -> &Path {
    let mut p = p;
    while !p.exists() {
        match p.parent() {
            Some(up) if !up.as_os_str().is_empty() => p = up,
            _ => return Path::new("."),
        }
    }
    p
}

pub(crate) fn full(p: &Path) -> Result<PathBuf> {
    let base = existing(p);
    let whole = base.canonicalize().with_context(|| format!("Cannot open {}", base.display()))?;
    Ok(match p.strip_prefix(base) {
        Ok(rest) if !rest.as_os_str().is_empty() => whole.join(rest),
        Ok(_) => whole,
        Err(_) => whole.join(p),
    })
}

/// A path without the `\\?\` that Windows puts in front of a full one
pub fn show(p: &Path) -> String {
    let s = p.display().to_string();
    match s.strip_prefix(r"\\?\UNC\") {
        Some(r) => format!(r"\\{r}"),
        None => s.strip_prefix(r"\\?\").unwrap_or(&s).to_string(),
    }
}

fn first(archive: &Path) -> PathBuf {
    other::format(archive).map_or_else(|| archive.to_path_buf(), |f| other::first(archive, f))
}

/// Whether an earlier run already freed a part of this archive
pub fn begun(archive: &Path) -> bool {
    journal::target_of(&first(archive)).is_some()
}

/// The folder that an archive goes into if nobody says something else: its name without the ending.
pub fn default_target(archive: &Path) -> PathBuf {
    if let Some(t) = journal::target_of(&first(archive)) {
        return t;
    }
    let to = archive.with_extension("");
    let free = |p: &Path| !p.exists() || p.read_dir().is_ok_and(|mut d| d.next().is_none());
    // Only the name of the whole set
    let part = to.file_name().map(|n| n.to_string_lossy().into_owned()).and_then(|n| {
        let (name, end) = n.rsplit_once('.')?;
        let digits = end.get(4..).filter(|_| end.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("part")))?;
        (!name.is_empty() && !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())).then(|| name.to_string())
    });
    let to = part.map_or(to.clone(), |n| to.with_file_name(n));
    if free(&to) {
        return to;
    }
    let name = to.file_name().unwrap_or_default().to_string_lossy().into_owned();
    (2..).map(|n| to.with_file_name(format!("{name} ({n})"))).find(|p| free(p)).expect("some number is free")
}

/// A name seen from a folder of the archive
fn inside<'n>(name: &'n str, base: &str) -> &'n str {
    match name.get(..base.len()) {
        Some(front) if front.replace('\\', "/") == base => &name[base.len()..],
        _ => name,
    }
}

/// A name for every entry that is possible here and that no other entry has
pub(crate) fn places(entries: &[Entry], base: &str, notes: &mut Vec<String>) -> Vec<Vec<String>> {
    let safe: Vec<Vec<String>> = entries.iter().map(|e| names::safe(inside(&e.name, base))).collect();
    let mut folders = HashSet::new();
    for (e, p) in entries.iter().zip(&safe) {
        let n = if e.kind == Kind::Folder { p.len() } else { p.len().saturating_sub(1) };
        folders.extend((1..=n).map(|k| names::key(&p[..k])));
    }
    let mut taken = HashSet::new();
    let mut renamed = 0;
    let places = entries
        .iter()
        .zip(safe)
        .map(|(e, p)| {
            if e.kind == Kind::Folder {
                return p;
            }
            let p = if p.is_empty() { vec!["_".to_string()] } else { p };
            let mut q = p.clone();
            let mut n = 1;
            while folders.contains(&names::key(&q)) || taken.contains(&names::key(&q)) {
                n += 1;
                q = names::numbered(&p, n);
            }
            taken.insert(names::key(&q));
            renamed += u64::from(q.join("/") != inside(&e.name, base).replace('\\', "/"));
            q
        })
        .collect();
    if renamed > 0 {
        notes.push(format!("{} got another name, because the one in the archive is not possible here or is there twice", text::files(renamed)));
    }
    places
}

fn no_crc(e: &Entry) -> bool {
    matches!(e.lock, Lock::Aes(_)) && e.crc == 0
}

fn hopeless(e: &Entry) -> Option<String> {
    match e.method {
        Method::Other(_) => Some(format!("it is packed with {}, which Zipwright cannot read", e.method.name())),
        Method::Stored if e.packed != e.size && !e.encrypted => Some("the archive is damaged at this place".into()),
        _ => None,
    }
}

struct Gate {
    /// Written, but not freed yet
    ahead: u64,
    /// Finished files that wait for the next note in the journal
    waiting: Vec<(usize, u64)>,
    noted: Instant,
}

struct Books {
    journal: Journal,
    eater: Eater,
}

struct Freeing {
    room: u64,
    gate: Mutex<Gate>,
    turn: Condvar,
    books: Mutex<Books>,
    folder: File,
}

struct Job<'a> {
    file: File,
    zip: Zip,
    paths: Vec<PathBuf>,
    progress: &'a Progress,
    freeing: Option<Freeing>,
    replace: bool,
    password: Option<String>,
    /// The archive came from the internet.
    foreign: bool,
    failed: Mutex<Vec<(usize, String)>>,
    /// Something that makes it useless to go on
    broken: Mutex<Option<Error>>,
    halt: AtomicBool,
    /// Something of the huge file that is worked on is already freed, so what is written has to stay
    bitten: AtomicBool,
}

struct Prepared {
    zip: Zip,
    file: File,
    ways: Vec<Way>,
    places: Vec<Vec<String>>,
    notes: Vec<String>,
    plan: Plan,
    target: PathBuf,
    old: Option<State>,
}

pub(crate) fn open_archive(archive: &Path, free: bool) -> Result<File> {
    let mut o = std::fs::OpenOptions::new();
    o.read(true).write(free);
    #[cfg(windows)]
    if free {
        // Others may look at it, but not change it.
        std::os::windows::fs::OpenOptionsExt::share_mode(&mut o, 1);
    }
    o.open(archive).with_context(|| format!("Cannot open {}", archive.display()))
}

/// On the disk, a file takes whole blocks.
pub(crate) fn on_disk(size: u64) -> u64 {
    size.next_multiple_of(4096)
}

fn prepare(archive: &Path, o: &Options) -> Result<Prepared> {
    let file = open_archive(archive, o.free)?;
    let zip = Zip::read(&file)?;
    let target = full(&o.target)?;
    ensure!(!target.exists() || target.is_dir(), "{} is a file, not a folder", show(&target));
    let near = existing(&target);
    let have = disk::free_space(near).context("Cannot ask for the free space")?;
    let mut notes = Vec::new();
    let places = places(&zip.entries, &o.base, &mut notes);
    let wanted = o.wanted(zip.entries.len());
    ensure!(!o.free || o.only.is_none(), "Only a whole archive can be freed while unpacking");
    let old = if journal::path_for(archive).exists() {
        ensure!(o.free, "This archive is already partly freed. Go on with freeing, the rest of the files is only complete that way");
        Some(Journal::open(archive, zip.size, zip.list_crc, &target)?.1).flatten()
    } else {
        None
    };
    let unfinished = |i: usize| wanted[i] && old.as_ref().is_none_or(|s| !s.done.contains(&i));
    if o.free {
        let a = disk::identity(&file)?;
        ensure!(a.links <= 1, "This archive has a second name on the disk (a hard link). Freeing would destroy it there as well");
        let t = disk::identity(&disk::open_folder(near)?)?;
        ensure!(a.volume == t.volume, "The archive is on another disk than the target folder. Freeing it would bring nothing, so unpack it without that");
        for (i, e) in zip.entries.iter().enumerate().filter(|(i, _)| unfinished(*i)) {
            if let Some(why) = hopeless(e) {
                bail!("The archive cannot be freed while unpacking, because of {:?}: {why}. Nothing was changed", e.name);
            }
            // Looks at every header before anything is touched
            if !old.as_ref().is_some_and(|s| s.parts.contains_key(&i)) {
                Zip::data_at(&file, e).with_context(|| format!("{:?}", e.name))?;
            }
        }
    }
    let biggest_whole = |zip: &Zip| {
        let whole = |e: &&Entry| matches!(e.method, Method::Zstd | Method::Deflate64);
        zip.entries.iter().enumerate().filter(|(i, _)| unfinished(*i)).map(|(_, e)| e).filter(whole).map(|e| on_disk(e.size)).max().unwrap_or(0)
    };
    let mut room = o.room.unwrap_or((zip.size / 10).min(4 << 30)).max(LEAST_ROOM);
    let part = |i: usize| old.as_ref().and_then(|s| s.parts.get(&i)).copied().unwrap_or_default();
    // How far the files can get ahead of the archive, whatever comes first
    let (mut most, mut left, mut files) = (0u64, 0u64, 0u64);
    for (i, e) in zip.entries.iter().enumerate().filter(|(i, e)| unfinished(*i) && e.kind != Kind::Folder) {
        let p = part(i);
        left += e.size - p.out.min(e.size);
        files += 1;
        most += (on_disk(e.size) + p.used).saturating_sub(p.out + e.end - e.header);
    }
    let need = if o.free {
        let spare = have.saturating_sub(most + RESERVE);
        room = room.min(spare.max(LEAST_ROOM)).max(biggest_whole(&zip));
        most + room + RESERVE
    } else {
        zip.entries.iter().enumerate().filter(|(i, _)| wanted[*i]).map(|(_, e)| on_disk(e.size)).fold(0u64, u64::saturating_add)
    };
    let ways = zip
        .entries
        .iter()
        .enumerate()
        .map(|(i, e)| match e.kind {
            _ if !unfinished(i) => Way::Done,
            Kind::Folder => Way::Folder,
            _ if hopeless(e).is_some() => Way::Not,
            Kind::Link if cfg!(unix) => Way::Link,
            _ if e.pieces.is_some() => Way::Together,
            _ if o.free && on_disk(e.size) > room => Way::Bites,
            _ if e.method == Method::Stored && e.size >= WIDE && !e.encrypted => Way::Together,
            _ => Way::Alone,
        })
        .collect();
    let plan = Plan { files, size: left, archive: zip.size, room: if o.free { room } else { 0 }, need, have, resumed: old.is_some() };
    Ok(Prepared { zip, file, ways, places, notes, plan, target, old })
}

/// Looks whether it can work, and changes nothing.
pub fn check(archive: &Path, o: &Options) -> Result<Plan> {
    if let Some(f) = other::format(archive) {
        return other::check(archive, f, o);
    }
    prepare(archive, o).map(|p| p.plan)
}

pub fn run(archive: &Path, o: &Options, progress: &Progress) -> Result<Report> {
    let archive = &archive.canonicalize().with_context(|| format!("Cannot open {}", archive.display()))?;
    if let Some(f) = other::format(archive) {
        return other::run(archive, f, o, progress);
    }
    let Prepared { zip, file, ways, places, mut notes, plan, target, old } = prepare(archive, o)?;
    // A wrong password is told before anything is written.
    if let Some((_, e)) = zip.entries.iter().enumerate().find(|(i, e)| e.lock != Lock::None && !matches!(ways[*i], Way::Done | Way::Folder | Way::Not)) {
        secret::key(&file, e, o.password.as_deref())?;
    }
    if plan.need > plan.have {
        bail!("Not enough space: {} are needed, {} are free. Nothing was changed", text::size(plan.need), text::size(plan.have));
    }
    if o.free && !plan.resumed && !disk::can_free_parts(archive.parent().context("The archive has no folder")?)? {
        bail!("This disk cannot free parts of a file (NTFS, ReFS, APFS and most Linux file systems can). Nothing was changed");
    }
    let is_file = |w: Way| !matches!(w, Way::Folder | Way::Done | Way::Not);
    let paths: Vec<PathBuf> = places.iter().map(|p| target.join(p.iter().collect::<PathBuf>())).collect();
    let own = [archive.clone(), journal::path_for(archive)];
    ensure!(!paths.iter().any(|p| own.contains(p)), "The archive has a file with its own name in it. Choose another folder");
    if !o.overwrite && !plan.resumed && target.exists() {
        let there: Vec<&PathBuf> = paths.iter().zip(&ways).filter(|(p, w)| is_file(**w) && p.symlink_metadata().is_ok()).map(|(p, _)| p).collect();
        if let Some(first) = there.first() {
            bail!("{} would be replaced, the first is {}. Choose another folder, or allow it", text::files(there.len() as u64), show(first));
        }
    }
    std::fs::create_dir_all(&target).with_context(|| format!("Cannot make the folder {}", show(&target)))?;
    let folder = |(p, w): (&'_ PathBuf, &Way)| match w {
        Way::Folder => Some(p.clone()),
        Way::Done => None,
        _ => p.parent().map(Path::to_path_buf),
    };
    let mut folders: Vec<PathBuf> = paths.iter().zip(&ways).filter_map(folder).collect();
    folders.sort_unstable();
    folders.dedup();
    for f in &folders {
        std::fs::create_dir_all(f).with_context(|| format!("Cannot make the folder {}", show(f)))?;
    }
    if cfg!(windows) {
        let n = zip.entries.iter().zip(&ways).filter(|(e, w)| e.kind == Kind::Link && **w != Way::Done).count() as u64;
        if n > 0 {
            notes.push(format!("{} in the archive are symbolic links. They became text files that name their target", text::files(n)));
        }
    }

    progress.total.store(plan.size, Relaxed);
    progress.files_total.store(plan.files, Relaxed);
    progress.span(zip.size);
    let freeing = if o.free {
        let (journal, _) = Journal::open(archive, zip.size, zip.list_crc, &target)?;
        let mut eater = Eater::new(file.try_clone()?)?;
        // What an earlier run noted, but maybe could not free any more
        for (i, e) in zip.entries.iter().enumerate().filter(|(i, _)| ways[*i] == Way::Done) {
            debug_assert!(old.as_ref().is_some_and(|s| s.done.contains(&i)));
            eater.eat(e.header, e.end)?;
            progress.mark(e.header, e.end);
        }
        Some(Freeing {
            room: plan.room,
            gate: Mutex::new(Gate { ahead: 0, waiting: Vec::new(), noted: Instant::now() }),
            turn: Condvar::new(),
            books: Mutex::new(Books { journal, eater }),
            folder: disk::open_folder(&target)?,
        })
    } else {
        None
    };
    let job = Job {
        file,
        zip,
        paths,
        progress,
        freeing,
        replace: o.overwrite || plan.resumed,
        password: o.password.clone(),
        foreign: zone::marked(archive),
        failed: Mutex::new(Vec::new()),
        broken: Mutex::new(None),
        halt: AtomicBool::new(false),
        bitten: AtomicBool::new(false),
    };
    let threads = o.threads.unwrap_or_else(|| std::thread::available_parallelism().map_or(4, |n| n.get())).max(1);
    let old = old.unwrap_or_default();
    job.all(&ways, &old, threads)?;

    let (n, size) = (progress.files_done.load(Relaxed), progress.done.load(Relaxed));
    let mut report = Report { files: n, size, notes, ..Report::default() };
    for (i, e) in job.zip.entries.iter().enumerate().filter(|(i, _)| ways[*i] == Way::Not) {
        report.failed.push((e.name.clone(), hopeless(e).unwrap_or_else(|| format!("entry {i}"))));
    }
    let failed = std::mem::take(&mut *job.failed.lock().unwrap());
    report.failed.extend(failed.into_iter().map(|(i, why)| (job.zip.entries[i].name.clone(), why)));
    // Folders last, because every new file in them changes their time
    for ((e, p), _) in job.zip.entries.iter().zip(&job.paths).zip(&ways).filter(|((e, _), w)| e.kind == Kind::Folder && **w != Way::Done).rev() {
        if let (Some(t), Ok(f)) = (e.modified, open_to_change(p)) {
            let _ = f.set_modified(t);
        }
    }
    report.peak = progress.peak.load(Relaxed).max(0) as u64;
    let Job { file, freeing, .. } = job;
    if let Some(f) = freeing {
        if report.failed.is_empty() {
            let Books { journal, eater } = f.books.into_inner().unwrap();
            // The folders have no notes of their own
            disk::settle(&f.folder, &f.folder).or_else(|_| f.folder.sync_all()).ok();
            drop((eater, file));
            disk::patiently(|| std::fs::remove_file(archive)).context("Everything is unpacked, but the empty archive could not be deleted")?;
            journal.remove()?;
            report.archive_gone = true;
            progress.mark(0, plan.archive);
        } else {
            report.notes.push("What could not be unpacked is still in the archive".into());
        }
    }
    Ok(report)
}

pub(crate) fn open_to_change(folder: &Path) -> io::Result<File> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Write attributes, with the flag that opens folders
        std::fs::OpenOptions::new().access_mode(0x100).custom_flags(0x0200_0000).open(folder)
    }
    #[cfg(not(windows))]
    File::open(folder)
}

/// A full disk or a stop concerns everything, a damaged file only itself.
fn is_fatal(e: &Error) -> bool {
    e.is::<Stopped>()
        || e.is::<Fatal>()
        || e.is::<Locked>()
        || e.chain().filter_map(|c| c.downcast_ref::<io::Error>()).any(|e| matches!(e.kind(), io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded))
}

/// A mistake with the journal or with freeing
#[derive(Debug)]
struct Fatal;

impl std::fmt::Display for Fatal {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("The archive cannot be freed any further")
    }
}

/// Memory that a thread uses again and again
#[derive(Default)]
struct Tools {
    packed: Vec<u8>,
    plain: Vec<u8>,
    inflate: Decompressor,
}

fn fit(v: &mut Vec<u8>, n: usize) -> &mut [u8] {
    if v.len() < n {
        v.resize(n, 0);
    }
    &mut v[..n]
}

impl Job<'_> {
    fn going(&self) -> Result<()> {
        if self.progress.stopped() || self.halt.load(Relaxed) { Err(Stopped.into()) } else { Ok(()) }
    }

    /// Keeps an error for the report. True if the job can go on.
    fn settle_result(&self, i: usize, r: Result<()>) -> bool {
        let Err(e) = r else { return true };
        let fatal = is_fatal(&e);
        if fatal {
            self.halt.store(true, Relaxed);
            let mut b = self.broken.lock().unwrap();
            // "Stopped" may only follow from the real reason.
            if b.is_none() || b.as_ref().is_some_and(|b| b.is::<Stopped>()) {
                *b = Some(if e.is::<Stopped>() { e } else { e.context(format!("{:?}", self.zip.entries[i].name)) });
            }
        } else {
            self.failed.lock().unwrap().push((i, format!("{e:#}")));
        }
        !fatal
    }

    fn all(&self, ways: &[Way], old: &State, threads: usize) -> Result<()> {
        let of = |w: Way| (0..ways.len()).filter(move |&i| ways[i] == w);
        let mut alone: Vec<usize> = of(Way::Alone).collect();
        // Large files first, so that not all but one thread wait at the end. The rest as it lies in the archive.
        let e = |i: usize| &self.zip.entries[i];
        alone.sort_by_key(|&i| if e(i).size > SMALL { (0, u64::MAX - e(i).size) } else { (1, e(i).header) });
        let next = AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..threads.min(alone.len()) {
                s.spawn(|| {
                    let mut tools = Tools::default();
                    while let Some(&i) = alone.get(next.fetch_add(1, Relaxed)) {
                        if self.going().is_err() {
                            return;
                        }
                        let r = self.enter(on_disk(e(i).size)).and_then(|()| {
                            let r = self.alone(i, &mut tools);
                            self.leave(i, r.is_ok());
                            r
                        });
                        if !self.settle_result(i, r) {
                            return;
                        }
                    }
                });
            }
        });
        let noted = self.note_waiting();
        self.finish_phase(noted)?;
        let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build()?;
        for i in of(Way::Together).chain(of(Way::Bites)) {
            let part = old.parts.get(&i).copied().unwrap_or_default();
            self.bitten.store(part.out > 0, Relaxed);
            let r = if ways[i] == Way::Bites && (e(i).method == Method::Deflate || e(i).encrypted) {
                self.bites(i, part, old.tested.contains(&i))
            } else {
                self.together(i, part, old.tested.contains(&i), &pool, threads)
            };
            let r = r.map_err(|e| {
                if !self.bitten.load(Relaxed) {
                    // Half a file is of no use.
                    let _ = disk::patiently(|| std::fs::remove_file(&self.paths[i]));
                    return e;
                }
                if is_fatal(&e) { e } else { e.context("Only the beginning of this file could be unpacked") }
            });
            self.settle_result(i, r);
            self.finish_phase(Ok(()))?;
        }
        #[cfg(unix)]
        for i in of(Way::Link) {
            let r = self.link(i);
            self.leave(i, r.is_ok());
            self.settle_result(i, r);
        }
        let noted = self.note_waiting();
        self.finish_phase(noted)
    }

    fn finish_phase(&self, r: Result<()>) -> Result<()> {
        if let Some(e) = self.broken.lock().unwrap().take() {
            return Err(e);
        }
        r?;
        self.going()
    }

    // Room for files

    /// Waits until a file of this size may be written.
    fn enter(&self, size: u64) -> Result<()> {
        let Some(f) = &self.freeing else { return Ok(()) };
        loop {
            self.going()?;
            let mut g = f.gate.lock().unwrap();
            let due = !g.waiting.is_empty() && g.noted.elapsed() > NOTE;
            if !due && (g.ahead == 0 || g.ahead + size <= f.room) {
                g.ahead += size;
                return Ok(());
            }
            if g.waiting.is_empty() {
                // Others are still writing.
                drop(f.turn.wait_timeout(g, Duration::from_millis(100)).unwrap());
            } else {
                drop(g);
                self.note_waiting()?;
            }
        }
    }

    /// The file is finished, or it failed.
    fn leave(&self, i: usize, good: bool) {
        let e = &self.zip.entries[i];
        if good {
            self.progress.files_done.fetch_add(1, Relaxed);
        }
        let Some(f) = &self.freeing else {
            self.progress.mark(e.header, e.end);
            return;
        };
        let mut g = f.gate.lock().unwrap();
        if good {
            g.waiting.push((i, on_disk(e.size)));
        } else {
            g.ahead = g.ahead.saturating_sub(on_disk(e.size));
        }
        drop(g);
        f.turn.notify_all();
    }

    /// Notes all finished files in the journal and frees their parts of the archive.
    fn note_waiting(&self) -> Result<()> {
        let Some(f) = &self.freeing else { return Ok(()) };
        let mut books = f.books.lock().unwrap();
        let waiting = {
            let mut g = f.gate.lock().unwrap();
            g.noted = Instant::now();
            std::mem::take(&mut g.waiting)
        };
        if waiting.is_empty() {
            return Ok(());
        }
        let list: Vec<usize> = waiting.iter().map(|w| w.0).collect();
        let Books { journal, eater } = &mut *books;
        journal.done(&f.folder, &list).context(Fatal)?;
        for &i in &list {
            self.eat(eater, self.zip.entries[i].header, self.zip.entries[i].end)?;
        }
        drop(books);
        f.gate.lock().unwrap().ahead -= waiting.iter().map(|w| w.1).sum::<u64>();
        f.turn.notify_all();
        Ok(())
    }

    fn eat(&self, eater: &mut Eater, from: u64, to: u64) -> Result<()> {
        eater.eat(from, to).context(Fatal)?;
        self.progress.freed.fetch_add(to.saturating_sub(from), Relaxed);
        self.progress.mark(from, to);
        Ok(())
    }

    // Writing

    fn create(&self, i: usize) -> Result<File> {
        let p = &self.paths[i];
        if self.replace && p.symlink_metadata().is_ok() {
            disk::patiently(|| std::fs::remove_file(p)).with_context(|| format!("Cannot replace {}", show(p)))?;
        }
        File::create_new(p).with_context(|| format!("Cannot write {}", show(p)))
    }

    /// Time and permissions, and off to the disk
    fn close(&self, i: usize, f: File) -> Result<()> {
        let e = &self.zip.entries[i];
        if self.foreign {
            zone::mark(&self.paths[i]);
        }
        if let Some(t) = e.modified {
            // Some file systems cannot hold every time. That is no reason to fail.
            let _ = f.set_modified(t);
        }
        #[cfg(unix)]
        if e.mode & 0o777 != 0 {
            let _ = f.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(e.mode & 0o777));
        }
        if self.freeing.is_some() {
            disk::push(&f).context("The disk did not take the file")?;
        }
        Ok(())
    }

    fn add(&self, n: u64) {
        self.progress.done.fetch_add(n, Relaxed);
        self.progress.wrote(n);
    }

    fn alone(&self, i: usize, tools: &mut Tools) -> Result<()> {
        self.progress.working_on(&self.zip.entries[i].name);
        let mut f = self.create(i)?;
        let r = self.alone_into(i, tools, &mut f);
        match r {
            Ok(()) => self.close(i, f),
            Err((e, wrote)) => {
                drop(f);
                let _ = disk::patiently(|| std::fs::remove_file(&self.paths[i]));
                self.progress.done.fetch_sub(wrote, Relaxed);
                self.progress.written.fetch_sub(wrote, Relaxed);
                Err(e)
            }
        }
    }

    /// With an error comes the number of bytes that were already counted.
    fn alone_into(&self, i: usize, tools: &mut Tools, f: &mut File) -> Result<(), (Error, u64)> {
        let e = &self.zip.entries[i];
        if !e.encrypted && e.size <= SMALL && e.packed <= SMALL && matches!(e.method, Method::Stored | Method::Deflate) {
            let data = self.small(e, tools).map_err(|e| (e, 0))?;
            f.write_all(data).map_err(|e| (e.into(), 0))?;
            self.add(e.size);
            return Ok(());
        }
        let mut wrote = 0;
        self.stream(e, |b| {
            f.write_all(b)?;
            wrote += b.len() as u64;
            self.add(b.len() as u64);
            Ok(())
        })
        .map_err(|e| (e, wrote))
    }

    fn small<'t>(&self, e: &Entry, tools: &'t mut Tools) -> Result<&'t [u8]> {
        let at = Zip::data_at(&self.file, e)?;
        let Tools { packed, plain, inflate } = tools;
        let packed = fit(packed, e.packed as usize);
        disk::read_exact_at(&self.file, packed, at).context("Cannot read the archive")?;
        let out: &[u8] = if e.method == Method::Stored {
            packed
        } else {
            let plain = fit(plain, e.size as usize);
            ensure!(inflate.fill(packed, plain), "its data in the archive is damaged");
            plain
        };
        ensure!(crc32fast::hash(out) == e.crc, "its data in the archive is damaged (wrong checksum)");
        Ok(out)
    }

    /// Unpacks from the beginning to the end, in one thread.
    fn stream(&self, e: &Entry, mut take: impl FnMut(&[u8]) -> Result<()>) -> Result<()> {
        let at = Zip::data_at(&self.file, e)?;
        let raw: Box<dyn Read> = if e.encrypted {
            let key = secret::key(&self.file, e, self.password.as_deref())?;
            let left = e.packed - key.before - key.after;
            let mut end = vec![0; key.after as usize];
            disk::read_exact_at(&self.file, &mut end, at + key.before + left).context("Cannot read the archive")?;
            Box::new(secret::Open::new(Slice { file: &self.file, at: at + key.before, left }, left, key, end))
        } else {
            Box::new(Slice { file: &self.file, at, left: e.packed })
        };
        let raw = BufReader::with_capacity(MIB as usize, raw);
        let mut r: Box<dyn Read> = match e.method {
            Method::Deflate => Box::new(flate2::bufread::DeflateDecoder::new(raw)),
            Method::Deflate64 => Box::new(deflate64::Deflate64Decoder::with_buffer(raw)),
            Method::Zstd => Box::new(zstd::Decoder::with_buffer(raw)?),
            _ => Box::new(raw),
        };
        let mut buf = vec![0; MIB as usize];
        let (mut crc, mut n) = (crc32fast::Hasher::new(), 0);
        loop {
            self.going()?;
            let got = match r.read(&mut buf) {
                Ok(0) => break,
                Ok(got) => got,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(Error::from(e).context("its data in the archive is damaged")),
            };
            n += got as u64;
            ensure!(n <= e.size, "its data in the archive is damaged (too long)");
            crc.update(&buf[..got]);
            take(&buf[..got])?;
        }
        ensure!(n == e.size, "its data in the archive is damaged (too short)");
        // With AES, the checksum may be left out, because the encryption has its own.
        let no_crc = no_crc(e);
        if no_crc {
            io::copy(&mut r, &mut io::sink()).context("its data in the archive is damaged")?;
        }
        ensure!(no_crc || crc.finalize() == e.crc, "its data in the archive is damaged (wrong checksum)");
        Ok(())
    }

    /// Opens a file that is already partly there, or a new one.
    fn go_on(&self, i: usize, part: &Part) -> Result<File> {
        if part.out == 0 {
            return self.create(i);
        }
        let p = &self.paths[i];
        let mut f = std::fs::OpenOptions::new().read(true).write(true).open(p).with_context(|| {
            format!("A part of this file was already unpacked and freed in the archive, but {} is not there any more. Put it back to go on", show(p))
        })?;
        ensure!(f.metadata()?.len() >= part.out, "{} is shorter than it was. It has to stay as it is until the job is finished", show(p));
        // A virus scanner can hold the file for a long time, then it keeps its length. What is behind this
        // place comes from the run before, and is written over with the same.
        let _ = f.set_len(part.out);
        f.seek(SeekFrom::Start(part.out))?;
        Ok(f)
    }

    /// Reads all of a huge file before the first byte of it is freed.
    fn test(&self, i: usize) -> Result<()> {
        let e = &self.zip.entries[i];
        self.progress.testing.store(0, Relaxed);
        self.progress.to_test.store(e.size, Relaxed);
        let r = self.stream(e, |b| {
            self.progress.testing.fetch_add(b.len() as u64, Relaxed);
            Ok(())
        });
        self.progress.to_test.store(0, Relaxed);
        r?;
        let f = self.freeing.as_ref().expect("only huge files are tested, and only for freeing");
        f.books.lock().unwrap().journal.tested(&f.folder, i).context(Fatal)
    }

    /// Notes how far a huge file is, and frees the archive up to there.
    fn bite(&self, i: usize, data_at: u64, file: &File, before: u64, p: &Part) -> Result<()> {
        let f = self.freeing.as_ref().expect("only for freeing");
        disk::push(file).context("The disk did not take the file")?;
        let mut books = f.books.lock().unwrap();
        let Books { journal, eater } = &mut *books;
        self.bitten.store(true, Relaxed);
        journal.part(&f.folder, i, p).context(Fatal)?;
        // The header stays until the end, the next run needs it.
        self.eat(eater, data_at + before, data_at + p.used)
    }

    /// The end of a file that was freed bit by bit
    fn last_bite(&self, i: usize, file: File, freed: u64) -> Result<()> {
        self.close(i, file)?;
        self.progress.files_done.fetch_add(1, Relaxed);
        let Some(f) = &self.freeing else { return Ok(()) };
        let e = &self.zip.entries[i];
        let mut books = f.books.lock().unwrap();
        let Books { journal, eater } = &mut *books;
        journal.done(&f.folder, &[i]).context(Fatal)?;
        self.eat(eater, e.header, e.end)?;
        self.progress.freed.fetch_sub(freed, Relaxed);
        Ok(())
    }

    /// How much of a huge file is written between two notes
    fn bite_size(&self) -> u64 {
        self.freeing.as_ref().map_or(u64::MAX, |f| (f.room / 4).clamp(16 * MIB, 512 * MIB))
    }

    /// A large file that all threads unpack: stored, or packed in pieces. One thread writes in the
    /// order of the file, the others already unpack what comes next.
    fn together(&self, i: usize, start: Part, tested: bool, pool: &rayon::ThreadPool, threads: usize) -> Result<()> {
        let e = &self.zip.entries[i];
        self.progress.working_on(&e.name);
        let data_at = Zip::data_at(&self.file, e)?;
        // Every piece has its own checksum. Without them, freeing has to wait for the end or for a test.
        if e.pieces.is_none() && self.freeing.is_some() && !tested {
            self.test(i)?;
        }
        let each = e.pieces.as_ref().map_or(MIB, |p| p.size.into());
        let bite = self.bite_size();
        let window = (WINDOW.min(bite) / each).clamp(1, threads as u64 * 4) * each;
        let mut file = self.go_on(i, &start)?;
        let (full_in, full_out) = std::sync::mpsc::sync_channel::<(Vec<u8>, usize, u32)>(0);
        let (empty_in, empty_out) = std::sync::mpsc::channel();
        for _ in 0..2 {
            empty_in.send(Vec::new()).expect("the other end is here");
        }
        let used_at = |out: u64| match &e.pieces {
            None => out,
            Some(p) => p.list.get((out / each) as usize).map_or(e.packed, |p| p.at),
        };
        let r = std::thread::scope(|s| {
            let file = &mut file;
            let writer = s.spawn(move || -> Result<Part> {
                let (mut now, mut noted) = (start, start);
                let mut crc = crc32fast::Hasher::new_with_initial_len(start.crc, start.out);
                while let Ok((buf, n, c)) = full_out.recv() {
                    self.going()?;
                    file.write_all(&buf[..n])?;
                    let _ = empty_in.send(buf);
                    self.add(n as u64);
                    crc.combine(&crc32fast::Hasher::new_with_initial_len(c, n as u64));
                    now.out += n as u64;
                    let before = now.used;
                    now.used = used_at(now.out);
                    if self.freeing.is_none() {
                        self.progress.mark(data_at + before, data_at + now.used);
                    }
                    now.crc = crc.clone().finalize();
                    if self.freeing.is_some() && now.out - noted.out >= bite && now.out < e.size {
                        self.bite(i, data_at, file, noted.used, &now)?;
                        noted = now;
                    }
                }
                ensure!(now.out < e.size || now.crc == e.crc, "its data in the archive is damaged (wrong checksum)");
                Ok(Part { used: noted.used, ..now })
            });
            let read = (|| -> Result<()> {
                let mut at = start.out;
                while at < e.size {
                    self.going()?;
                    let Ok(mut buf) = empty_out.recv() else { return Ok(()) };
                    let n = window.min(e.size - at) as usize;
                    let out = fit(&mut buf, n);
                    let unpack = |(k, out): (usize, &mut [u8])| self.piece(e, data_at, at + k as u64 * each, out);
                    let crcs: Vec<u32> = pool.install(|| out.par_chunks_mut(each as usize).enumerate().map(unpack).collect::<Result<_>>())?;
                    let mut crc = crc32fast::Hasher::new();
                    for (k, c) in crcs.into_iter().enumerate() {
                        let len = each.min(n as u64 - k as u64 * each);
                        crc.combine(&crc32fast::Hasher::new_with_initial_len(c, len));
                    }
                    at += n as u64;
                    if full_in.send((buf, n, crc.finalize())).is_err() {
                        // The writer has the reason.
                        return Ok(());
                    }
                }
                Ok(())
            })();
            drop(full_in);
            let wrote = writer.join().expect("the writer does not panic");
            read.and(wrote)
        });
        let end = r?;
        ensure!(end.out == e.size, Stopped);
        self.last_bite(i, file, end.used)
    }

    /// One piece of a file, checked if there is something to check it with. Returns its checksum.
    fn piece(&self, e: &Entry, data_at: u64, at: u64, out: &mut [u8]) -> Result<u32> {
        let Some(p) = &e.pieces else {
            disk::read_exact_at(&self.file, out, data_at + at).context("Cannot read the archive")?;
            return Ok(crc32fast::hash(out));
        };
        thread_local!(static TOOLS: std::cell::RefCell<Tools> = Default::default());
        TOOLS.with_borrow_mut(|t| {
            let p = &p.list[(at / u64::from(p.size)) as usize];
            let n = p.packed as usize;
            let packed = fit(&mut t.packed, n + END.len());
            disk::read_exact_at(&self.file, &mut packed[..n], data_at + p.at).context("Cannot read the archive")?;
            packed[n..].copy_from_slice(&END);
            let good = t.inflate.fill(packed, out) && crc32fast::hash(out) == p.crc;
            ensure!(good, "its data in the archive is damaged");
            Ok(p.crc)
        })
    }

    /// A huge file from another program, larger than the room. Deflate can only be read from the
    /// beginning, but between two blocks it is possible to stop, note the place, and free what is behind.
    fn bites(&self, i: usize, start: Part, tested: bool) -> Result<()> {
        use miniz_oxide::inflate::TINFLStatus;
        use miniz_oxide::inflate::core::{BlockBoundaryState, DecompressorOxide, decompress, inflate_flags as flag};
        const BACK: usize = 32 * 1024;
        let e = &self.zip.entries[i];
        self.progress.working_on(&e.name);
        let mut data_at = Zip::data_at(&self.file, e)?;
        // It may be another password than the one it was tested with.
        if !tested || (e.encrypted && start.out == 0) {
            self.test(i)?;
        }
        let password = self.password.as_deref().unwrap_or_default();
        let mut packed = e.packed;
        let mut key = None;
        if e.encrypted {
            let mut k = secret::key(&self.file, e, self.password.as_deref())?;
            // What stands around the data stays until the end, the next run needs it as well.
            data_at += k.before;
            packed -= k.before + k.after;
            if start.used > 0 {
                let lock = start.lock.context("The note about this file is not complete")?;
                k.go_on(start.used, secret::unseal(lock, password, i, start.used)?);
            }
            key = Some(k);
        }
        let mut file = self.go_on(i, &start)?;
        // The decoder looks back up to 32 KiB, so it needs the end of what is already there.
        let mut ring = vec![0u8; MIB as usize];
        let mut pos = (start.out as usize).min(BACK);
        if pos > 0 {
            disk::read_exact_at(&file, &mut ring[..pos], start.out - pos as u64)?;
        }
        let mut d = DecompressorOxide::new();
        if start.used > 0 {
            d = DecompressorOxide::from_block_boundary_state(&BlockBoundaryState { num_bits: start.bits, bit_buf: start.bit_buf, ..Default::default() });
        }
        let mut crc = crc32fast::Hasher::new_with_initial_len(start.crc, start.out);
        let (mut now, mut noted) = (start, start);
        let mut input = vec![0u8; MIB as usize];
        let (mut from, mut to) = (0, 0);
        let mut read_to = start.used;
        // Where the old encryption was at the start of the input
        let mut place = None;
        let bite = self.bite_size();
        loop {
            self.going()?;
            if from == to {
                from = 0;
                to = (packed - read_to).min(MIB) as usize;
                disk::read_exact_at(&self.file, &mut input[..to], data_at + read_to).context("Cannot read the archive")?;
                if let Some(k) = &mut key {
                    place = k.state();
                    k.open(&mut input[..to]);
                }
                read_to += to as u64;
            }
            let stored = e.method == Method::Stored;
            let more = if read_to < packed { flag::TINFL_FLAG_HAS_MORE_INPUT } else { 0 };
            let (status, took, gave) = if stored {
                let n = (to - from).min(ring.len() - pos);
                ring[pos..pos + n].copy_from_slice(&input[from..from + n]);
                (if from + n == to && read_to == packed { TINFLStatus::Done } else { TINFLStatus::BlockBoundary }, n, n)
            } else {
                decompress(&mut d, &input[from..to], &mut ring, pos, flag::TINFL_FLAG_STOP_ON_BLOCK_BOUNDARY | more)
            };
            from += took;
            let new = &ring[pos..pos + gave];
            file.write_all(new)?;
            crc.update(new);
            self.add(gave as u64);
            now.out += gave as u64;
            now.used += took as u64;
            pos = (pos + gave) % ring.len();
            match status {
                TINFLStatus::Done => break,
                TINFLStatus::HasMoreOutput => {}
                TINFLStatus::NeedsMoreInput if read_to < packed => {}
                TINFLStatus::BlockBoundary => {
                    if now.out - noted.out >= bite {
                        if !stored {
                            let s = d.block_boundary_state().context("The decoder is not between two blocks")?;
                            (now.bits, now.bit_buf) = (s.num_bits, s.bit_buf);
                        }
                        now.crc = crc.clone().finalize();
                        now.lock = key.is_some().then(|| {
                            let place = place.map_or([0; 3], |p| secret::after(p, &input[..from]));
                            secret::seal(place, password, i, now.used)
                        });
                        self.bite(i, data_at, &file, noted.used, &now)?;
                        noted = now;
                    }
                }
                _ => bail!("its data in the archive is damaged"),
            }
        }
        ensure!(now.out == e.size && (no_crc(e) || crc.finalize() == e.crc), "its data in the archive is damaged (wrong checksum)");
        self.last_bite(i, file, noted.used)
    }

    #[cfg(unix)]
    fn link(&self, i: usize) -> Result<()> {
        let e = &self.zip.entries[i];
        ensure!(e.size <= 64 * 1024 && e.packed <= SMALL, "the target of this link is too long");
        self.enter(on_disk(e.size))?;
        let mut to = Vec::new();
        self.stream(e, |b| {
            to.extend_from_slice(b);
            Ok(())
        })?;
        let p = &self.paths[i];
        let own = names::safe(&e.name);
        match std::str::from_utf8(&to) {
            Ok(t) if names::link_stays_inside(&own, t) => {
                if self.replace && p.symlink_metadata().is_ok() {
                    disk::patiently(|| std::fs::remove_file(p))?;
                }
                std::os::unix::fs::symlink(t, p).with_context(|| format!("Cannot make the link {}", show(p)))?;
            }
            // It points to somewhere else on this computer. Kept as a text, so that nothing is lost.
            _ => {
                let mut f = self.create(i)?;
                f.write_all(&to)?;
                self.close(i, f)?;
            }
        }
        self.add(e.size);
        Ok(())
    }
}

/// Reads everything and compares the checksums, without writing. Returns what is damaged.
pub fn test(archive: &Path, password: Option<&str>, progress: &Progress) -> Result<Vec<(String, String)>> {
    if let Some(f) = other::format(archive) {
        return other::test(archive, f, password, progress);
    }
    let file = open_archive(archive, false)?;
    let zip = Zip::read(&file)?;
    let job = Job {
        file,
        paths: Vec::new(),
        progress,
        freeing: None,
        replace: false,
        password: password.map(str::to_string),
        foreign: false,
        failed: Mutex::default(),
        broken: Mutex::default(),
        halt: AtomicBool::new(false),
        bitten: AtomicBool::new(false),
        zip,
    };
    let entries = &job.zip.entries;
    if let Some(e) = entries.iter().find(|e| e.lock != Lock::None && e.kind != Kind::Folder && hopeless(e).is_none()) {
        secret::key(&job.file, e, password)?;
    }
    progress.total.store(entries.iter().map(|e| e.size).sum(), Relaxed);
    progress.files_total.store(entries.iter().filter(|e| e.kind != Kind::Folder).count() as u64, Relaxed);
    // Pieces and small files at the same time
    let mut work: Vec<(usize, u64, u64)> = Vec::new();
    for (i, e) in entries.iter().enumerate().filter(|(_, e)| e.kind != Kind::Folder) {
        match &e.pieces {
            Some(p) => work.extend((0..p.list.len() as u64).map(|k| (i, k * u64::from(p.size), u64::from(p.size).min(e.size - k * u64::from(p.size))))),
            None => work.push((i, 0, e.size)),
        }
    }
    work.sort_by_key(|w| u64::MAX - w.2);
    let bad: Mutex<HashMap<usize, String>> = Mutex::default();
    work.par_iter().for_each_init(Tools::default, |tools, &(i, at, n)| {
        let e = &entries[i];
        if progress.stopped() {
            return;
        }
        progress.working_on(&e.name);
        let r = if let Some(why) = hopeless(e) {
            Err(Error::msg(why))
        } else if e.pieces.is_some() {
            Zip::data_at(&job.file, e).and_then(|d| job.piece(e, d, at, fit(&mut tools.plain, n as usize)).map(drop))
        } else if !e.encrypted && e.size <= SMALL && e.packed <= SMALL && matches!(e.method, Method::Stored | Method::Deflate) {
            job.small(e, tools).map(drop)
        } else {
            job.stream(e, |_| Ok(()))
        };
        if let Err(why) = r {
            bad.lock().unwrap().insert(i, format!("{why:#}"));
        }
        progress.done.fetch_add(n, Relaxed);
        if at + n == e.size {
            progress.files_done.fetch_add(1, Relaxed);
        }
    });
    if progress.stopped() {
        return Err(Stopped.into());
    }
    let mut bad: Vec<(usize, String)> = bad.into_inner().unwrap().into_iter().collect();
    bad.sort();
    Ok(bad.into_iter().map(|(i, why)| (entries[i].name.clone(), why)).collect())
}

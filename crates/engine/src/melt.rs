//! Frees a RAR archive while its files come out.
//!
//! One thread goes through the archive in its order. Every now and then everything written so far is
//! pushed to the disk, the state of the decoder goes into a file next to the archive, then a note into
//! the journal, and only then the packed data before that point is freed. Before the first of these
//! points all of the archive is read and checked, because a damaged one must not be touched. The
//! headers stay until the end, so that the next run can read the list.

use crate::disk::{self, Eater, UNIT};
use crate::journal::{self, Flow, Journal};
use crate::other::Rar;
use crate::progress::{Progress, Stopped};
use crate::rar5::{Decoder, Step, nothing_left};
use crate::text;
use crate::unpack::{LEAST_ROOM, Options, Plan, RESERVE, Report, existing, full, on_disk, open_archive, open_to_change, places, show};
use crate::zip::Kind;
use crate::zone;
use anyhow::{Context, Error, Result, bail, ensure};
use rayon::prelude::*;
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// Memory for the tests that run at the same time
const TESTS: u64 = 1 << 30;
/// The largest dictionary that is written down again and again
const DICTIONARY: u64 = 1 << 30;
/// Files up to this size wait in memory, and are then written by all threads.
const SMALL: u64 = 1 << 20;
/// How many files and bytes may wait
const WAITING: (usize, u64) = (1024, 64 << 20);
const NOTE: Duration = Duration::from_secs(1);
const WRONG: &str = "its data in the archive is damaged (wrong checksum)";

/// Volume, begin and end of something in it
type Span = (usize, u64, u64);

struct Packed {
    version: u8,
    dictionary: u64,
    solid: bool,
}

/// What one entry is made of
struct Item {
    size: u64,
    crc: u32,
    /// None if it is stored
    packed: Option<Packed>,
    /// Its data, in order
    parts: Vec<Span>,
    /// The same as an earlier file
    copy_of: Option<usize>,
}

impl Item {
    fn data(&self) -> u64 {
        self.parts.iter().map(|p| p.2 - p.1).sum()
    }

    /// Bytes that the disk gives back for sure, behind a place in the data
    fn freeable(&self, used: u64) -> u64 {
        let mut skip = used;
        let mut sum = 0;
        for &(_, a, b) in &self.parts {
            let from = a + skip.min(b - a);
            skip -= from - a;
            sum += (b / UNIT * UNIT).saturating_sub(from.next_multiple_of(UNIT));
        }
        sum
    }
}

/// The data of one entry, across all volumes
struct Data<'a> {
    files: &'a [File],
    parts: &'a [Span],
    k: usize,
    at: u64,
}

impl<'a> Data<'a> {
    fn new(files: &'a [File], parts: &'a [Span], mut skip: u64) -> Self {
        let mut k = 0;
        while k < parts.len() && skip >= parts[k].2 - parts[k].1 {
            skip -= parts[k].2 - parts[k].1;
            k += 1;
        }
        Self { files, parts, k, at: skip }
    }

    fn left(&self) -> u64 {
        self.parts[self.k.min(self.parts.len())..].iter().map(|p| p.2 - p.1).sum::<u64>() - self.at
    }
}

impl Read for Data<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while let Some(&(v, a, b)) = self.parts.get(self.k) {
            let left = b - a - self.at;
            if left == 0 {
                self.k += 1;
                self.at = 0;
                continue;
            }
            let n = (buf.len() as u64).min(left) as usize;
            let got = disk::read_at(&self.files[v], &mut buf[..n], a + self.at)?;
            self.at += got as u64;
            return Ok(got);
        }
        Ok(0)
    }
}

pub(crate) struct Prepared {
    items: Vec<Item>,
    /// Recovery records. Of no use as soon as something is freed.
    spare: Vec<Span>,
    files: Vec<File>,
    paths: Vec<PathBuf>,
    notes: Vec<String>,
    target: PathBuf,
    list_crc: u32,
    old: Option<journal::State>,
    from: Flow,
    pub plan: Plan,
}

fn items(r: &Rar) -> Result<(Vec<Item>, Vec<Span>)> {
    let mut items: Vec<Item> = Vec::new();
    let mut names: Vec<Vec<u8>> = Vec::new();
    let mut spare = Vec::new();
    let mut goes_on = false;
    for (v, a) in r.volumes.iter().enumerate() {
        let a = a.as_rar50().context("Only archives of RAR 5 and newer can be freed while unpacking, this one is older. Nothing was changed")?;
        for s in a.services().filter(|s| s.name_bytes() == b"RR") {
            spare.push((v, s.block.data_range.start as u64, s.block.data_range.end as u64));
        }
        for h in a.files() {
            let no =
                |why: &str| Error::msg(format!("The archive cannot be freed while unpacking, because of {:?}: {why}. Nothing was changed", h.name_lossy()));
            ensure!(!h.encrypted, no("RAR archives with a password can only be unpacked the normal way"));
            let part = (v, h.block.data_range.start as u64, h.block.data_range.end as u64);
            ensure!(goes_on == h.is_split_before(), no("a part of it is missing"));
            if !goes_on {
                let copy_of = match &h.redirection {
                    Some(l) if l.redirection_type >= 4 => {
                        Some(names.iter().rposition(|n| *n == l.target_name).ok_or_else(|| no("it is a copy of a file that is not there"))?)
                    }
                    Some(_) => bail!(no("it is a link")),
                    None => None,
                };
                items.push(Item { size: 0, crc: 0, packed: None, parts: Vec::new(), copy_of });
                names.push(h.name_bytes().to_vec());
            }
            let i = items.last_mut().expect("just added");
            if part.1 < part.2 {
                i.parts.push(part);
            }
            goes_on = h.is_split_after();
            if goes_on || h.is_directory() {
                continue;
            }
            i.size = h.known_unpacked_size().ok_or_else(|| no("its size is not known"))?;
            if i.copy_of.is_some() {
                i.parts.clear();
                continue;
            }
            i.crc = match h.data_crc32 {
                Some(c) => c,
                None if i.size == 0 => 0,
                None => bail!(no("it has another kind of checksum")),
            };
            if h.is_stored() {
                ensure!(i.data() == i.size, no("the archive is damaged at this place"));
            } else {
                let c = h.decoded_compression_info().map_err(|e| no(&e.to_string()))?;
                ensure!(c.dictionary_size <= DICTIONARY, no("its dictionary is larger than 1 GB"));
                i.packed = Some(Packed { version: c.coding_version(), dictionary: c.dictionary_size, solid: c.solid });
            }
        }
    }
    ensure!(!goes_on && items.len() == r.entries.len(), "The list of the archive is damaged. Nothing was changed");
    for k in 0..items.len() {
        if let Some(from) = items[k].copy_of {
            items[k].size = items[from].size;
        }
    }
    Ok((items, spare))
}

/// Whether the decoder is needed again for what begins at this entry
fn goes_on(items: &[Item], from: usize) -> bool {
    items[from.min(items.len())..].iter().find_map(|i| i.packed.as_ref()).is_some_and(|p| p.solid)
}

fn side(archive: &Path, k: u8) -> PathBuf {
    let mut n = archive.as_os_str().to_owned();
    n.push(format!(".zipwright-{k}"));
    n.into()
}

pub(crate) fn prepare(archive: &Path, r: &Rar, o: &Options) -> Result<Prepared> {
    ensure!(o.only.is_none(), "Only a whole archive can be freed while unpacking");
    let (items, spare) = items(r)?;
    let mut sum = crc32fast::Hasher::new();
    for (i, e) in items.iter().zip(&r.entries) {
        sum.update(e.name.as_bytes());
        for n in [i.size, i.crc.into(), i.data(), i.parts.first().map_or(0, |p| p.1)] {
            sum.update(&n.to_le_bytes());
        }
    }
    let list_crc = sum.finalize();
    let target = full(&o.target)?;
    ensure!(!target.exists() || target.is_dir(), "{} is a file, not a folder", show(&target));
    let near = existing(&target);
    let have = disk::free_space(near).context("Cannot ask for the free space")?;
    let there = disk::identity(&disk::open_folder(near)?)?;
    let mut files = Vec::new();
    for p in &r.paths {
        let f = open_archive(p, true)?;
        let a = disk::identity(&f)?;
        ensure!(a.links <= 1, "This archive has a second name on the disk (a hard link). Freeing would destroy it there as well");
        ensure!(a.volume == there.volume, "The archive is on another disk than the target folder. Freeing it would bring nothing, so unpack it without that");
        files.push(f);
    }
    let old = if journal::path_for(archive).exists() { Journal::open(archive, r.size, list_crc, &target)?.1 } else { None };
    let from = old.as_ref().and_then(|s| s.flow).unwrap_or_default();
    ensure!(from.entry <= items.len(), "The notes about this archive are damaged");
    let mut notes = Vec::new();
    let paths = places(&r.entries, &o.base, &mut notes).iter().map(|p| target.join(p.iter().collect::<PathBuf>())).collect();
    let (mut most, mut size, mut n) = (0u64, 0u64, 0);
    for (k, (i, _)) in items.iter().zip(&r.entries).enumerate().skip(from.entry).filter(|(_, (_, e))| e.kind != Kind::Folder) {
        let (out, used) = if k == from.entry { (from.out, from.used) } else { (0, 0) };
        n += 1;
        size += i.size - out.min(i.size);
        most += on_disk(i.size).saturating_sub(out + i.freeable(used));
    }
    // The state of the decoder is there twice for a moment.
    let packed = || items[from.entry..].iter().filter_map(|i| i.packed.as_ref());
    let states = 2 * packed().map(|p| p.dictionary + (8 << 20)).max().unwrap_or(0);
    let spare_room = have.saturating_sub(most + states + RESERVE);
    let room = o.room.unwrap_or((r.size / 10).min(4 << 30)).max(LEAST_ROOM).min(spare_room.max(LEAST_ROOM));
    let plan = Plan { files: n, size, archive: r.size, room, need: most + states + room + RESERVE, have, resumed: old.is_some() };
    Ok(Prepared { items, spare, files, paths, notes, target, list_crc, old, from, plan })
}

/// One entry from its place to its end. `between` hears after every block how far it is, and may stop.
fn unpack(
    i: &Item,
    files: &[File],
    decoder: &mut Decoder,
    (out, used): (u64, u64),
    sink: &mut impl FnMut(&[u8]) -> Result<()>,
    between: &mut impl FnMut(u64, u64, &Decoder) -> Result<()>,
) -> Result<()> {
    let mut data = BufReader::with_capacity(1 << 20, Data::new(files, &i.parts, used));
    let Some(p) = &i.packed else {
        let mut buf = vec![0; 1 << 20];
        let mut at = out;
        while at < i.size {
            let n = (i.size - at).min(buf.len() as u64) as usize;
            data.read_exact(&mut buf[..n]).context("Cannot read the archive")?;
            sink(&buf[..n])?;
            at += n as u64;
            between(at, at, decoder)?;
        }
        return Ok(());
    };
    if used == 0 {
        decoder.begin(p.version, p.dictionary as usize, p.solid, i.size)?;
    }
    if i.size == 0 && i.parts.is_empty() {
        return Ok(());
    }
    while decoder.step(&mut data, sink)? == Step::Between {
        between(decoder.out(), decoder.used, decoder)?;
    }
    nothing_left(data.get_ref().left() + data.buffer().len() as u64)
}

/// Reads and checks everything. Nothing is touched yet.
fn test(p: &Prepared, names: &[String], threads: usize, progress: &Progress) -> Result<()> {
    progress.testing.store(0, Relaxed);
    progress.to_test.store(p.items.iter().filter(|i| i.copy_of.is_none()).map(|i| i.size).sum(), Relaxed);
    // What is solid has to go one after the other.
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for (k, i) in p.items.iter().enumerate().filter(|(_, i)| i.copy_of.is_none()) {
        match groups.last_mut() {
            Some(g) if i.packed.as_ref().is_none_or(|p| p.solid) => g.push(k),
            _ => groups.push(vec![k]),
        }
    }
    let size = |g: &Vec<usize>| g.iter().map(|&k| p.items[k].size).sum::<u64>();
    groups.sort_by_key(|g| u64::MAX - size(g));
    let each = p.items.iter().filter_map(|i| i.packed.as_ref()).map(|p| p.dictionary + p.dictionary / 4 + (8 << 20)).max().unwrap_or(1);
    let threads = threads.min((TESTS / each) as usize).max(1);
    let halt = AtomicBool::new(false);
    // Their memory is large, so it is used again.
    let decoders: Mutex<Vec<Decoder>> = Mutex::default();
    let one = |g: &Vec<usize>| -> Result<()> {
        let mut decoder = decoders.lock().unwrap().pop().unwrap_or_default();
        for &k in g {
            let i = &p.items[k];
            progress.working_on(&names[k]);
            let mut crc = crc32fast::Hasher::new();
            let mut sink = |b: &[u8]| {
                crc.update(b);
                progress.testing.fetch_add(b.len() as u64, Relaxed);
                Ok(())
            };
            let mut between = |_, _, _: &Decoder| if progress.stopped() || halt.load(Relaxed) { Err(Stopped.into()) } else { Ok(()) };
            let r = unpack(i, &p.files, &mut decoder, (0, 0), &mut sink, &mut between);
            let r = r.and_then(|()| if crc.finalize() == i.crc { Ok(()) } else { Err(Error::msg(WRONG)) });
            if let Err(e) = r {
                halt.store(true, Relaxed);
                return Err(if e.is::<Stopped>() { e } else { Error::msg(format!("{:?} cannot be unpacked: {e:#}. Nothing was changed", names[k])) });
            }
        }
        decoders.lock().unwrap().push(decoder);
        Ok(())
    };
    let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build()?;
    let all: Vec<Error> = pool.install(|| groups.par_iter().with_max_len(1).map(one).filter_map(Result::err).collect());
    progress.to_test.store(0, Relaxed);
    // The others only stopped because of the one with the reason.
    let first = all.iter().position(|e| !e.is::<Stopped>()).unwrap_or(0);
    all.into_iter().nth(first).map_or(Ok(()), Err)
}

/// How finished files come to the disk
struct Shelf<'a> {
    p: &'a Prepared,
    r: &'a Rar,
    foreign: bool,
    replace: bool,
}

/// A file that is finished, but maybe not on the disk yet
enum Fresh {
    Written(usize, File),
    Waiting(usize, Vec<u8>),
}

impl Shelf<'_> {
    fn create(&self, k: usize) -> Result<File> {
        let x = &self.p.paths[k];
        if self.replace && x.symlink_metadata().is_ok() {
            disk::patiently(|| std::fs::remove_file(x)).with_context(|| format!("Cannot replace {}", show(x)))?;
        }
        File::create_new(x).with_context(|| format!("Cannot write {}", show(x)))
    }

    fn close(&self, fresh: &Fresh) -> Result<()> {
        let made;
        let (k, f) = match fresh {
            Fresh::Written(k, f) => (*k, f),
            Fresh::Waiting(k, b) => {
                made = self.create(*k)?;
                (&made).write_all(b).with_context(|| format!("Cannot write {}", show(&self.p.paths[*k])))?;
                (*k, &made)
            }
        };
        let e = &self.r.entries[k];
        if self.foreign {
            zone::mark(&self.p.paths[k]);
        }
        if let Some(t) = e.modified {
            // Some file systems cannot hold every time. That is no reason to fail.
            let _ = f.set_modified(t);
        }
        #[cfg(unix)]
        if e.mode & 0o777 != 0 {
            let _ = f.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(e.mode & 0o777));
        }
        disk::push(f).context("The disk did not take the file")
    }
}

struct Books<'a> {
    archive: &'a Path,
    shelf: Shelf<'a>,
    journal: Journal,
    eaters: Vec<Eater>,
    folder: File,
    /// The entry before which everything is freed, and how much of its data
    freed: (usize, u64),
    /// Bytes written since the last note
    ahead: u64,
    noted: Instant,
    side: u8,
    fresh: Vec<Fresh>,
    /// Bytes of them that are only in memory
    waiting: u64,
}

impl Books<'_> {
    fn put(&mut self) -> Result<()> {
        self.fresh.par_iter().with_max_len(8).try_for_each(|f| self.shelf.close(f))?;
        self.fresh.clear();
        self.waiting = 0;
        Ok(())
    }

    fn note(&mut self, progress: &Progress, mut flow: Flow, state: Option<&Decoder>) -> Result<()> {
        self.put()?;
        let p = self.shelf.p;
        if let Some(d) = state {
            self.side ^= 1;
            let b = d.save();
            let f = disk::patiently(|| File::create(side(self.archive, self.side))).and_then(|mut f| f.write_all(&b).and_then(|()| f.sync_all()));
            f.context("Cannot write the state next to the archive")?;
            flow.side = Some((self.side, crc32fast::hash(&b)));
        }
        self.journal.flow(&self.folder, &flow)?;
        let (mut k, mut from) = self.freed;
        while k < p.items.len() && (k, from) < (flow.entry, flow.used) {
            let i = &p.items[k];
            let to = if k < flow.entry { i.data() } else { flow.used };
            self.eat(progress, &i.parts, from, to)?;
            if k == flow.entry {
                from = to;
                break;
            }
            (k, from) = (k + 1, 0);
        }
        self.freed = (k, from);
        self.ahead = 0;
        self.noted = Instant::now();
        Ok(())
    }

    /// Frees a part of the data of one entry
    fn eat(&mut self, progress: &Progress, parts: &[Span], from: u64, to: u64) -> Result<()> {
        let mut at = 0;
        for &(v, a, b) in parts {
            let (x, y) = (from.clamp(at, at + b - a) - at + a, to.clamp(at, at + b - a) - at + a);
            self.eaters[v].eat(x, y)?;
            progress.freed.fetch_add(y - x, Relaxed);
            at += b - a;
        }
        Ok(())
    }
}

pub(crate) fn run(archive: &Path, r: Rar, o: &Options, progress: &Progress) -> Result<Report> {
    let mut p = prepare(archive, &r, o)?;
    let notes = std::mem::take(&mut p.notes);
    if p.plan.need > p.plan.have {
        bail!("Not enough space: {} are needed, {} are free. Nothing was changed", text::size(p.plan.need), text::size(p.plan.have));
    }
    if !p.plan.resumed && !disk::can_free_parts(archive.parent().context("The archive has no folder")?)? {
        bail!("This disk cannot free parts of a file (NTFS, ReFS, APFS and most Linux file systems can). Nothing was changed");
    }
    let own = |x: &PathBuf| r.paths.contains(x) || *x == journal::path_for(archive) || *x == side(archive, 0) || *x == side(archive, 1);
    ensure!(!p.paths.iter().any(own), "The archive has a file with its own name in it. Choose another folder");
    let is_file = |k: usize| r.entries[k].kind != Kind::Folder;
    if !o.overwrite && !p.plan.resumed {
        let there: Vec<&PathBuf> = p.paths.iter().enumerate().filter(|(k, p)| is_file(*k) && p.symlink_metadata().is_ok()).map(|(_, p)| p).collect();
        if let Some(first) = there.first() {
            bail!("{} would be replaced, the first is {}. Choose another folder, or allow it", text::files(there.len() as u64), show(first));
        }
    }
    progress.total.store(p.plan.size, Relaxed);
    progress.files_total.store(p.plan.files, Relaxed);
    progress.span(p.items.iter().map(Item::data).sum());
    let names: Vec<String> = r.entries.iter().map(|e| e.name.clone()).collect();
    let threads = o.threads.unwrap_or_else(|| std::thread::available_parallelism().map_or(4, |n| n.get())).max(1);
    let tested = p.old.as_ref().is_some_and(|s| !s.tested.is_empty());
    if !tested {
        test(&p, &names, threads, progress)?;
    }
    std::fs::create_dir_all(&p.target).with_context(|| format!("Cannot make the folder {}", show(&p.target)))?;
    for (k, x) in p.paths.iter().enumerate() {
        let f = if is_file(k) { x.parent().unwrap_or(&p.target) } else { x };
        std::fs::create_dir_all(f).with_context(|| format!("Cannot make the folder {}", show(f)))?;
    }
    let (journal, _) = Journal::open(archive, r.size, p.list_crc, &p.target)?;
    let eaters = p.files.iter().map(|f| Eater::new(f.try_clone()?)).collect::<Result<_>>()?;
    let foreign = zone::marked(archive);
    let r = Rar { volumes: Vec::new(), ..r };
    let mut books = Books {
        archive,
        shelf: Shelf { p: &p, r: &r, foreign, replace: o.overwrite || p.plan.resumed },
        journal,
        eaters,
        folder: disk::open_folder(&p.target)?,
        freed: (0, 0),
        ahead: 0,
        noted: Instant::now(),
        side: p.from.side.map_or(0, |s| s.0),
        fresh: Vec::new(),
        waiting: 0,
    };
    if !tested {
        books.journal.tested(&books.folder, 0)?;
    }
    for &(v, a, b) in &p.spare {
        books.eaters[v].eat(a, b)?;
    }
    write(&p, &r, &mut books, progress)?;

    let mut report = Report { files: progress.files_done.load(Relaxed), size: progress.done.load(Relaxed), notes, ..Report::default() };
    for (e, x) in r.entries.iter().zip(&p.paths).filter(|(e, _)| e.kind == Kind::Folder).rev() {
        if let (Some(t), Ok(f)) = (e.modified, open_to_change(x)) {
            let _ = f.set_modified(t);
        }
    }
    report.peak = progress.peak.load(Relaxed).max(0) as u64;
    let Books { journal, eaters, folder, .. } = books;
    disk::settle(&folder, &folder).or_else(|_| folder.sync_all()).ok();
    drop((eaters, p));
    for v in r.paths.iter().rev() {
        disk::patiently(|| std::fs::remove_file(v)).context("Everything is unpacked, but the empty archive could not be deleted")?;
    }
    for k in 0..2 {
        let _ = disk::patiently(|| std::fs::remove_file(side(archive, k)));
    }
    journal.remove()?;
    report.archive_gone = true;
    Ok(report)
}

fn write(p: &Prepared, r: &Rar, books: &mut Books, progress: &Progress) -> Result<()> {
    let mut decoder = Decoder::default();
    if let Some((k, crc)) = p.from.side {
        let b = std::fs::read(side(books.archive, k)).with_context(|| format!("Cannot read {}, which is needed to go on", show(&side(books.archive, k))))?;
        ensure!(crc32fast::hash(&b) == crc, "{} was changed. It is needed to go on", show(&side(books.archive, k)));
        decoder = Decoder::load(&b).context("The notes about this archive are damaged")?;
    }
    // What an earlier run noted, but maybe could not free any more
    for i in &p.items[..p.from.entry] {
        books.eat(progress, &i.parts, 0, i.data())?;
    }
    if let Some(i) = p.items.get(p.from.entry) {
        books.eat(progress, &i.parts, 0, p.from.used)?;
    }
    books.freed = (p.from.entry, p.from.used);
    progress.freed.store(0, Relaxed);
    let mut before: u64 = p.items[..p.from.entry].iter().map(Item::data).sum();
    progress.mark(0, before + p.from.used);
    let step = p.plan.room / 2;
    for (k, i) in p.items.iter().enumerate().skip(p.from.entry) {
        let e = &r.entries[k];
        if e.kind == Kind::Folder {
            continue;
        }
        progress.working_on(&e.name);
        let x = &p.paths[k];
        let start = if k == p.from.entry { p.from } else { Flow { entry: k, ..Flow::default() } };
        let small = start.out == 0 && i.size <= SMALL && i.copy_of.is_none();
        let mut memory = Vec::new();
        let file = if small {
            memory.reserve(i.size as usize);
            None
        } else if start.out > 0 {
            let f = std::fs::OpenOptions::new().read(true).write(true).open(x);
            let mut f = f.with_context(|| {
                format!("A part of this file was already unpacked and freed in the archive, but {} is not there any more. Put it back to go on", show(x))
            })?;
            ensure!(f.metadata()?.len() >= start.out, "{} is shorter than it was. It has to stay as it is until the job is finished", show(x));
            // A virus scanner can hold the file for a long time, then it keeps its length. What is behind this
            // place comes from the run before, and is written over with the same.
            let _ = f.set_len(start.out);
            f.seek(SeekFrom::Start(start.out))?;
            Some(f)
        } else {
            Some(books.shelf.create(k)?)
        };
        let crc = std::cell::RefCell::new(crc32fast::Hasher::new_with_initial_len(start.crc, start.out));
        let ahead = std::cell::Cell::new(books.ahead);
        let mut marked = start.used;
        let mut whole = |b: &[u8]| -> Result<()> {
            match &file {
                Some(f) => (&mut &*f).write_all(b).with_context(|| format!("Cannot write {}. What is done so far is not lost", show(x)))?,
                None => memory.extend_from_slice(b),
            }
            crc.borrow_mut().update(b);
            ahead.set(ahead.get() + b.len() as u64);
            progress.done.fetch_add(b.len() as u64, Relaxed);
            progress.wrote(b.len() as u64);
            Ok(())
        };
        if let Some(from) = i.copy_of {
            books.put()?;
            let mut from = File::open(&p.paths[from]).with_context(|| format!("Cannot read {}, of which another file is a copy", show(&p.paths[from])))?;
            let mut buf = vec![0; 1 << 20];
            loop {
                let n = from.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                if progress.stopped() {
                    return Err(Stopped.into());
                }
                whole(&buf[..n])?;
            }
        } else {
            let mut between = |at: u64, used: u64, d: &Decoder| {
                progress.mark(before + marked, before + used);
                marked = used;
                let stop = progress.stopped();
                if let Some(f) = &file
                    && (ahead.get() >= step || stop)
                {
                    disk::push(f).context("The disk did not take the file")?;
                    let flow = Flow { entry: k, out: at, used, crc: crc.borrow().clone().finalize(), side: None };
                    let state = (i.packed.is_some() || goes_on(&p.items, k + 1)).then_some(d);
                    books.note(progress, flow, state)?;
                    ahead.set(0);
                }
                if stop { Err(Stopped.into()) } else { Ok(()) }
            };
            unpack(i, &p.files, &mut decoder, (start.out, start.used), &mut whole, &mut between)
                .map_err(|x| if x.is::<Stopped>() { x } else { x.context(format!("{:?}", e.name)) })?;
            let sum = crc.borrow().clone().finalize();
            ensure!(sum == i.crc, "{:?}: {WRONG}", e.name);
        }
        books.ahead = ahead.get();
        progress.mark(before + marked, before + i.data());
        before += i.data();
        books.waiting += memory.len() as u64;
        books.fresh.push(file.map_or_else(|| Fresh::Waiting(k, memory), |f| Fresh::Written(k, f)));
        progress.files_done.fetch_add(1, Relaxed);
        let solid = goes_on(&p.items, k + 1);
        let stop = progress.stopped();
        let many = books.fresh.len() >= WAITING.0 || books.waiting >= WAITING.1;
        if books.ahead >= step || stop || !solid && (many || books.noted.elapsed() >= NOTE) {
            books.note(progress, Flow { entry: k + 1, ..Flow::default() }, solid.then_some(&decoder))?;
        } else if many {
            books.put()?;
        }
        if stop {
            return Err(Stopped.into());
        }
    }
    books.note(progress, Flow { entry: p.items.len(), ..Flow::default() }, None)
}

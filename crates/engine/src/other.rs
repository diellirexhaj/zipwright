//! RAR and 7z archives: only reading. The decoders come from the crates `rars` and `sevenz-rust2`.
//! Here their files are named, written by several threads, and reported like those of a zip file.

use crate::disk;
use crate::melt;
use crate::names;
use crate::progress::{Progress, Stopped};
use crate::secret::Locked;
use crate::text;
use crate::unpack::{Options, Plan, Report, existing, full, on_disk, open_to_change, places, show};
use crate::zip::{Entry, Kind, Lock, Method, Zip};
use crate::zone;
use anyhow::{Context, Error, Result, bail, ensure};
use rars::{ArchiveMember, ArchiveReadOptions, ExtractedLink, ExtractionDecision, ExtractionErrorAction};
use sevenz_rust2 as sz;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

/// Files up to this size wait in memory until they are checked, and are then written by any thread.
const SMALL: usize = 1 << 20;
/// How many of them may wait
const QUEUE: usize = 128;
/// Memory for the dictionaries of 7z blocks that are unpacked at the same time
const DICTIONARIES: u64 = 2 << 30;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    Zip,
    Rar,
    SevenZip,
}

impl Format {
    pub fn name(self) -> &'static str {
        match self {
            Self::Zip => "Zip",
            Self::Rar => "RAR",
            Self::SevenZip => "7z",
        }
    }
}

/// RAR or 7z, by the first bytes. Everything else is left to the zip reader.
pub fn format(p: &Path) -> Option<Format> {
    let mut b = [0; 8];
    let n = disk::read_at(&File::open(p).ok()?, &mut b, 0).ok()?;
    let b = &b[..n];
    if b.starts_with(b"Rar!\x1a\x07") || b.starts_with(b"RE\x7e\x5e") {
        Some(Format::Rar)
    } else if b.starts_with(b"7z\xbc\xaf\x27\x1c") {
        Some(Format::SevenZip)
    } else {
        None
    }
}

/// Whether Zipwright would open this file instead of packing it
pub fn is_archive(p: &Path) -> bool {
    let named = p.extension().is_some_and(|x| ["zip", "rar", "7z"].iter().any(|n| x.eq_ignore_ascii_case(n)));
    p.is_file() && (named || format(p).is_some() || File::open(p).is_ok_and(|f| Zip::looks_like(&f)))
}

pub struct List {
    pub format: Format,
    pub entries: Vec<Entry>,
    /// All parts of a split archive together
    pub size: u64,
    pub parts: usize,
}

/// What is in an archive of any kind. Fails with `Locked` if already the list needs a password.
pub fn list(p: &Path, password: Option<&str>) -> Result<List> {
    match format(p) {
        Some(Format::Rar) => {
            let r = Rar::open(p, password)?;
            Ok(List { format: Format::Rar, size: r.size, parts: r.volumes.len(), entries: r.entries })
        }
        Some(_) => {
            let size = std::fs::metadata(p)?.len();
            Ok(List { format: Format::SevenZip, size, parts: 1, entries: seven_entries(&seven_open(p, password)?) })
        }
        None => {
            let z = Zip::read(&File::open(p).with_context(|| format!("Cannot open {}", show(p)))?)?;
            Ok(List { format: Format::Zip, size: z.size, parts: 1, entries: z.entries })
        }
    }
}

fn entry(name: String, kind: Kind, method: Method, encrypted: bool, packed: u64, size: u64, modified: Option<SystemTime>, mode: u32) -> Entry {
    Entry { name, kind, method, encrypted, lock: Lock::None, crc: 0, packed, size, modified, mode, header: 0, end: 0, pieces: None }
}

// RAR

pub(crate) struct Rar {
    pub volumes: Vec<rars::Archive>,
    pub paths: Vec<PathBuf>,
    pub members: Vec<ArchiveMember>,
    pub entries: Vec<Entry>,
    pub size: u64,
}

fn rar_error(e: &rars::Error, tried: bool) -> Error {
    match e.kind() {
        rars::ErrorKind::PasswordRequired => Locked { wrong: false }.into(),
        rars::ErrorKind::BadPassword => Locked { wrong: tried }.into(),
        _ => Error::msg(format!("{}", e.root_cause())),
    }
}

impl Rar {
    fn open(p: &Path, password: Option<&str>) -> Result<Self> {
        let first = rars::volume_name::find_first(p).unwrap_or_else(|| p.to_path_buf());
        let options = ArchiveReadOptions::with_optional_password(password.map(str::as_bytes));
        let read = |p: &Path| rars::ArchiveReader::read_path_with_options(p, options).map_err(|e| rar_error(&e, password.is_some()));
        let one = read(&first)?;
        let paths = if one.is_volume() { rars::volume_name::find_set(&first) } else { vec![first] };
        let mut size = 0;
        let mut volumes = Vec::new();
        for (k, p) in paths.iter().enumerate() {
            size += std::fs::metadata(p)?.len();
            volumes.push(if k == 0 { one.clone() } else { read(p).with_context(|| show(p))? });
        }
        let ends = volumes.last().is_none_or(|v| v.has_next_volume() != Some(true));
        ensure!(ends && volumes[0].is_first_volume() != Some(false), "Parts of this split archive are missing. All of them have to be in the same folder");
        let members = rars::volume_members(&volumes).map_err(|e| rar_error(&e, password.is_some()))?;
        let encoding = rars::detect_volume_legacy_name_encoding(&volumes);
        let entries = members.iter().map(|m| rar_entry(m, encoding)).collect();
        Ok(Self { volumes, paths, members, entries, size })
    }
}

fn rar_entry(m: &ArchiveMember, encoding: Option<rars::filename::LegacyNameEncoding>) -> Entry {
    let raw = m.decoded_name(encoding).map_or_else(|_| m.meta.name.clone(), std::borrow::Cow::into_owned);
    let mode = if m.meta.attr_source() == rars::AttrSource::Unix { m.meta.file_attr as u32 } else { 0 };
    let kind = if m.meta.is_directory {
        Kind::Folder
    } else if m.meta.is_redirection || mode & 0o170000 == 0o120000 {
        Kind::Link
    } else {
        Kind::File
    };
    // Some archives do not know the size of a file.
    let size = if m.meta.unpacked_size > 1 << 50 { 0 } else { m.meta.unpacked_size };
    let modified = m.meta.modification_time().and_then(|t| t.try_into().ok());
    let method = if m.meta.is_stored { Method::Stored } else { Method::Rar };
    entry(String::from_utf8_lossy(&raw).into_owned(), kind, method, m.meta.is_encrypted, m.meta.packed_size, size, modified, mode & 0o7777)
}

/// Goes along the list while the files come out in its order.
struct Follow<'a> {
    members: &'a [ArchiveMember],
    next: usize,
}

impl Follow<'_> {
    fn find(&mut self, name: &[u8], folder: bool) -> Option<usize> {
        let k = self.members[self.next..].iter().position(|m| m.meta.name == name && m.meta.is_directory == folder)?;
        self.next += k + 1;
        Some(self.next - 1)
    }
}

fn unpack_rar(r: &Rar, o: &Options, wanted: &[bool], crew: &Arc<Crew>) -> Result<()> {
    let password = o.password.as_deref();
    let stop = rars::ReadCancellation::from(crew.progress.stop_sign());
    let threads = threads(o);
    let bad = |m: &ArchiveMember, e: &rars::Error| {
        if e.ends_extraction() || matches!(e.kind(), rars::ErrorKind::Cancelled | rars::ErrorKind::PasswordRequired) {
            return Ok(ExtractionErrorAction::Abort);
        }
        if let Some(i) = r.members.iter().position(|x| x.meta.name == m.meta.name && x.meta.is_directory == m.meta.is_directory).filter(|&i| wanted[i]) {
            crew.fail(i, format!("{}", e.root_cause()));
        }
        Ok(ExtractionErrorAction::Continue)
    };
    let options = ArchiveReadOptions::with_optional_password(password.map(str::as_bytes)).with_cancellation(&stop).with_threads(threads);
    let part: u64 = r.entries.iter().zip(wanted).filter(|(_, w)| **w).map(|(e, _)| e.size).sum();
    let all: u64 = r.entries.iter().map(|e| e.size).sum();
    let r = if o.only.is_some() && r.volumes.len() == 1 && part < all / 2 {
        // A few files: go past the others without unpacking them, and end after the last one.
        let last = wanted.iter().rposition(|w| *w);
        let mut i = 0;
        let decide = |m: &ArchiveMember| {
            let k = i;
            i += 1;
            if last.is_none_or(|l| k > l) {
                return Ok(ExtractionDecision::Stop);
            }
            if !wanted[k] || m.meta.is_directory {
                return Ok(ExtractionDecision::Skip);
            }
            if let Some(l) = m.readable_redirection() {
                crew.link(k, l.redirection_type >= 4, &l.target_name);
                return Ok(ExtractionDecision::Skip);
            }
            Ok(ExtractionDecision::Extract(crew.sink(k)))
        };
        r.volumes[0].extract_with_control_and_errors(options.with_solid_skip_budget(u64::MAX), decide, bad).map(drop)
    } else {
        let follow = std::cell::RefCell::new(Follow { members: &r.members, next: 0 });
        let find = |m: &rars::ExtractedEntryMeta| follow.borrow_mut().find(&m.name, m.is_directory).filter(|&i| wanted[i]);
        let open = |m: &rars::ExtractedEntryMeta| {
            let sink: Box<dyn Write> = match find(m) {
                Some(i) if !m.is_directory => crew.sink(i),
                _ => Box::new(io::sink()),
            };
            Ok(sink)
        };
        let link = |m: &rars::ExtractedEntryMeta, l: ExtractedLink| {
            if let Some(i) = find(m) {
                crew.link(i, !l.is_symlink(), l.target());
            }
            Ok(())
        };
        let options = options.with_member_error_handler(&bad);
        match &r.volumes[..] {
            [one] => one.extract_with_links(options, open, link),
            many => rars::extract_volumes_with_links(many, options, open, link),
        }
    };
    r.map_err(|e| if e.kind() == rars::ErrorKind::Cancelled { Stopped.into() } else { rar_error(&e, password.is_some()) })
}

// 7z

fn seven_error(e: &sz::Error, tried: bool) -> Error {
    match e {
        sz::Error::PasswordRequired => Locked { wrong: false }.into(),
        sz::Error::MaybeBadPassword(_) => Locked { wrong: tried }.into(),
        // With a wrong password, the list itself is only noise.
        sz::Error::ChecksumVerificationFailed | sz::Error::NextHeaderCrcMismatch | sz::Error::BadTerminatedHeader(_) if tried => Locked { wrong: true }.into(),
        e => Error::msg(e.to_string()),
    }
}

fn seven_password(p: Option<&str>) -> sz::Password {
    p.map_or_else(sz::Password::empty, sz::Password::new)
}

fn seven_open(p: &Path, password: Option<&str>) -> Result<sz::Archive> {
    sz::Archive::open_with_password(p, &seven_password(password)).map_err(|e| seven_error(&e, password.is_some()))
}

fn seven_entries(a: &sz::Archive) -> Vec<Entry> {
    // Files of one block are packed together. Each gets its share, by its size.
    let mut sizes = vec![0u64; a.blocks.len()];
    for (f, b) in a.files.iter().zip(&a.stream_map.file_block_index) {
        if let Some(b) = b {
            sizes[*b] = sizes[*b].saturating_add(f.size);
        }
    }
    let firsts = a.stream_map.block_first_pack_stream_index();
    let packed: Vec<u64> = (0..a.blocks.len())
        .map(|b| {
            let from = firsts.get(b).copied().unwrap_or(0);
            let to = from + a.blocks[b].packed_streams().len().max(1);
            a.pack_sizes().get(from..to.min(a.pack_sizes().len())).map_or(0, |s| s.iter().sum())
        })
        .collect();
    a.files
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let block = a.stream_map.file_block_index.get(i).copied().flatten();
            let share = block.map_or(0, |b| (u128::from(packed[b]) * u128::from(f.size) / u128::from(sizes[b].max(1))) as u64);
            let mode = if f.has_windows_attributes && f.windows_attributes & 0x8000 != 0 { f.windows_attributes >> 16 } else { 0 };
            let kind = match f.is_directory {
                true => Kind::Folder,
                false if mode & 0o170000 == 0o120000 => Kind::Link,
                false => Kind::File,
            };
            let modified = f.has_last_modified_date.then(|| f.last_modified_date.into());
            entry(f.name.clone(), kind, Method::SevenZip, a.is_file_encrypted(i), share, f.size, modified, mode & 0o7777)
        })
        .collect()
}

/// The memory that unpacking a block needs
fn dictionary(b: &sz::Block) -> u64 {
    b.coders
        .iter()
        .map(|c| match (c.encoder_method_id(), c.properties()) {
            ([0x21], [p, ..]) if *p < 40 => (2 | u64::from(p & 1)) << (p / 2 + 11),
            ([3, 1, 1], [_, a, b, c, d, ..]) => u32::from_le_bytes([*a, *b, *c, *d]).into(),
            ([3, 4, 1], [_, a, b, c, d, ..]) => u32::from_le_bytes([*a, *b, *c, *d]).into(),
            _ => 32 << 20,
        })
        .max()
        .unwrap_or(0)
        .max(1 << 20)
}

fn unpack_seven(p: &Path, a: &sz::Archive, o: &Options, wanted: &[bool], crew: &Arc<Crew>) -> Result<()> {
    let password = seven_password(o.password.as_deref());
    let map = &a.stream_map;
    // Empty files belong to no block.
    for i in (0..a.files.len()).filter(|&i| wanted[i] && !a.files[i].is_directory && !a.files[i].has_stream && !a.files[i].is_anti_item) {
        crew.sink(i).flush()?;
    }
    let mut last = vec![None; a.blocks.len()];
    for (i, b) in map.file_block_index.iter().enumerate().filter(|(i, _)| wanted[*i]) {
        if let Some(b) = *b {
            last[b] = Some(i);
        }
    }
    let mut todo: Vec<usize> = (0..a.blocks.len()).filter(|&b| last[b].is_some()).collect();
    todo.sort_by_key(|&b| u64::MAX - a.blocks[b].get_unpack_size());
    let most = todo.iter().map(|&b| dictionary(&a.blocks[b])).max().unwrap_or(1);
    let workers = (threads(o) as u64).min(DICTIONARIES / most).clamp(1, todo.len().max(1) as u64) as usize;
    let each = (threads(o) / workers).max(1) as u32;
    let next = AtomicUsize::new(0);
    let wrong = Mutex::new(None);
    let work = || -> Result<()> {
        let mut file = BufReader::with_capacity(1 << 18, File::open(p)?);
        let mut buf = vec![0; 1 << 18];
        while let Some(&b) = todo.get(next.fetch_add(1, Relaxed)) {
            let mut i = map.block_first_file_index[b];
            let end = last[b].expect("only blocks with something in them");
            let mut at = i;
            let r = sz::BlockDecoder::new(each, b, a, &password, &mut file).for_each_entries(&mut |f, from| {
                at = i;
                i += 1;
                if crew.progress.stopped() {
                    return Err(io::Error::other(Stopped).into());
                }
                if wanted[at] && f.has_stream {
                    let mut to = crew.sink(at);
                    loop {
                        match from.read(&mut buf)? {
                            0 => break,
                            n => to.write_all(&buf[..n])?,
                        }
                    }
                    to.flush()?;
                }
                Ok(at < end)
            });
            if crew.progress.stopped() {
                return Ok(());
            }
            if let Err(e) = r {
                let e = seven_error(&e, o.password.is_some());
                if e.is::<Locked>() {
                    *wrong.lock().unwrap() = Some(e);
                    crew.progress.stop();
                    return Ok(());
                }
                for k in (at..=end).filter(|&k| wanted[k] && map.file_block_index[k] == Some(b)) {
                    crew.fail(k, if k == at { format!("{e}") } else { "the archive is damaged before it".into() });
                }
            }
        }
        Ok(())
    };
    let done: Vec<Result<()>> = std::thread::scope(|s| {
        let all: Vec<_> = (0..workers).map(|_| s.spawn(work)).collect();
        all.into_iter().map(|t| t.join().unwrap_or_else(|_| Err(Error::msg("The 7z decoder failed. The archive is probably damaged")))).collect()
    });
    if let Some(e) = wrong.into_inner().unwrap() {
        return Err(e);
    }
    done.into_iter().collect()
}

// Writing

/// A whole small file and its number
type Small = (usize, Vec<u8>);

struct Crew {
    progress: Progress,
    paths: Vec<PathBuf>,
    entries: Vec<(String, Option<SystemTime>, u32)>,
    /// Where each file begins if all lie one behind the other, for the map
    at: Vec<u64>,
    replace: bool,
    foreign: bool,
    /// Nothing is written.
    dry: bool,
    /// Taken away when everything was given out
    queue: Mutex<Option<SyncSender<Small>>>,
    failed: Mutex<Vec<(usize, String)>>,
    broken: Mutex<Option<Error>>,
    /// Which file, whether it is a copy of another one, and which
    links: Mutex<Vec<(usize, bool, String)>>,
}

impl Crew {
    fn sink(self: &Arc<Self>, i: usize) -> Box<dyn Write> {
        self.progress.working_on(&self.entries[i].0);
        Box::new(Sink { crew: self.clone(), i, waiting: Vec::new(), file: None, n: 0, good: false, lost: false })
    }

    fn fail(&self, i: usize, why: String) {
        let mut f = self.failed.lock().unwrap();
        if f.iter().all(|x| x.0 != i) {
            f.push((i, why));
        }
    }

    fn link(&self, i: usize, copy: bool, target: &[u8]) {
        self.links.lock().unwrap().push((i, copy, String::from_utf8_lossy(target).into_owned()));
    }

    fn create(&self, i: usize) -> io::Result<File> {
        let p = &self.paths[i];
        if self.replace && p.symlink_metadata().is_ok() {
            std::fs::remove_file(p)?;
        }
        File::create_new(p)
    }

    fn close(&self, i: usize, f: &File) {
        if self.foreign {
            zone::mark(&self.paths[i]);
        }
        let (_, time, mode) = &self.entries[i];
        if let Some(t) = time {
            let _ = f.set_modified(*t);
        }
        #[cfg(unix)]
        if mode & 0o777 != 0 {
            let _ = f.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(mode & 0o777));
        }
        #[cfg(not(unix))]
        let _ = mode;
        self.progress.files_done.fetch_add(1, Relaxed);
    }

    /// A full disk concerns everything, anything else only this file.
    fn trouble(&self, i: usize, e: io::Error) {
        if matches!(e.kind(), io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded) {
            self.broken.lock().unwrap().get_or_insert_with(|| Error::from(e).context(format!("Cannot write {}", show(&self.paths[i]))));
            self.progress.stop();
        } else {
            self.fail(i, format!("Cannot write it: {e}"));
        }
    }

    /// One of the threads that write small files
    fn write(&self, queue: &Mutex<Receiver<(usize, Vec<u8>)>>) {
        loop {
            let got = queue.lock().unwrap().recv();
            let Ok((i, data)) = got else { return };
            let r = self.create(i).and_then(|mut f| {
                f.write_all(&data)?;
                self.close(i, &f);
                Ok(())
            });
            if let Err(e) = r {
                self.trouble(i, e);
            }
        }
    }

    /// Copies and links, when all files are there
    fn finish_links(&self) {
        let key = |s: &str| names::key(&names::safe(s));
        let by_name: HashMap<String, usize> = self.entries.iter().enumerate().map(|(i, e)| (key(&e.0), i)).collect();
        for (i, copy, target) in std::mem::take(&mut *self.links.lock().unwrap()) {
            let to = &self.paths[i];
            let r = if self.dry {
                Ok(())
            } else if copy {
                match by_name.get(&key(&target)).map(|&k| &self.paths[k]).filter(|p| *p != to && p.is_file()) {
                    Some(from) => {
                        if self.replace && to.symlink_metadata().is_ok() {
                            let _ = std::fs::remove_file(to);
                        }
                        std::fs::copy(from, to).map(drop)
                    }
                    None => Err(io::Error::other(format!("it is a copy of {target:?}, which was not unpacked"))),
                }
            } else {
                self.point(i, &target)
            };
            match r {
                Ok(()) => drop(self.progress.files_done.fetch_add(1, Relaxed)),
                Err(e) => self.fail(i, e.to_string()),
            }
        }
    }

    fn point(&self, i: usize, target: &str) -> io::Result<()> {
        #[cfg(unix)]
        if names::link_stays_inside(&names::safe(&self.entries[i].0), target) {
            if self.replace && self.paths[i].symlink_metadata().is_ok() {
                std::fs::remove_file(&self.paths[i])?;
            }
            return std::os::unix::fs::symlink(target, &self.paths[i]);
        }
        self.create(i)?.write_all(target.as_bytes())
    }
}

/// Takes the bytes of one file. `flush` comes when they are complete and checked, without it the
/// file is thrown away.
struct Sink {
    crew: Arc<Crew>,
    i: usize,
    waiting: Vec<u8>,
    file: Option<File>,
    n: u64,
    good: bool,
    /// It could not be written. The others still can, so the decoder goes on.
    lost: bool,
}

impl Write for Sink {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let c = &self.crew;
        if c.progress.stopped() {
            return Err(io::Error::other(Stopped));
        }
        if !c.dry && !self.lost {
            let r = self.keep(b);
            if let Err(e) = r {
                self.lost = true;
                self.crew.trouble(self.i, e);
            }
        }
        let c = &self.crew;
        let n = b.len() as u64;
        c.progress.done.fetch_add(n, Relaxed);
        if !c.dry {
            c.progress.wrote(n);
        }
        let at = c.at[self.i] + self.n;
        c.progress.mark(at, at + n);
        self.n += n;
        Ok(b.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if std::mem::replace(&mut self.good, true) {
            return Ok(());
        }
        let c = &self.crew;
        if self.lost {
            self.good = self.file.is_none();
        } else if c.dry {
            c.progress.files_done.fetch_add(1, Relaxed);
        } else if let Some(f) = &self.file {
            c.close(self.i, f);
        } else {
            let queue = c.queue.lock().unwrap().clone();
            let _ = queue.expect("it is there until the end").send((self.i, std::mem::take(&mut self.waiting)));
        }
        Ok(())
    }
}

impl Sink {
    fn keep(&mut self, b: &[u8]) -> io::Result<()> {
        if self.file.is_none() && self.waiting.len() + b.len() > SMALL {
            let f = self.file.insert(self.crew.create(self.i)?);
            f.write_all(&std::mem::take(&mut self.waiting))?;
        }
        match &mut self.file {
            Some(f) => f.write_all(b),
            None => {
                self.waiting.extend_from_slice(b);
                Ok(())
            }
        }
    }
}

impl Drop for Sink {
    fn drop(&mut self) {
        if !self.good && self.file.take().is_some() {
            let _ = std::fs::remove_file(&self.crew.paths[self.i]);
        }
    }
}

// The jobs

enum Source {
    Rar(Box<Rar>),
    SevenZip(Box<sz::Archive>),
}

struct Ready {
    source: Source,
    entries: Vec<Entry>,
    size: u64,
}

fn threads(o: &Options) -> usize {
    o.threads.unwrap_or_else(|| std::thread::available_parallelism().map_or(4, |n| n.get())).max(1)
}

fn ready(p: &Path, f: Format, password: Option<&str>) -> Result<Ready> {
    if f == Format::Rar {
        let r = Rar::open(p, password)?;
        return Ok(Ready { entries: r.entries.clone(), size: r.size, source: Source::Rar(Box::new(r)) });
    }
    let a = seven_open(p, password)?;
    Ok(Ready { entries: seven_entries(&a), size: std::fs::metadata(p)?.len(), source: Source::SevenZip(Box::new(a)) })
}

fn plan(r: &Ready, o: &Options) -> Result<Plan> {
    ensure!(!o.free, "Only zip and RAR files can be freed while unpacking. Nothing was changed");
    let target = full(&o.target)?;
    ensure!(!target.exists() || target.is_dir(), "{} is a file, not a folder", show(&target));
    let have = disk::free_space(existing(&target)).context("Cannot ask for the free space")?;
    let wanted = o.wanted(r.entries.len());
    let mut p = Plan { files: 0, size: 0, archive: r.size, room: 0, need: 0, have, resumed: false };
    for (e, _) in r.entries.iter().zip(wanted).filter(|(e, w)| *w && e.kind != Kind::Folder) {
        p.files += 1;
        p.size = p.size.saturating_add(e.size);
        p.need = p.need.saturating_add(on_disk(e.size));
    }
    Ok(p)
}

/// Notes and names belong to the first part of a split archive.
pub(crate) fn first(p: &Path, f: Format) -> PathBuf {
    if f == Format::Rar { rars::volume_name::find_first(p).unwrap_or_else(|| p.to_path_buf()) } else { p.to_path_buf() }
}

fn whole(archive: &Path, o: &Options) -> Result<()> {
    let begun = crate::unpack::begun(archive) && !o.free;
    ensure!(!begun, "This archive is already partly freed. Go on with freeing, the rest of the files is only complete that way");
    Ok(())
}

pub(crate) fn check(p: &Path, f: Format, o: &Options) -> Result<Plan> {
    let p = &first(p, f);
    let r = ready(p, f, o.password.as_deref())?;
    match &r.source {
        Source::Rar(rar) if o.free => melt::prepare(p, rar, o).map(|p| p.plan),
        _ => {
            whole(p, o)?;
            plan(&r, o)
        }
    }
}

pub(crate) fn run(archive: &Path, f: Format, o: &Options, progress: &Progress) -> Result<Report> {
    let archive = &first(archive, f);
    let mut r = ready(archive, f, o.password.as_deref())?;
    if o.free {
        r = match r.source {
            Source::Rar(rar) => return melt::run(archive, *rar, o, progress),
            source => Ready { source, ..r },
        };
    }
    whole(archive, o)?;
    let plan = plan(&r, o)?;
    if plan.need > plan.have {
        bail!("Not enough space: {} are needed, {} are free. Nothing was changed", text::size(plan.need), text::size(plan.have));
    }
    let target = full(&o.target)?;
    let wanted = o.wanted(r.entries.len());
    let mut notes = Vec::new();
    let paths: Vec<PathBuf> = places(&r.entries, &o.base, &mut notes).iter().map(|p| target.join(p.iter().collect::<PathBuf>())).collect();
    let files = || r.entries.iter().zip(&paths).zip(&wanted).filter(|((e, _), w)| **w && e.kind != Kind::Folder).map(|((_, p), _)| p);
    ensure!(!files().any(|p| p == archive), "The archive has a file with its own name in it. Choose another folder");
    if !o.overwrite && target.exists() {
        let there: Vec<&PathBuf> = files().filter(|p| p.symlink_metadata().is_ok()).collect();
        if let Some(first) = there.first() {
            bail!("{} would be replaced, the first is {}. Choose another folder, or allow it", text::files(there.len() as u64), show(first));
        }
    }
    if r.entries.iter().zip(&wanted).any(|(e, w)| *w && e.encrypted) && o.password.is_none() {
        return Err(Locked { wrong: false }.into());
    }
    let folders = || r.entries.iter().zip(&paths).zip(&wanted).filter(|((e, _), w)| **w && e.kind == Kind::Folder).map(|((e, p), _)| (e, p));
    let need: HashSet<&Path> = files().filter_map(|p| p.parent()).chain(folders().map(|(_, p)| p.as_path())).chain([target.as_path()]).collect();
    for f in need {
        std::fs::create_dir_all(f).with_context(|| format!("Cannot make the folder {}", show(f)))?;
    }
    let mut report = work(archive, &r, o, &wanted, paths.clone(), zone::marked(archive), false, &plan, progress)?;
    for (e, p) in folders().collect::<Vec<_>>().into_iter().rev() {
        if let (Some(t), Ok(f)) = (e.modified, open_to_change(p)) {
            let _ = f.set_modified(t);
        }
    }
    notes.append(&mut report.notes);
    report.notes = notes;
    Ok(report)
}

fn work(
    archive: &Path,
    r: &Ready,
    o: &Options,
    wanted: &[bool],
    paths: Vec<PathBuf>,
    foreign: bool,
    dry: bool,
    plan: &Plan,
    progress: &Progress,
) -> Result<Report> {
    progress.total.store(plan.size, Relaxed);
    progress.files_total.store(plan.files, Relaxed);
    progress.span(plan.size.max(1));
    let mut sum = 0;
    let at = r
        .entries
        .iter()
        .zip(wanted)
        .map(|(e, w)| {
            let at = sum;
            sum += if *w { e.size } else { 0 };
            at
        })
        .collect();
    let (give, take) = sync_channel(QUEUE);
    let crew = Arc::new(Crew {
        progress: progress.clone(),
        paths,
        entries: r.entries.iter().map(|e| (e.name.clone(), e.modified, e.mode)).collect(),
        at,
        replace: o.overwrite,
        foreign,
        dry,
        queue: Mutex::new(Some(give)),
        failed: Mutex::default(),
        broken: Mutex::default(),
        links: Mutex::default(),
    });
    let take = Mutex::new(take);
    let result = std::thread::scope(|s| {
        if !dry {
            for _ in 0..threads(o).clamp(2, 8) {
                s.spawn(|| crew.write(&take));
            }
        }
        // The queue has to end also if a decoder panics, or the others would wait forever.
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match &r.source {
            Source::Rar(r) => unpack_rar(r, o, wanted, &crew),
            Source::SevenZip(a) => unpack_seven(archive, a, o, wanted, &crew),
        }));
        crew.queue.lock().unwrap().take();
        r.unwrap_or_else(|_| Err(Error::msg("The decoder failed. The archive is probably damaged")))
    });
    if let Some(e) = crew.broken.lock().unwrap().take() {
        return Err(e);
    }
    if progress.stopped() && !result.as_ref().is_err_and(|e| e.is::<Locked>()) {
        return Err(Stopped.into());
    }
    result?;
    let pointers = crew.links.lock().unwrap().iter().filter(|l| !l.1).count() as u64;
    crew.finish_links();
    let mut failed = std::mem::take(&mut *crew.failed.lock().unwrap());
    failed.sort();
    let mut report = Report { files: progress.files_done.load(Relaxed), size: progress.done.load(Relaxed), ..Report::default() };
    report.failed = failed.into_iter().map(|(i, why)| (r.entries[i].name.clone(), why)).collect();
    report.peak = progress.peak.load(Relaxed).max(0) as u64;
    if pointers > 0 && cfg!(windows) && !dry {
        report.notes.push(format!("{} in the archive are symbolic links. They became text files that name their target", text::files(pointers)));
    }
    Ok(report)
}

pub(crate) fn test(archive: &Path, f: Format, password: Option<&str>, progress: &Progress) -> Result<Vec<(String, String)>> {
    let r = ready(archive, f, password)?;
    let o = Options { password: password.map(str::to_string), ..Options::default() };
    if password.is_none() && r.entries.iter().any(|e| e.encrypted) {
        return Err(Locked { wrong: false }.into());
    }
    let mut p = Plan { files: 0, size: 0, archive: r.size, room: 0, need: 0, have: 0, resumed: false };
    for e in r.entries.iter().filter(|e| e.kind != Kind::Folder) {
        p.files += 1;
        p.size = p.size.saturating_add(e.size);
    }
    let paths = vec![PathBuf::new(); r.entries.len()];
    Ok(work(archive, &r, &o, &vec![true; r.entries.len()], paths, false, true, &p, progress)?.failed)
}

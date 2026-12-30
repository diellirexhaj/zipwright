//! Reads the list of a zip file, and writes its parts.

use crate::disk::{read_at, read_exact_at};
use crate::names;
use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Datelike, Local, NaiveDate, TimeZone, Timelike};
use std::fs::File;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The extra field with the pieces of a large file. Other programs skip it.
///
/// `[version = 1: u8] [size of a piece: u32]`, then for each piece `[compressed size: u32] [CRC-32: u32]`.
/// Only in the central directory. Every piece is a run of deflate blocks that ends on a whole byte
/// and needs nothing from the pieces before it. After the last one comes an empty last block (03 00).
pub const PIECES_ID: u16 = 0x575a;
/// An extra field can have 65535 bytes, all of them together.
pub const MOST_PIECES: u64 = 8000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Method {
    Stored,
    Deflate,
    Deflate64,
    Zstd,
    Other(u16),
    Rar,
    SevenZip,
}

impl Method {
    fn from(n: u16) -> Self {
        match n {
            0 => Self::Stored,
            8 => Self::Deflate,
            9 => Self::Deflate64,
            20 | 93 => Self::Zstd,
            n => Self::Other(n),
        }
    }

    pub fn name(self) -> String {
        match self {
            Self::Stored => "Stored".into(),
            Self::Deflate => "Deflate".into(),
            Self::Deflate64 => "Deflate64".into(),
            Self::Zstd => "Zstandard".into(),
            Self::Rar => "RAR".into(),
            Self::SevenZip => "7z".into(),
            Self::Other(n) => match n {
                1 => "Shrink".into(),
                6 => "Implode".into(),
                12 => "BZip2".into(),
                14 => "LZMA".into(),
                95 => "XZ".into(),
                98 => "PPMd".into(),
                n => format!("method {n}"),
            },
        }
    }
}

/// How a password protects an entry of a zip file
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Lock {
    #[default]
    None,
    /// With the byte that shows whether the password is right
    Old(u8),
    /// 1 to 3, for 128 to 256 bits
    Aes(u8),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    File,
    Folder,
    Link,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Piece {
    /// Place in the compressed data of the entry
    pub at: u64,
    pub packed: u32,
    pub crc: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pieces {
    /// Before compression, the last one may be shorter
    pub size: u32,
    pub list: Vec<Piece>,
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub name: String,
    pub kind: Kind,
    pub method: Method,
    pub encrypted: bool,
    pub lock: Lock,
    pub crc: u32,
    pub packed: u64,
    pub size: u64,
    pub modified: Option<SystemTime>,
    /// Unix permissions, 0 if there are none
    pub mode: u32,
    /// Place of its own header
    pub header: u64,
    /// Where the next thing in the archive begins
    pub end: u64,
    pub pieces: Option<Pieces>,
}

pub struct Zip {
    pub size: u64,
    pub entries: Vec<Entry>,
    /// Checksum of the list, by which the archive is recognised
    pub list_crc: u32,
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

fn dos_time(date: u16, time: u16) -> Option<SystemTime> {
    let day = NaiveDate::from_ymd_opt(1980 + i32::from(date >> 9), u32::from(date >> 5 & 15), u32::from(date & 31))?;
    let t = day.and_hms_opt(u32::from(time >> 11), u32::from(time >> 5 & 63), u32::from(time & 31) * 2)?;
    Some(Local.from_local_datetime(&t).earliest()?.into())
}

/// Date and time as DOS had them
pub fn to_dos(t: SystemTime) -> (u16, u16) {
    let t: DateTime<Local> = t.into();
    if t.year() < 1980 {
        return (1 << 5 | 1, 0);
    }
    if t.year() > 2107 {
        return (127 << 9 | 12 << 5 | 31, 23 << 11 | 59 << 5 | 29);
    }
    let date = (t.year() as u16 - 1980) << 9 | (t.month() as u16) << 5 | t.day() as u16;
    (date, (t.hour() as u16) << 11 | (t.minute() as u16) << 5 | (t.second() as u16 / 2))
}

fn unix_time(s: i64) -> Option<SystemTime> {
    if s >= 0 { UNIX_EPOCH.checked_add(Duration::from_secs(s as u64)) } else { UNIX_EPOCH.checked_sub(Duration::from_secs(s.unsigned_abs())) }
}

fn pieces(b: &[u8], size: u64, packed: u64) -> Option<Pieces> {
    if b.len() < 5 || b[0] != 1 || !(b.len() - 5).is_multiple_of(8) {
        return None;
    }
    let each = u32_at(b, 1);
    if !(1 << 16..=1 << 26).contains(&each) || size.div_ceil(each.into()) != ((b.len() - 5) / 8) as u64 {
        return None;
    }
    let mut at = 0;
    let list = b[5..]
        .as_chunks::<8>()
        .0
        .iter()
        .map(|c| {
            let p = Piece { at, packed: u32_at(c, 0), crc: u32_at(c, 4) };
            at += u64::from(p.packed);
            p
        })
        .collect();
    // A piece that does not shrink is stored, so none is much larger than what is in it.
    let sound = |l: &Vec<Piece>| l.iter().all(|p| p.packed <= each + each / 8 + 1024);
    (at + 2 == packed).then_some(list).filter(sound).map(|list| Pieces { size: each, list })
}

impl Zip {
    pub fn read(f: &File) -> Result<Self> {
        let size = f.metadata()?.len();
        let tail_at = size.saturating_sub(22 + 65535);
        let mut tail = vec![0; (size - tail_at) as usize];
        read_exact_at(f, &mut tail, tail_at)?;
        let end = (0..tail.len().saturating_sub(21))
            .rev()
            .find(|&i| tail[i..].starts_with(b"PK\x05\x06") && i + 22 + u16_at(&tail, i + 20) as usize <= tail.len())
            .context("This is not a zip file, or its end is missing. A download that stopped too early looks like this")?;
        let e = &tail[end..];
        let end_at = tail_at + end as u64;
        ensure!(matches!(u16_at(e, 4), 0 | 0xffff) && matches!(u16_at(e, 6), 0 | 0xffff), "This is one part of a split zip file. Zipwright cannot read those");
        let (mut n, mut list_size, mut list_at, mut list_end) = (u64::from(u16_at(e, 10)), u64::from(u32_at(e, 12)), u64::from(u32_at(e, 16)), end_at);
        if end_at >= 20 && (n == 0xffff || list_size == 0xffff_ffff || list_at == 0xffff_ffff) {
            let mut l = [0; 20];
            read_exact_at(f, &mut l, end_at - 20)?;
            if l.starts_with(b"PK\x06\x07") {
                let mut r = [0; 56];
                // With something in front of the archive the place is wrong, then it is right before.
                let mut at = u64_at(&l, 8);
                if at.checked_add(56).is_none_or(|e| e > size) || read_exact_at(f, &mut r, at).is_err() || !r.starts_with(b"PK\x06\x06") {
                    at = end_at.saturating_sub(76);
                    read_exact_at(f, &mut r, at)?;
                }
                ensure!(r.starts_with(b"PK\x06\x06"), "The end of the zip file is damaged");
                (n, list_size, list_at, list_end) = (u64_at(&r, 32), u64_at(&r, 40), u64_at(&r, 48), at);
            }
        }
        ensure!(list_size <= list_end && list_size <= 2 << 30, "The end of the zip file is damaged");
        // Whatever is in front of the archive, like the program of one that unpacks itself, moves all places.
        let real_at = list_end - list_size;
        ensure!(list_at <= real_at, "The end of the zip file is damaged");
        let shift = real_at - list_at;
        let mut list = vec![0; list_size as usize];
        read_exact_at(f, &mut list, real_at)?;
        let mut entries = Vec::new();
        let mut b = &list[..];
        while b.len() >= 46 && b.starts_with(b"PK\x01\x02") {
            let (nl, xl, cl) = (u16_at(b, 28) as usize, u16_at(b, 30) as usize, u16_at(b, 32) as usize);
            ensure!(b.len() >= 46 + nl + xl + cl, "The list of the zip file is damaged");
            entries.push(entry(b, &b[46..46 + nl], &b[46 + nl..46 + nl + xl], shift)?);
            b = &b[46 + nl + xl + cl..];
        }
        // The number has only 16 bits in small archives, some programs let it run over.
        ensure!(entries.len() as u64 == n || entries.len() as u64 & 0xffff == n, "The list of the zip file is damaged: {} entries, not {n}", entries.len());
        // Every entry ends where the next one begins. Two that share their data would be a trick.
        let mut order: Vec<usize> = (0..entries.len()).collect();
        order.sort_by_key(|&i| entries[i].header);
        let mut next = real_at;
        for &i in order.iter().rev() {
            let e = &mut entries[i];
            let least = e.packed.checked_add(30).and_then(|x| x.checked_add(e.header));
            ensure!(least.is_some_and(|x| x <= next), "The zip file is damaged: {:?} overlaps with something else", e.name);
            e.end = next;
            next = e.header;
        }
        Ok(Self { size, entries, list_crc: crc32fast::hash(&list) })
    }

    /// Where the data of an entry begins
    pub fn data_at(f: &File, e: &Entry) -> Result<u64> {
        let mut h = [0; 30];
        read_exact_at(f, &mut h, e.header)?;
        if h == [0; 30] {
            bail!("this part of the archive was already freed");
        }
        ensure!(h.starts_with(b"PK\x03\x04"), "the archive is damaged at this place");
        let at = e.header + 30 + u64::from(u16_at(&h, 26)) + u64::from(u16_at(&h, 28));
        ensure!(at + e.packed <= e.end, "the archive is damaged at this place");
        Ok(at)
    }

    /// Whether a file looks like a zip, by its first bytes
    pub fn looks_like(f: &File) -> bool {
        let mut b = [0; 4];
        read_at(f, &mut b, 0).is_ok_and(|n| n == 4) && (b == *b"PK\x03\x04" || b == *b"PK\x05\x06")
    }
}

fn entry(b: &[u8], raw: &[u8], mut extra: &[u8], shift: u64) -> Result<Entry> {
    let flags = u16_at(b, 8);
    let mut method = Method::from(u16_at(b, 10));
    let mut modified = dos_time(u16_at(b, 14), u16_at(b, 12));
    let (mut packed, mut size, mut header) = (u64::from(u32_at(b, 20)), u64::from(u32_at(b, 24)), u64::from(u32_at(b, 42)));
    let mut name = names::decode(raw, flags & 0x800 != 0);
    let mut index = None;
    // With a checksum that comes only after the data, the time is used instead.
    let check = if flags & 8 != 0 { b[13] } else { b[19] };
    let mut lock = if flags & 1 != 0 { Lock::Old(check) } else { Lock::None };
    while extra.len() >= 4 {
        let (id, n) = (u16_at(extra, 0), u16_at(extra, 2) as usize);
        if extra.len() < 4 + n {
            break;
        }
        let x = &extra[4..4 + n];
        match id {
            1 => {
                let mut x = x;
                for v in [&mut size, &mut packed, &mut header] {
                    if *v == 0xffff_ffff && x.len() >= 8 {
                        *v = u64_at(x, 0);
                        x = &x[8..];
                    }
                }
            }
            0x5455 if n >= 5 && x[0] & 1 != 0 => modified = unix_time(u32_at(x, 1).cast_signed().into()).or(modified),
            // The name in Unicode, if it still belongs to the other one
            0x7075 if n > 5 && x[0] == 1 && u32_at(x, 1) == crc32fast::hash(raw) => {
                if let Ok(s) = std::str::from_utf8(&x[5..]) {
                    name = s.to_string();
                }
            }
            0x9901 if n >= 7 && method == Method::Other(99) && (1..=3).contains(&x[4]) => {
                method = Method::from(u16_at(x, 5));
                lock = Lock::Aes(x[4]);
            }
            PIECES_ID => index = Some(x),
            _ => {}
        }
        extra = &extra[4 + n..];
    }
    let (system, attributes) = (b[5], u32_at(b, 38));
    let mode = if matches!(system, 3 | 19) { attributes >> 16 } else { 0 };
    let kind = if mode & 0o170000 == 0o120000 {
        Kind::Link
    } else if name.ends_with(['/', '\\']) || mode & 0o170000 == 0o040000 || (system == 0 && attributes & 0x10 != 0 && size == 0) {
        Kind::Folder
    } else {
        Kind::File
    };
    let pieces = index.filter(|_| method == Method::Deflate && flags & 1 == 0).and_then(|x| pieces(x, size, packed));
    let header = header.checked_add(shift).context("The list of the zip file is damaged")?;
    Ok(Entry { name, kind, method, encrypted: flags & 1 != 0, lock, crc: u32_at(b, 16), packed, size, modified, mode: mode & 0o7777, header, end: 0, pieces })
}

/// What the packer knows about a file that it wrote
pub struct Written {
    pub name: String,
    pub folder: bool,
    pub link: bool,
    pub deflate: bool,
    pub crc: u32,
    pub packed: u64,
    pub size: u64,
    pub modified: SystemTime,
    pub mode: Option<u32>,
    pub header: u64,
    pub pieces: Option<Pieces>,
}

/// From this size on, the header has long numbers. Compressed data can be a little larger than the file.
const LONG: u64 = 0xff00_0000;

impl Written {
    fn long(&self) -> bool {
        self.size >= LONG || self.packed >= LONG
    }

    fn time(&self) -> Option<[u8; 9]> {
        let s = match self.modified.duration_since(UNIX_EPOCH) {
            Ok(d) => i32::try_from(d.as_secs()).ok()?,
            Err(e) => i32::try_from(e.duration().as_secs()).ok()?.checked_neg()?,
        };
        let mut x = [0x55, 0x54, 5, 0, 1, 0, 0, 0, 0];
        x[5..].copy_from_slice(&s.to_le_bytes());
        Some(x)
    }

    /// The part that both headers have, from "version needed" to the length of the name
    fn common(&self, long: bool) -> Vec<u8> {
        let (date, time) = to_dos(self.modified);
        let mut b = Vec::with_capacity(28);
        b.extend((if long { 45u16 } else { 20 }).to_le_bytes());
        b.extend(0x800u16.to_le_bytes());
        b.extend((if self.deflate { 8u16 } else { 0 }).to_le_bytes());
        b.extend(time.to_le_bytes());
        b.extend(date.to_le_bytes());
        b.extend(self.crc.to_le_bytes());
        let short = |v: u64| if long { u32::MAX } else { v as u32 }.to_le_bytes();
        b.extend(short(self.packed));
        b.extend(short(self.size));
        b.extend((self.name.len() as u16).to_le_bytes());
        b
    }

    /// The header in front of the data. Its length does not depend on checksum and packed size.
    pub fn local(&self) -> Vec<u8> {
        let long = self.size >= LONG;
        let mut x = Vec::new();
        if long {
            x.extend([1, 0, 16, 0]);
            x.extend(self.size.to_le_bytes());
            x.extend(self.packed.to_le_bytes());
        }
        x.extend(self.time().iter().flatten());
        let mut b = b"PK\x03\x04".to_vec();
        b.extend(self.common(long));
        b.extend((x.len() as u16).to_le_bytes());
        b.extend(self.name.as_bytes());
        b.extend(x);
        b
    }

    pub fn central(&self, out: &mut Vec<u8>) {
        let far = self.header >= u32::MAX.into();
        let long = self.long();
        let mut x = Vec::new();
        if long || far {
            x.extend([1, 0, if long { 16 } else { 0 } + if far { 8 } else { 0 }, 0]);
            if long {
                x.extend(self.size.to_le_bytes());
                x.extend(self.packed.to_le_bytes());
            }
            if far {
                x.extend(self.header.to_le_bytes());
            }
        }
        x.extend(self.time().iter().flatten());
        if let Some(p) = &self.pieces {
            x.extend(PIECES_ID.to_le_bytes());
            x.extend((5 + 8 * p.list.len() as u16).to_le_bytes());
            x.push(1);
            x.extend(p.size.to_le_bytes());
            for i in &p.list {
                x.extend(i.packed.to_le_bytes());
                x.extend(i.crc.to_le_bytes());
            }
        }
        let kind = if self.folder {
            0o040000
        } else if self.link {
            0o120000
        } else {
            0o100000
        };
        let dos = if self.folder { 0x10 } else { 0 };
        out.extend(b"PK\x01\x02");
        // Made by version 4.5 on Unix if there are permissions, else on DOS and Windows
        out.extend([45, if self.mode.is_some() { 3 } else { 0 }]);
        let mut c = self.common(long);
        if far {
            c[0] = 45;
        }
        out.extend(c);
        out.extend((x.len() as u16).to_le_bytes());
        out.extend([0; 6]);
        out.extend((self.mode.map_or(0, |m| (kind | m & 0o7777) << 16) | dos).to_le_bytes());
        out.extend((if far { u32::MAX } else { self.header as u32 }).to_le_bytes());
        out.extend(self.name.as_bytes());
        out.extend(x);
    }
}

/// The end of an archive whose list begins at `at`
pub fn ending(n: u64, list_size: u64, at: u64) -> Vec<u8> {
    let mut b = Vec::new();
    if n >= 0xffff || list_size >= 0xffff_ffff || at >= 0xffff_ffff {
        b.extend(b"PK\x06\x06");
        b.extend(44u64.to_le_bytes());
        b.extend([45, 0, 45, 0]);
        b.extend([0; 8]);
        for v in [n, n, list_size, at] {
            b.extend(v.to_le_bytes());
        }
        b.extend(b"PK\x06\x07");
        b.extend([0; 4]);
        b.extend((at + list_size).to_le_bytes());
        b.extend(1u32.to_le_bytes());
    }
    b.extend(b"PK\x05\x06");
    b.extend([0; 4]);
    let few = n.min(0xffff) as u16;
    b.extend(few.to_le_bytes());
    b.extend(few.to_le_bytes());
    b.extend((list_size.min(0xffff_ffff) as u32).to_le_bytes());
    b.extend((at.min(0xffff_ffff) as u32).to_le_bytes());
    b.extend([0; 2]);
    b
}

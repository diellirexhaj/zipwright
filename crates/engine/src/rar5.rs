//! Unpacks RAR 5 data block by block. Between two blocks everything it knows can be written down and
//! read again, which the decoder of `rars` cannot do. So a huge file can go on after a cut.
//!
//! The format is described in the documentation of `rars` and in its code (Apache-2.0).

use anyhow::{Context, Result, bail, ensure};
use std::collections::VecDeque;
use std::io::Read;

const MAIN: usize = 306;
const ALIGN: usize = 16;
const LENGTHS: usize = 44;
/// The longest match with everything that is added to it
const LONGEST: usize = 4200;
/// Nothing longer than this is ever changed by a filter.
const FILTER: usize = 4 << 20;
/// Room behind a block, so that the bits can be read without looking at the end each time
const PAD: usize = 64;
const QUICK: u32 = 11;

const DAMAGED: &str = "its data in the archive is damaged";

/// Bits from the highest to the lowest
struct Bits<'a> {
    b: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    /// The next bits at the top, at least 57 of them
    #[inline(always)]
    fn peek(&self) -> u64 {
        let k = self.at >> 3;
        match self.b.get(k..k + 8) {
            Some(b) => u64::from_be_bytes(b.try_into().unwrap()) << (self.at & 7),
            None => 0,
        }
    }

    #[inline(always)]
    fn take(&mut self, n: u32) -> u64 {
        let v = if n == 0 { 0 } else { self.peek() >> (64 - n) };
        self.at += n as usize;
        v
    }
}

/// A canonical Huffman code
#[derive(Clone, Default)]
struct Code {
    /// Symbol and length for the first bits, length 0 for a longer code
    quick: Vec<u16>,
    /// For each length the first code behind it, at the top of 16 bits
    limit: [u32; 16],
    first: [u32; 16],
    symbols: Vec<u16>,
}

impl Code {
    fn new(lengths: &[u8]) -> Self {
        let mut count = [0u32; 16];
        lengths.iter().filter(|l| **l > 0).for_each(|l| count[*l as usize] += 1);
        let mut c = Self { quick: vec![0; 1 << QUICK], ..Self::default() };
        let mut place = [0u32; 16];
        let mut code = 0u32;
        let mut sum = 0;
        for l in 1..16 {
            place[l] = sum;
            // Symbol = first + code, whatever wraps around on the way
            c.first[l] = sum.wrapping_sub(code);
            sum += count[l];
            code += count[l];
            c.limit[l] = code << (16 - l);
            code <<= 1;
        }
        c.symbols = vec![0; sum as usize];
        for (s, &l) in lengths.iter().enumerate().filter(|(_, l)| **l > 0) {
            let l = l as usize;
            c.symbols[place[l] as usize] = s as u16;
            let code = place[l].wrapping_sub(c.first[l]);
            place[l] += 1;
            if l as u32 <= QUICK {
                let from = (code as usize) << (QUICK as usize - l);
                let to = from + (1 << (QUICK as usize - l));
                if let Some(q) = c.quick.get_mut(from..to) {
                    q.fill((s as u16) << 4 | l as u16);
                }
            }
        }
        c
    }

    #[inline(always)]
    fn read(&self, b: &mut Bits) -> Option<usize> {
        let top = b.peek();
        let q = self.quick[(top >> (64 - QUICK)) as usize];
        if q & 15 != 0 {
            b.at += (q & 15) as usize;
            return Some((q >> 4) as usize);
        }
        let code = (top >> 48) as u32;
        let l = (QUICK as usize + 1..16).find(|&l| code < self.limit[l])?;
        b.at += l;
        self.symbols.get(self.first[l].wrapping_add(code >> (16 - l)) as usize).map(|s| *s as usize)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Filter {
    /// Place in the file
    from: u64,
    len: u32,
    kind: u8,
    channels: u8,
}

#[derive(Clone, Default)]
struct Tables {
    lengths: Vec<u8>,
    main: Code,
    distance: Code,
    align: Code,
    length: Code,
}

impl Tables {
    fn new(lengths: Vec<u8>) -> Self {
        let d = lengths.len() - LENGTHS - ALIGN;
        Self {
            main: Code::new(&lengths[..MAIN]),
            distance: Code::new(&lengths[MAIN..d]),
            align: Code::new(&lengths[d..d + ALIGN]),
            length: Code::new(&lengths[d + ALIGN..]),
            lengths,
        }
    }

    fn read(b: &mut Bits, distances: usize) -> Option<Self> {
        let mut levels = [0u8; 20];
        let mut i = 0;
        while i < 20 {
            let n = b.take(4) as u8;
            if n < 15 {
                levels[i] = n;
                i += 1;
                continue;
            }
            match b.take(4) as usize {
                0 => {
                    levels[i] = 15;
                    i += 1;
                }
                n => i += n + 2,
            }
        }
        let code = Code::new(&levels);
        let all = MAIN + distances + ALIGN + LENGTHS;
        let mut l = Vec::with_capacity(all + 140);
        while l.len() < all {
            let (n, v) = match code.read(b)? {
                n @ 0..16 => (1, n as u8),
                16 => (3 + b.take(3) as usize, *l.last()?),
                17 => (11 + b.take(7) as usize, *l.last()?),
                18 => (3 + b.take(3) as usize, 0),
                _ => (11 + b.take(7) as usize, 0),
            };
            l.resize(l.len() + n, v);
        }
        l.truncate(all);
        Some(Self::new(l))
    }
}

fn length(slot: usize, b: &mut Bits) -> usize {
    if slot < 8 {
        return slot + 2;
    }
    let n = (slot >> 2) - 1;
    (((4 | (slot & 3)) << n) | b.take(n as u32) as usize) + 2
}

/// The end of a file, or the place between two blocks
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step {
    Between,
    End,
}

#[derive(Default)]
pub struct Decoder {
    distances: usize,
    dictionary: usize,
    /// The last bytes before the filters, and behind them what is new
    buf: Vec<u8>,
    pos: usize,
    /// Everything before it was given out
    given: usize,
    /// Bytes of the file before `buf[0]`, below 0 if an earlier file begins in there
    shift: i64,
    size: u64,
    reps: [u64; 4],
    last: usize,
    tables: Tables,
    filters: VecDeque<Filter>,
    block: Vec<u8>,
    /// Bytes of packed data that were read since the file began
    pub used: u64,
}

impl Decoder {
    /// Before the first block of a file. `solid` goes on with what the files before it left.
    pub fn begin(&mut self, version: u8, dictionary: usize, solid: bool, size: u64) -> Result<()> {
        ensure!(version <= 1, "it is packed with a method that is not known");
        let distances = if version == 0 { 64 } else { 80 };
        if !solid || self.distances != distances {
            ensure!(!solid || self.pos == 0, DAMAGED);
            self.pos = 0;
            self.reps = [0; 4];
            self.last = 0;
            self.tables = Tables::default();
        }
        self.distances = distances;
        self.dictionary = dictionary.max(1 << 17);
        let room = self.dictionary + FILTER + LONGEST + (self.dictionary / 4).clamp(4 << 20, 64 << 20);
        if self.buf.len() < room {
            self.buf.resize(room, 0);
        }
        self.filters.clear();
        self.given = self.pos;
        self.shift = -(self.pos as i64);
        self.size = size;
        self.used = 0;
        Ok(())
    }

    fn at(&self) -> u64 {
        (self.pos as i64 + self.shift) as u64
    }

    /// Bytes of the file that were given out
    pub fn out(&self) -> u64 {
        (self.given as i64 + self.shift) as u64
    }

    /// One block
    pub fn step(&mut self, from: &mut impl Read, sink: &mut impl FnMut(&[u8]) -> Result<()>) -> Result<Step> {
        let mut h = [0; 5];
        from.read_exact(&mut h[..3]).context(DAMAGED)?;
        let n = (h[0] >> 3 & 3) as usize + 1;
        ensure!(n <= 3, DAMAGED);
        from.read_exact(&mut h[3..2 + n]).context(DAMAGED)?;
        ensure!(h[..2 + n].iter().fold(0x5a, |a, b| a ^ b) == 0, DAMAGED);
        let len = h[2..2 + n].iter().rev().fold(0, |a, b| a << 8 | *b as usize);
        let mut block = std::mem::take(&mut self.block);
        block.clear();
        block.resize(len + PAD, 0);
        from.read_exact(&mut block[..len]).context(DAMAGED)?;
        self.used += (2 + n + len) as u64;
        let end = (len * 8).saturating_sub(7 - (h[0] & 7) as usize);
        let mut bits = Bits { b: &block, at: 0 };
        let r = (|| {
            if h[0] & 0x80 != 0 {
                self.tables = Tables::read(&mut bits, self.distances).context(DAMAGED)?;
            }
            ensure!(!self.tables.lengths.is_empty() || bits.at >= end, DAMAGED);
            self.symbols(&mut bits, end, sink)
        })();
        self.block = block;
        r?;
        self.give(sink)?;
        if h[0] & 0x40 == 0 {
            return Ok(Step::Between);
        }
        ensure!(self.out() == self.size && self.filters.is_empty(), DAMAGED);
        Ok(Step::End)
    }

    fn symbols(&mut self, b: &mut Bits, end: usize, sink: &mut impl FnMut(&[u8]) -> Result<()>) -> Result<()> {
        while b.at < end {
            if self.pos + LONGEST > self.buf.len() {
                self.give(sink)?;
                self.slide()?;
            }
            // Until the next look at the room, only the bits have to be watched.
            let safe = self.buf.len() - LONGEST;
            while b.at < end && self.pos <= safe {
                let s = self.tables.main.read(b).context(DAMAGED)?;
                if s < 256 {
                    self.buf[self.pos] = s as u8;
                    self.pos += 1;
                    continue;
                }
                let (len, d) = match s {
                    262.. => {
                        let mut len = length(s - 262, b);
                        let slot = self.tables.distance.read(b).context(DAMAGED)?;
                        let d = if slot < 4 {
                            slot as u64 + 1
                        } else {
                            let n = (slot as u32 - 2) >> 1;
                            let high = (2 | (slot as u64 & 1)) << n;
                            let low = if n >= 4 {
                                let v = b.take(n - 4) << 4;
                                v | self.tables.align.read(b).context(DAMAGED)? as u64
                            } else {
                                b.take(n)
                            };
                            (high | low) + 1
                        };
                        len += usize::from(d > 0x100) + usize::from(d > 0x2000) + usize::from(d > 0x40000);
                        self.reps = [d, self.reps[0], self.reps[1], self.reps[2]];
                        self.last = len;
                        (len, d)
                    }
                    258.. => {
                        let k = s - 258;
                        let d = self.reps[k];
                        self.reps.copy_within(..k, 1);
                        self.reps[0] = d;
                        let slot = self.tables.length.read(b).context(DAMAGED)?;
                        self.last = length(slot, b);
                        (self.last, d)
                    }
                    257 => {
                        if self.last == 0 {
                            continue;
                        }
                        (self.last, self.reps[0])
                    }
                    _ => {
                        self.filter(b)?;
                        continue;
                    }
                };
                self.copy(len, d)?;
            }
        }
        ensure!(b.at == end, DAMAGED);
        Ok(())
    }

    #[inline(always)]
    fn copy(&mut self, len: usize, d: u64) -> Result<()> {
        ensure!(d != 0 && d <= self.pos as u64 && d <= self.dictionary as u64, DAMAGED);
        let (d, to) = (d as usize, self.pos);
        let from = to - d;
        if d >= len {
            self.buf.copy_within(from..from + len, to);
        } else if d == 1 {
            let v = self.buf[from];
            self.buf[to..to + len].fill(v);
        } else {
            // The part that repeats gets longer with each round.
            let mut have = 0;
            while have < len {
                let n = (d + have).min(len - have);
                self.buf.copy_within(from..from + n, to + have);
                have += n;
            }
        }
        self.pos += len;
        Ok(())
    }

    fn filter(&mut self, b: &mut Bits) -> Result<()> {
        let mut number = || {
            let n = b.take(2) + 1;
            (0..n).fold(0, |v, k| v | b.take(8) << (8 * k))
        };
        let (from, len) = (number() + self.at(), number() as u32);
        let kind = b.take(3) as u8;
        ensure!(kind < 4 && len as usize <= FILTER, DAMAGED);
        let channels = if kind == 0 { b.take(5) as u8 + 1 } else { 0 };
        let before = self.filters.back().map_or(self.out(), |f| f.from + u64::from(f.len));
        ensure!(from >= before && self.filters.len() < 8192, "its data uses filters in a way that Zipwright cannot free");
        if len > 0 {
            self.filters.push_back(Filter { from, len, kind, channels });
        }
        Ok(())
    }

    /// Gives out everything that no filter still waits for.
    fn give(&mut self, sink: &mut impl FnMut(&[u8]) -> Result<()>) -> Result<()> {
        ensure!(self.at() <= self.size, DAMAGED);
        while self.given < self.pos {
            let Some(&f) = self.filters.front() else {
                sink(&self.buf[self.given..self.pos])?;
                self.given = self.pos;
                break;
            };
            let from = usize::try_from(f.from as i64 - self.shift).context(DAMAGED)?;
            let plain = from.min(self.pos);
            if self.given < plain {
                sink(&self.buf[self.given..plain])?;
                self.given = plain;
            }
            let end = from + f.len as usize;
            if end > self.pos {
                break;
            }
            sink(&f.apply(&self.buf[from..end]))?;
            self.given = end;
            self.filters.pop_front();
        }
        Ok(())
    }

    /// Makes room, but keeps the dictionary and what is not given out yet.
    fn slide(&mut self) -> Result<()> {
        let cut = self.given.min(self.pos.saturating_sub(self.dictionary));
        self.buf.copy_within(cut..self.pos, 0);
        self.pos -= cut;
        self.given -= cut;
        self.shift += cut as i64;
        ensure!(self.pos + LONGEST <= self.buf.len(), DAMAGED);
        Ok(())
    }

    /// Everything that is needed to go on after the last step
    pub fn save(&self) -> Vec<u8> {
        let cut = self.given.min(self.pos.saturating_sub(self.dictionary));
        let mut o = Vec::with_capacity(self.pos - cut + 1024);
        let mut n = |v: u64| o.extend_from_slice(&v.to_le_bytes());
        n(self.distances as u64);
        n(self.dictionary as u64);
        n((self.pos - cut) as u64);
        n((self.given - cut) as u64);
        n((self.shift + cut as i64).cast_unsigned());
        n(self.size);
        self.reps.iter().for_each(|r| n(*r));
        n(self.last as u64);
        n(self.used);
        n(self.tables.lengths.len() as u64);
        n(self.filters.len() as u64);
        for f in &self.filters {
            n(f.from);
            n(u64::from(f.len) | u64::from(f.kind) << 32 | u64::from(f.channels) << 40);
        }
        o.extend_from_slice(&self.tables.lengths);
        o.extend_from_slice(&self.buf[cut..self.pos]);
        o
    }

    /// Only for what `save` made. Whether it is still the same has to be checked before.
    pub fn load(b: &[u8]) -> Option<Self> {
        let (words, _) = b.as_chunks::<8>();
        let mut words = words.iter().map(|w| u64::from_le_bytes(*w));
        let mut n = || words.next();
        let mut d = Self {
            distances: n()? as usize,
            dictionary: n()? as usize,
            pos: n()? as usize,
            given: n()? as usize,
            shift: n()?.cast_signed(),
            size: n()?,
            ..Self::default()
        };
        for r in &mut d.reps {
            *r = n()?;
        }
        d.last = n()? as usize;
        d.used = n()?;
        let (lengths, filters) = (n()? as usize, n()? as usize);
        for _ in 0..filters {
            let (from, v) = (n()?, n()?);
            d.filters.push_back(Filter { from, len: v as u32, kind: (v >> 32) as u8, channels: (v >> 40) as u8 });
        }
        let rest = b.get((14 + 2 * filters) * 8..)?;
        if rest.len() != lengths.checked_add(d.pos)? || lengths > 0 && lengths != MAIN + d.distances + ALIGN + LENGTHS {
            return None;
        }
        if lengths > 0 {
            d.tables = Tables::new(rest[..lengths].to_vec());
        }
        d.buf = vec![0; (d.dictionary + FILTER + LONGEST + (d.dictionary / 4).clamp(4 << 20, 64 << 20)).max(d.pos + LONGEST)];
        d.buf[..d.pos].copy_from_slice(&rest[lengths..]);
        Some(d)
    }
}

impl Filter {
    fn apply(&self, d: &[u8]) -> Vec<u8> {
        if self.kind == 0 {
            let mut o = vec![0; d.len()];
            let mut from = d.iter();
            let n = self.channels as usize;
            for c in 0..n {
                let mut v = 0u8;
                for (o, b) in o.iter_mut().skip(c).step_by(n).zip(&mut from) {
                    v = v.wrapping_sub(*b);
                    *o = v;
                }
            }
            return o;
        }
        let mut o = d.to_vec();
        let start = self.from as u32;
        if self.kind == 3 {
            for (k, w) in o.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                if w[3] == 0xeb {
                    let v = u32::from_le_bytes([w[0], w[1], w[2], 0]).wrapping_sub(start.wrapping_add(4 * k as u32) / 4).to_le_bytes();
                    w[..3].copy_from_slice(&v[..3]);
                }
            }
            return o;
        }
        const SPAN: u32 = 1 << 24;
        let mut i = 0;
        while i + 4 < o.len() {
            let b = o[i];
            i += 1;
            if b != 0xe8 && !(b == 0xe9 && self.kind == 2) {
                continue;
            }
            let here = start.wrapping_add(i as u32) % SPAN;
            let v = u32::from_le_bytes(o[i..i + 4].try_into().unwrap());
            let new = if v >> 31 != 0 {
                (v.wrapping_add(here) >> 31 == 0).then(|| v.wrapping_add(SPAN))
            } else {
                (v.wrapping_sub(SPAN) >> 31 != 0).then(|| v.wrapping_sub(here))
            };
            if let Some(n) = new {
                o[i..i + 4].copy_from_slice(&n.to_le_bytes());
            }
            i += 4;
        }
        o
    }
}

/// Packed data that must not be there
pub fn nothing_left(left: u64) -> Result<()> {
    if left > 0 {
        bail!(DAMAGED);
    }
    Ok(())
}

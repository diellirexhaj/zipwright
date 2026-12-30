//! Zip files with a password: the old way of PKZIP and AES as WinZip does it.

use crate::disk::read_exact_at;
use crate::zip::{Entry, Lock, Zip};
use aes::cipher::{Array, BlockCipherEncrypt, KeyInit};
use anyhow::{Result, ensure};
use hmac::{Hmac, Mac};
use sha1::Sha1;
use std::fs::File;
use std::io::{self, Read};

/// The archive needs a password, or another one.
#[derive(Debug, Clone, Copy)]
pub struct Locked {
    pub wrong: bool,
}

impl std::fmt::Display for Locked {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(if self.wrong { "The password is wrong" } else { "This archive needs a password" })
    }
}

impl std::error::Error for Locked {}

const CRC: [u32; 256] = {
    let mut t = [0; 256];
    let mut i = 0;
    while i < 256 {
        let (mut c, mut k) = (i as u32, 0);
        while k < 8 {
            c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
};

struct Old([u32; 3]);

impl Old {
    fn new(password: &[u8]) -> Self {
        let mut k = Self([0x1234_5678, 0x2345_6789, 0x3456_7890]);
        password.iter().for_each(|&b| k.next(b));
        k
    }

    fn next(&mut self, b: u8) {
        let crc = |c: u32, b: u8| CRC[((c ^ u32::from(b)) & 255) as usize] ^ (c >> 8);
        let k = &mut self.0;
        k[0] = crc(k[0], b);
        k[1] = k[1].wrapping_add(k[0] & 255).wrapping_mul(134_775_813).wrapping_add(1);
        k[2] = crc(k[2], (k[1] >> 24) as u8);
    }

    fn open(&mut self, data: &mut [u8]) {
        for b in data {
            let t = (self.0[2] | 2) & 0xffff;
            *b ^= (t.wrapping_mul(t ^ 1) >> 8) as u8;
            self.next(*b);
        }
    }
}

enum Aes {
    A128(Box<aes::Aes128>),
    A192(Box<aes::Aes192>),
    A256(Box<aes::Aes256>),
}

/// Encrypted counters, so many at a time
const RUN: usize = 64;

struct New {
    aes: Aes,
    /// Only for reading from the beginning to the end
    mac: Option<Hmac<Sha1>>,
    count: u128,
    pad: [u8; RUN * 16],
    used: usize,
}

impl New {
    fn open(&mut self, data: &mut [u8]) {
        if let Some(m) = &mut self.mac {
            m.update(data);
        }
        for part in data.chunks_mut(RUN * 16) {
            let mut done = 0;
            while done < part.len() {
                if self.used == self.pad.len() {
                    self.refill();
                }
                let n = (part.len() - done).min(self.pad.len() - self.used);
                part[done..done + n].iter_mut().zip(&self.pad[self.used..]).for_each(|(a, b)| *a ^= b);
                self.used += n;
                done += n;
            }
        }
    }

    fn refill(&mut self) {
        let mut blocks = [Array::from([0u8; 16]); RUN];
        for b in &mut blocks {
            self.count += 1;
            *b = Array::from(self.count.to_le_bytes());
        }
        match &self.aes {
            Aes::A128(a) => a.encrypt_blocks(&mut blocks),
            Aes::A192(a) => a.encrypt_blocks(&mut blocks),
            Aes::A256(a) => a.encrypt_blocks(&mut blocks),
        }
        for (to, from) in self.pad.chunks_mut(16).zip(&blocks) {
            to.copy_from_slice(from);
        }
        self.used = 0;
    }
}

enum How {
    Old(Old),
    New(Box<New>),
}

/// What is needed to read one entry
pub struct Key {
    how: How,
    /// Bytes before and after the data
    pub before: u64,
    pub after: u64,
}

fn stretch(password: &[u8], salt: &[u8], out: &mut [u8]) {
    for (k, out) in out.chunks_mut(20).enumerate() {
        let start = Hmac::<Sha1>::new_from_slice(password).expect("any length is good");
        let mut m = start.clone();
        m.update(salt);
        m.update(&(k as u32 + 1).to_be_bytes());
        let mut u: [u8; 20] = m.finalize().into_bytes().into();
        let mut sum = u;
        for _ in 1..1000 {
            let mut m = start.clone();
            m.update(&u);
            u = m.finalize().into_bytes().into();
            sum.iter_mut().zip(u).for_each(|(a, b)| *a ^= b);
        }
        out.copy_from_slice(&sum[..out.len()]);
    }
}

impl Key {
    pub fn open(&mut self, data: &mut [u8]) {
        match &mut self.how {
            How::Old(k) => k.open(data),
            How::New(k) => k.open(data),
        }
    }

    /// Goes on in the middle, `used` bytes after the start, without a check at the end.
    pub fn go_on(&mut self, used: u64, state: [u32; 3]) {
        match &mut self.how {
            How::New(k) => {
                k.mac = None;
                k.count = u128::from(used / 16);
                k.used = k.pad.len();
                let odd = used % 16;
                if odd > 0 {
                    k.refill();
                    k.used = odd as usize;
                }
            }
            How::Old(k) if used > 0 => k.0 = state,
            How::Old(_) => {}
        }
    }

    /// The place of the old encryption, which depends on everything before it
    pub fn state(&self) -> Option<[u32; 3]> {
        if let How::Old(k) = &self.how { Some(k.0) } else { None }
    }
}

/// The place after some more bytes, which are in the clear already
pub fn after(state: [u32; 3], clear: &[u8]) -> [u32; 3] {
    let mut k = Old(state);
    clear.iter().for_each(|&b| k.next(b));
    k.0
}

fn pad(password: &str, entry: usize, used: u64) -> [u32; 4] {
    let salt = [b"zipwright".as_slice(), &(entry as u64).to_le_bytes(), &used.to_le_bytes()].concat();
    let mut pad = [0; 16];
    stretch(password.as_bytes(), &salt, &mut pad);
    let (words, _) = pad.as_chunks::<4>();
    std::array::from_fn(|k| u32::from_le_bytes(words[k]))
}

fn sum(state: [u32; 3]) -> u32 {
    crc32fast::hash(&state.map(u32::to_le_bytes).concat())
}

/// Locks such a place with the password. As it is, it would open the rest of the file to everybody
/// who finds the journal.
pub fn seal(state: [u32; 3], password: &str, entry: usize, used: u64) -> [u32; 4] {
    let pad = pad(password, entry, used);
    let [a, b, c] = state;
    std::array::from_fn(|k| [a, b, c, sum(state)][k] ^ pad[k])
}

/// Opens it again. Another password than before must not go on: it would write nonsense and free
/// the archive for it.
pub fn unseal(lock: [u32; 4], password: &str, entry: usize, used: u64) -> Result<[u32; 3]> {
    let pad = pad(password, entry, used);
    let [a, b, c, check] = std::array::from_fn(|k| lock[k] ^ pad[k]);
    if sum([a, b, c]) != check {
        return Err(Locked { wrong: true }.into());
    }
    Ok([a, b, c])
}

/// Fails with `Locked` if the password cannot be the right one.
pub fn key(f: &File, e: &Entry, password: Option<&str>) -> Result<Key> {
    let Some(password) = password.map(str::as_bytes) else { return Err(Locked { wrong: false }.into()) };
    let at = Zip::data_at(f, e)?;
    match e.lock {
        Lock::Aes(strength) => {
            let long = 8 + 8 * usize::from(strength);
            let salt_len = long / 2;
            ensure!(e.packed >= salt_len as u64 + 12, "the archive is damaged at this place");
            let mut head = vec![0; salt_len + 2];
            read_exact_at(f, &mut head, at)?;
            let mut keys = vec![0; 2 * long + 2];
            stretch(password, &head[..salt_len], &mut keys);
            if keys[2 * long..] != head[salt_len..] {
                return Err(Locked { wrong: true }.into());
            }
            let k = &keys[..long];
            let aes = match strength {
                1 => Aes::A128(Box::new(aes::Aes128::new_from_slice(k)?)),
                2 => Aes::A192(Box::new(aes::Aes192::new_from_slice(k)?)),
                _ => Aes::A256(Box::new(aes::Aes256::new_from_slice(k)?)),
            };
            let mac = Hmac::new_from_slice(&keys[long..2 * long])?;
            let new = New { aes, mac: Some(mac), count: 0, pad: [0; RUN * 16], used: RUN * 16 };
            Ok(Key { how: How::New(Box::new(new)), before: salt_len as u64 + 2, after: 10 })
        }
        _ => {
            ensure!(e.packed >= 12, "the archive is damaged at this place");
            let mut head = [0; 12];
            read_exact_at(f, &mut head, at)?;
            let mut old = Old::new(password);
            old.open(&mut head);
            // One wrong password in 256 passes here, then the checksum tells.
            let Lock::Old(check) = e.lock else { anyhow::bail!("this entry has no password") };
            if head[11] != check {
                return Err(Locked { wrong: true }.into());
            }
            Ok(Key { how: How::Old(old), before: 12, after: 0 })
        }
    }
}

/// Reads the data of an entry in the clear. `end` is what stands behind it.
pub struct Open<R> {
    from: R,
    left: u64,
    how: How,
    end: Vec<u8>,
}

impl<R: Read> Open<R> {
    pub fn new(from: R, left: u64, key: Key, end: Vec<u8>) -> Self {
        Self { from, left, how: key.how, end }
    }
}

impl<R: Read> Read for Open<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let most = buf.len().min(usize::try_from(self.left).unwrap_or(usize::MAX));
        if most == 0 {
            return Ok(0);
        }
        let n = self.from.read(&mut buf[..most])?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        match &mut self.how {
            How::Old(k) => k.open(&mut buf[..n]),
            How::New(k) => k.open(&mut buf[..n]),
        }
        self.left -= n as u64;
        if self.left == 0
            && let How::New(k) = &self.how
            && let Some(mac) = &k.mac
            && mac.clone().finalize().into_bytes()[..10] != self.end[..]
        {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "wrong checksum"));
        }
        Ok(n)
    }
}

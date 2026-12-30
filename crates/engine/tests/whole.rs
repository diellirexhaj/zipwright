//! Whole archives, packed and unpacked, cut off and damaged.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, SystemTime};
use zipwright_engine::deflate::Compressor;
use zipwright_engine::progress::Stopped;
use zipwright_engine::zip::{Method, Written, Zip, ending};
use zipwright_engine::{Progress, disk, pack, unpack};

const MB: usize = 1 << 20;

/// Partly text, partly noise, never the same twice
fn sample(seed: u32, n: usize) -> Vec<u8> {
    let mut x = seed.wrapping_mul(2654435761) | 1;
    let mut out = Vec::with_capacity(n + 64);
    while out.len() < n {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        if x.is_multiple_of(5) {
            out.extend((0..x % 40).map(|i| (x.rotate_left(i) >> 3) as u8));
        } else {
            write!(out, "line {} of {seed}; ", x % 1000).unwrap();
        }
    }
    out.truncate(n);
    out
}

/// A folder with many small files, some large ones, empty ones and strange names
fn tree(at: &Path) {
    for (name, n) in
        [("empty", 0), ("one", 1), ("a/63", 63), ("a/b/exact", MB), ("a/b/over", MB + 1), ("big.bin", 90 * MB + 12345), ("ünï çødé/ö 文字.txt", 5000)]
    {
        let p = at.join(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, sample(n as u32 + 7, n)).unwrap();
    }
    std::fs::create_dir_all(at.join("nothing/in/here")).unwrap();
    for i in 0..600u32 {
        let p = at.join(format!("many/{}/{i}.txt", i % 13));
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, sample(i, (i as usize * 7919) % 90_000)).unwrap();
    }
    let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_007);
    std::fs::File::options().write(true).open(at.join("one")).unwrap().set_modified(old).unwrap();
}

/// Every file with its checksum and time in seconds, every folder with a slash
fn look(at: &Path) -> BTreeMap<String, (u32, u64)> {
    walkdir::WalkDir::new(at)
        .min_depth(1)
        .into_iter()
        .map(|e| {
            let e = e.unwrap();
            let name = e.path().strip_prefix(at).unwrap().to_string_lossy().replace('\\', "/");
            if e.file_type().is_dir() {
                return (name + "/", (0, 0));
            }
            let t = e.metadata().unwrap().modified().unwrap().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs();
            (name, (crc32fast::hash(&std::fs::read(e.path()).unwrap()), t))
        })
        .collect()
}

fn options(target: &Path, free: bool) -> unpack::Options {
    unpack::Options { target: target.to_path_buf(), free, ..Default::default() }
}

/// An archive made of finished parts, as another program would write it
struct Raw {
    out: Vec<u8>,
    list: Vec<u8>,
    n: u64,
}

impl Raw {
    fn new() -> Self {
        Self { out: Vec::new(), list: Vec::new(), n: 0 }
    }

    fn add(&mut self, name: &str, plain: &[u8], packed: &[u8], method: u16) -> usize {
        let w = Written {
            name: name.into(),
            folder: false,
            link: false,
            deflate: method != 0,
            crc: crc32fast::hash(plain),
            packed: packed.len() as u64,
            size: plain.len() as u64,
            modified: SystemTime::now(),
            mode: None,
            header: self.out.len() as u64,
            pieces: None,
        };
        let at = self.out.len();
        self.out.extend(w.local());
        self.out[at + 8..at + 10].copy_from_slice(&method.to_le_bytes());
        let data = self.out.len();
        self.out.extend(packed);
        let at = self.list.len();
        w.central(&mut self.list);
        self.list[at + 10..at + 12].copy_from_slice(&method.to_le_bytes());
        self.n += 1;
        data
    }

    /// With a password, the old way or with AES-256
    fn add_locked(&mut self, name: &str, plain: &[u8], packed: &[u8], method: u16, aes: bool) -> usize {
        let (local, list) = (self.out.len(), self.list.len());
        let data = if aes { lock_aes(packed) } else { lock_old(packed, crc32fast::hash(plain)) };
        let at = self.add(name, plain, &data, method);
        self.out[local + 6] |= 1;
        self.list[list + 8] |= 1;
        if !aes {
            return at;
        }
        let mut extra = vec![0x01, 0x99, 7, 0, 2, 0, b'A', b'E', 3];
        extra.extend(method.to_le_bytes());
        let more = |b: &mut Vec<u8>, method: usize, crc: usize, len: usize| {
            b[method..method + 2].copy_from_slice(&99u16.to_le_bytes());
            b[crc..crc + 4].fill(0);
            let n = u16::from_le_bytes([b[len], b[len + 1]]) + 11;
            b[len..len + 2].copy_from_slice(&n.to_le_bytes());
        };
        more(&mut self.out, local + 8, local + 14, local + 28);
        self.out.splice(at..at, extra.iter().copied());
        more(&mut self.list, list + 10, list + 16, list + 30);
        self.list.extend(extra);
        at + 11
    }

    fn save(mut self, to: &Path) {
        let at = self.out.len() as u64;
        self.out.extend(&self.list);
        self.out.extend(ending(self.n, self.list.len() as u64, at));
        std::fs::write(to, self.out).unwrap();
    }
}

fn lock_old(data: &[u8], crc: u32) -> Vec<u8> {
    let table: Vec<u32> = (0..256u32).map(|i| (0..8).fold(i, |c, _| if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 })).collect();
    let mut k = [0x1234_5678u32, 0x2345_6789, 0x3456_7890];
    let next = |b: u8, k: &mut [u32; 3]| {
        let crc = |c: u32, b: u8| table[((c ^ u32::from(b)) & 255) as usize] ^ (c >> 8);
        k[0] = crc(k[0], b);
        k[1] = k[1].wrapping_add(k[0] & 255).wrapping_mul(134_775_813).wrapping_add(1);
        k[2] = crc(k[2], (k[1] >> 24) as u8);
    };
    b"secret".iter().for_each(|&b| next(b, &mut k));
    let head = [9, 8, 7, 6, 5, 4, 3, 2, 1, 0, 1, (crc >> 24) as u8];
    let mut lock = |&b: &u8| {
        let t = (k[2] | 2) & 0xffff;
        next(b, &mut k);
        b ^ (t.wrapping_mul(t ^ 1) >> 8) as u8
    };
    head.iter().chain(data).map(&mut lock).collect()
}

fn lock_aes(data: &[u8]) -> Vec<u8> {
    use aes::cipher::{Array, BlockCipherEncrypt, KeyInit};
    use hmac::{Hmac, Mac};
    let mac = |key: &[u8], data: &[&[u8]]| -> [u8; 20] {
        let mut m = Hmac::<sha1::Sha1>::new_from_slice(key).unwrap();
        data.iter().for_each(|d| m.update(d));
        m.finalize().into_bytes().into()
    };
    let salt = [3u8; 16];
    let mut keys = Vec::new();
    for k in 1..=4u32 {
        let mut u = mac(b"secret", &[&salt, &k.to_be_bytes()]);
        let mut sum = u;
        for _ in 1..1000 {
            u = mac(b"secret", &[&u]);
            sum.iter_mut().zip(u).for_each(|(a, b)| *a ^= b);
        }
        keys.extend(sum);
    }
    let cipher = aes::Aes256::new_from_slice(&keys[..32]).unwrap();
    let mut locked = data.to_vec();
    for (k, part) in locked.chunks_mut(16).enumerate() {
        let mut pad = Array::from((k as u128 + 1).to_le_bytes());
        cipher.encrypt_block(&mut pad);
        part.iter_mut().zip(&pad).for_each(|(a, b)| *a ^= b);
    }
    let end = mac(&keys[32..64], &[&locked]);
    [&salt, &keys[64..66], &locked, &end[..10]].concat()
}

fn squeeze(data: &[u8]) -> Vec<u8> {
    let mut e = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
    e.write_all(data).unwrap();
    e.finish().unwrap()
}

/// False on a disk that cannot do it. The systems of CI can.
fn can_free(dir: &Path) -> bool {
    let can = disk::can_free_parts(dir).unwrap();
    assert!(can || std::env::var_os("ZIPWRIGHT_NEEDS_FREEING").is_none());
    can
}

#[test]
fn there_and_back() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    tree(&src);
    let before = look(&src);
    for (k, level) in [pack::Level::Store, pack::Level::Fast, pack::Level::Normal, pack::Level::Small].into_iter().enumerate() {
        let zip = dir.path().join(format!("{k}.zip"));
        let r = pack::run(std::slice::from_ref(&src), &zip, &pack::Options { level, ..Default::default() }, &Progress::default()).unwrap();
        assert!(r.failed.is_empty() && r.notes.is_empty());
        assert_eq!(unpack::test(&zip, None, &Progress::default()).unwrap(), []);
        let z = Zip::read(&std::fs::File::open(&zip).unwrap()).unwrap();
        let big = z.entries.iter().find(|e| e.name == "src/big.bin").unwrap();
        assert_eq!(big.pieces.as_ref().map(|p| p.list.len()), (level != pack::Level::Store).then_some(91));
        let to = dir.path().join(format!("out{k}"));
        let free = k % 2 == 1 && can_free(dir.path());
        let r = unpack::run(&zip, &options(&to, free), &Progress::default()).unwrap();
        assert!(r.failed.is_empty(), "{:?}", r.failed);
        assert_eq!(look(&to.join("src")), before);
        assert_eq!(zip.exists(), !free);
        let left: Vec<_> = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().path()).filter(|p| p.extension().is_some_and(|x| x != "zip")).collect();
        assert!(left.is_empty(), "{left:?}");
        std::fs::remove_dir_all(&to).unwrap();
    }
}

/// Stops again and again, goes on each time, and looks how much the disk really holds.
fn in_bites(zip: &Path, to: &Path, password: Option<&str>, check: impl Fn(&Path)) {
    let whole = std::fs::metadata(zip).unwrap().len();
    let room = 64 * MB as u64;
    let o = unpack::Options { room: Some(room), password: password.map(str::to_string), ..options(to, true) };
    let mut stops = 0;
    let mut most = 0;
    for round in 1.. {
        let p = Progress::default();
        let over = AtomicBool::new(false);
        let r = std::thread::scope(|s| {
            let job = s.spawn(|| unpack::run(zip, &o, &p));
            // On its own, because looking at the disk takes long when the computer is busy
            s.spawn(|| {
                while !over.load(Relaxed) {
                    // Later every time, so that it ends
                    if p.written.load(Relaxed) > round * 9_000_000 {
                        p.stop();
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
            });
            while !job.is_finished() {
                let written = if to.exists() {
                    walkdir::WalkDir::new(to).into_iter().flatten().filter(|e| e.file_type().is_file()).map(|e| disk::used_by(e.path()).unwrap_or(0)).sum()
                } else {
                    0
                };
                most = most.max(disk::used_by(zip).unwrap_or(0) + written);
                std::thread::sleep(Duration::from_millis(1));
            }
            over.store(true, Relaxed);
            job.join().unwrap()
        });
        match r {
            Ok(r) => {
                assert!(r.failed.is_empty(), "{:?}", r.failed);
                assert!(r.archive_gone && !zip.exists());
                break;
            }
            Err(e) => assert!(e.is::<Stopped>(), "{e:#}"),
        }
        stops += 1;
        assert!(stops < 60);
    }
    assert!(stops > 2, "it was stopped only {stops} times");
    check(to);
    let end: u64 = walkdir::WalkDir::new(to).into_iter().flatten().filter(|e| e.file_type().is_file()).map(|e| disk::used_by(e.path()).unwrap()).sum();
    // A little more for what the disk itself needs
    let limit = whole.max(end) + room + 16 * MB as u64;
    assert!(most <= limit, "{} MB on the disk, more than {} MB", most >> 20, limit >> 20);
}

#[test]
fn own_archive_in_bites() {
    let dir = tempfile::tempdir().unwrap();
    if !can_free(dir.path()) {
        return;
    }
    let src = dir.path().join("src");
    tree(&src);
    let before = look(&src);
    let zip = dir.path().join("a.zip");
    pack::run(&[src], &zip, &pack::Options::default(), &Progress::default()).unwrap();
    in_bites(&zip, &dir.path().join("out"), None, |to| assert_eq!(look(&to.join("src")), before));
}

#[test]
fn foreign_huge_file_in_bites() {
    let dir = tempfile::tempdir().unwrap();
    if !can_free(dir.path()) {
        return;
    }
    let (a, b, c) = (sample(1, 150 * MB), sample(2, 80 * MB), sample(3, 10 * MB));
    let mut z = Raw::new();
    z.add("deflated.bin", &a, &squeeze(&a), 8);
    z.add("small.txt", &c, &squeeze(&c), 8);
    z.add("stored.bin", &b, &b, 0);
    let zip = dir.path().join("a.zip");
    z.save(&zip);
    in_bites(&zip, &dir.path().join("out"), None, |to| {
        assert!(std::fs::read(to.join("deflated.bin")).unwrap() == a);
        assert!(std::fs::read(to.join("small.txt")).unwrap() == c);
        assert!(std::fs::read(to.join("stored.bin")).unwrap() == b);
    });
}

#[test]
fn damage_loses_nothing_else() {
    let dir = tempfile::tempdir().unwrap();
    let free = can_free(dir.path());
    let huge = sample(1, 100 * MB);
    for free in [false, true].into_iter().take(1 + usize::from(free)) {
        let mut z = Raw::new();
        let mut spoil = Vec::new();
        for i in 0..40u32 {
            let d = sample(i, 200_000);
            let packed = squeeze(&d);
            let at = z.add(&format!("{i}.txt"), &d, &packed, 8);
            if i == 7 {
                spoil.push(at + packed.len() / 2);
            }
        }
        let packed = squeeze(&huge);
        let at = z.add("huge.bin", &huge, &packed, 8);
        spoil.push(at + packed.len() - 1000);
        for s in &spoil {
            z.out[*s] ^= 0x55;
        }
        let range = at..at + packed.len();
        let whole = z.out[range.clone()].to_vec();
        let zip = dir.path().join("a.zip");
        z.save(&zip);
        let to = dir.path().join(format!("out{free}"));
        for _ in 0..2 {
            let o = unpack::Options { overwrite: true, ..options(&to, free) };
            let r = unpack::run(&zip, &o, &Progress::default()).unwrap();
            let mut names: Vec<&str> = r.failed.iter().map(|f| f.0.as_str()).collect();
            names.sort();
            assert_eq!(names, ["7.txt", "huge.bin"]);
            assert!(!r.archive_gone && !to.join("7.txt").exists() && !to.join("huge.bin").exists());
            assert!((0..40).filter(|i| *i != 7).all(|i| std::fs::read(to.join(format!("{i}.txt"))).unwrap() == sample(i, 200_000)));
            // Nothing of the damaged file was freed: somebody may still save a part of it.
            assert!(std::fs::read(&zip).unwrap()[range.clone()] == whole);
        }
        let bad = unpack::test(&zip, None, &Progress::default()).unwrap();
        assert!(bad.iter().any(|b| b.0 == "huge.bin") && bad.iter().any(|b| b.0 == "7.txt"));
    }
}

#[test]
fn nothing_gets_out_of_the_folder() {
    let dir = tempfile::tempdir().unwrap();
    let mut z = Raw::new();
    let names = ["../up.txt", "../../up2.txt", "/abs.txt", "same.txt", "same.txt", "SAME.txt", "dir", "dir/in.txt", "a\\b.txt", "", "nul", "x:y"];
    for (i, n) in names.iter().enumerate() {
        z.add(n, &[i as u8 + 1], &[i as u8 + 1], 0);
    }
    let zip = dir.path().join("a.zip");
    z.save(&zip);
    let to = dir.path().join("deep/er");
    let r = unpack::run(&zip, &options(&to, false), &Progress::default()).unwrap();
    assert!(r.failed.is_empty(), "{:?}", r.failed);
    assert!(!r.notes.is_empty());
    let mut found: Vec<u8> =
        walkdir::WalkDir::new(&to).into_iter().flatten().filter(|e| e.file_type().is_file()).flat_map(|e| std::fs::read(e.path()).unwrap()).collect();
    found.sort();
    assert_eq!(found, (1..=names.len() as u8).collect::<Vec<_>>(), "every file is there once");
    let mut around: Vec<PathBuf> = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().path()).collect();
    around.sort();
    assert_eq!(around, [zip, dir.path().join("deep")]);
}

#[test]
fn refuses_before_it_touches_anything() {
    let dir = tempfile::tempdir().unwrap();
    let zip = dir.path().join("a.zip");
    let to = dir.path().join("out");
    let mut z = Raw::new();
    z.add("good.txt", b"good", b"good", 0);
    z.add("strange.bz2", b"12345", b"123", 12);
    z.save(&zip);
    let before = std::fs::read(&zip).unwrap();
    assert!(unpack::run(&zip, &options(&to, true), &Progress::default()).unwrap_err().to_string().contains("BZip2"));
    assert!(std::fs::read(&zip).unwrap() == before && !to.exists());
    // Without freeing, the rest comes out.
    let r = unpack::run(&zip, &options(&to, false), &Progress::default()).unwrap();
    assert_eq!((r.files, r.failed.len()), (1, 1));
    // Files that are there stay as they are.
    std::fs::write(to.join("good.txt"), "mine").unwrap();
    assert!(unpack::run(&zip, &options(&to, false), &Progress::default()).is_err());
    assert_eq!(std::fs::read(to.join("good.txt")).unwrap(), b"mine");

    // An archive with two names on the disk
    let mut z = Raw::new();
    z.add("good.txt", b"good", b"good", 0);
    z.save(&zip);
    std::fs::hard_link(&zip, dir.path().join("b.zip")).unwrap();
    assert!(unpack::run(&zip, &options(&dir.path().join("x"), true), &Progress::default()).is_err());
    assert!(zip.exists());
}

#[test]
fn two_entries_cannot_share_their_data() {
    let dir = tempfile::tempdir().unwrap();
    let mut z = Raw::new();
    z.add("a", b"the same data", b"the same data", 0);
    let once = z.list.clone();
    z.list.extend(once);
    z.n = 2;
    let zip = dir.path().join("a.zip");
    z.save(&zip);
    let e = unpack::run(&zip, &options(&dir.path().join("out"), true), &Progress::default()).unwrap_err();
    assert!(e.to_string().contains("overlaps"), "{e:#}");
}

#[test]
fn an_archive_never_replaces_itself() {
    let dir = tempfile::tempdir().unwrap();
    let zip = dir.path().join("a.zip");
    let mut z = Raw::new();
    z.add("a.zip", b"other", b"other", 0);
    z.save(&zip);
    let o = unpack::Options { overwrite: true, ..options(dir.path(), false) };
    assert!(unpack::run(&zip, &o, &Progress::default()).is_err());
    assert_eq!(unpack::test(&zip, None, &Progress::default()).unwrap(), []);
}

#[test]
fn other_methods() {
    let dir = tempfile::tempdir().unwrap();
    // Without long matches, deflate and Deflate64 look the same.
    let mut x = 9u32;
    let words: Vec<u8> = (0..30 * MB / 8)
        .flat_map(|_| {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            format!("{:08x}", x >> 7).into_bytes()
        })
        .collect();
    let mut z = Raw::new();
    z.add("zstd", &words, &zstd::bulk::compress(&words, 1).unwrap(), 93);
    z.add("deflate64", &words, &squeeze(&words), 9);
    z.add("late", b"late", b"late", 0);
    let zip = dir.path().join("a.zip");
    z.save(&zip);
    let listed = Zip::read(&std::fs::File::open(&zip).unwrap()).unwrap();
    assert_eq!(listed.entries[1].method, Method::Deflate64);
    let to = dir.path().join("out");
    let r = unpack::run(&zip, &options(&to, can_free(dir.path())), &Progress::default()).unwrap();
    assert!(r.failed.is_empty(), "{:?}", r.failed);
    assert!(std::fs::read(to.join("zstd")).unwrap() == words && std::fs::read(to.join("deflate64")).unwrap() == words);
}

#[test]
fn an_archive_behind_something_else() {
    let dir = tempfile::tempdir().unwrap();
    let mut z = Raw::new();
    let d = sample(4, 300_000);
    z.add("x", &d, &Compressor::new(6).whole(&d), 8);
    let zip = dir.path().join("a.exe");
    z.save(&zip);
    let mut both = vec![0x90; 70_001];
    both.extend(std::fs::read(&zip).unwrap());
    std::fs::write(&zip, both).unwrap();
    assert_eq!(unpack::test(&zip, None, &Progress::default()).unwrap(), []);
}

/// Cut and changed archives give an error or a report, never a crash.
#[test]
fn broken_archives() {
    std::thread::scope(|s| {
        for part in 0..4 {
            s.spawn(move || broken(77 + part, 375));
        }
    });
}

fn broken(seed: u32, rounds: usize) {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("s");
    std::fs::create_dir_all(src.join("f")).unwrap();
    for i in 0..5u32 {
        std::fs::write(src.join(format!("f/{i}")), sample(i, 3000)).unwrap();
    }
    std::fs::write(src.join("pieces"), sample(8, 2 * MB)).unwrap();
    let zip = dir.path().join("a.zip");
    pack::run(&[src], &zip, &pack::Options { level: pack::Level::Fast, ..Default::default() }, &Progress::default()).unwrap();
    let good = std::fs::read(&zip).unwrap();
    let mut x = seed;
    for round in 0..rounds {
        let mut b = good.clone();
        for _ in 0..1 + round % 4 {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            // Mostly in the list at the end, where the decisions are made
            let back = if round % 5 == 0 { b.len() } else { 900 };
            let at = b.len() - 1 - (x >> 4) as usize % back;
            b[at] = (x >> 24) as u8;
        }
        if round % 7 == 0 {
            b.truncate((x >> 3) as usize % b.len());
        }
        std::fs::write(&zip, b).unwrap();
        let _ = unpack::test(&zip, None, &Progress::default());
        if round % 10 == 0 {
            let to = dir.path().join("out");
            let _ = unpack::run(&zip, &unpack::Options { overwrite: true, ..options(&to, false) }, &Progress::default());
            assert!(std::fs::read_dir(dir.path()).unwrap().count() <= 3);
        }
    }
}

#[test]
fn locked_archives_in_bites() {
    for aes in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        if !can_free(dir.path()) {
            return;
        }
        let (a, b) = (sample(1, 110 * MB), sample(2, 90 * MB));
        let mut z = Raw::new();
        z.add_locked("deflated.bin", &a, &squeeze(&a), 8, aes);
        for i in 0..30 {
            let d = sample(i + 9, 300_000);
            z.add_locked(&format!("small/{i}"), &d, &squeeze(&d), 8, aes);
        }
        z.add("open.txt", b"no password here", b"no password here", 0);
        z.add_locked("stored.bin", &b, &b, 0, aes);
        let zip = dir.path().join("a.zip");
        z.save(&zip);
        let before = std::fs::read(&zip).unwrap();
        let out = dir.path().join("out");
        for (password, wrong) in [(None, false), (Some("wrong".to_string()), true)] {
            let e = unpack::run(&zip, &unpack::Options { password, ..options(&out, true) }, &Progress::default()).unwrap_err();
            assert_eq!(e.downcast_ref::<zipwright_engine::secret::Locked>().map(|l| l.wrong), Some(wrong), "{e:#}");
            assert!(std::fs::read(&zip).unwrap() == before, "nothing was changed");
        }
        in_bites(&zip, &out, Some("secret"), |to| {
            assert!(std::fs::read(to.join("deflated.bin")).unwrap() == a);
            assert!(std::fs::read(to.join("stored.bin")).unwrap() == b);
            assert_eq!(std::fs::read(to.join("open.txt")).unwrap(), b"no password here");
            assert!((0..30).all(|i| std::fs::read(to.join(format!("small/{i}"))).unwrap() == sample(i + 9, 300_000)));
        });
    }
}

/// A damaged huge file with a password: nothing of it is freed.
#[test]
fn locked_and_damaged() {
    for aes in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        if !can_free(dir.path()) {
            return;
        }
        let a = sample(1, 100 * MB);
        let packed = squeeze(&a);
        let mut z = Raw::new();
        let at = z.add_locked("huge.bin", &a, &packed, 8, aes);
        z.add_locked("fine", b"hello", b"hello", 0, aes);
        z.out[at + packed.len() / 2] ^= 1;
        let zip = dir.path().join("a.zip");
        let range = at..at + packed.len();
        z.save(&zip);
        let before = std::fs::read(&zip).unwrap();
        let o = unpack::Options { password: Some("secret".into()), ..options(&dir.path().join("out"), true) };
        let r = unpack::run(&zip, &o, &Progress::default()).unwrap();
        assert_eq!(r.failed.len(), 1);
        assert!(!r.archive_gone && std::fs::read(&zip).unwrap()[range.clone()] == before[range]);
    }
}

/// A wrong password that the short check in the file lets pass must not go on with a half file.
#[test]
fn another_password_in_the_middle() {
    let dir = tempfile::tempdir().unwrap();
    if !can_free(dir.path()) {
        return;
    }
    let a = sample(1, 100 * MB);
    let mut z = Raw::new();
    z.add_locked("huge.bin", &a, &a, 0, false);
    let zip = dir.path().join("a.zip");
    z.save(&zip);
    let out = dir.path().join("out");
    let run = |password: &str, stop: u64| {
        let p = Progress::default();
        let o = unpack::Options { room: Some(64 * MB as u64), password: Some(password.into()), ..options(&out, true) };
        std::thread::scope(|s| {
            let job = s.spawn(|| unpack::run(&zip, &o, &p));
            while !job.is_finished() {
                if p.written.load(Relaxed) > stop {
                    p.stop();
                }
                std::thread::sleep(Duration::from_micros(200));
            }
            job.join().unwrap()
        })
    };
    assert!(run("secret", 40 * MB as u64).unwrap_err().is::<Stopped>());
    let before = std::fs::read(&zip).unwrap();
    for n in 0..600 {
        let e = run(&format!("wrong {n}"), u64::MAX).unwrap_err();
        assert!(e.is::<zipwright_engine::secret::Locked>(), "{e:#}");
    }
    assert!(std::fs::read(&zip).unwrap() == before);
    assert!(run("secret", u64::MAX).unwrap().archive_gone);
    assert!(std::fs::read(out.join("huge.bin")).unwrap() == a);
}

//! Ends the program in the middle of its work, without a warning, as a crash would.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

fn zipw() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_zipw"));
    c.stdout(Stdio::null()).stderr(Stdio::null());
    c
}

fn noise(seed: u64, n: usize) -> Vec<u8> {
    let mut x = seed | 1;
    (0..n / 8)
        .flat_map(|i| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            if i % 3 == 0 { *b"the same" } else { x.to_le_bytes() }
        })
        .collect()
}

fn sums(at: &Path) -> Vec<(String, Vec<u8>)> {
    let mut v = Vec::new();
    let mut todo = vec![at.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() { todo.push(p) } else { v.push((p.strip_prefix(at).unwrap().display().to_string(), std::fs::read(p).unwrap())) }
        }
    }
    v.sort();
    v
}

#[test]
fn killed_again_and_again() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(src.join("many")).unwrap();
    std::fs::write(src.join("huge.bin"), noise(1, 250 << 20)).unwrap();
    for i in 0..800 {
        std::fs::write(src.join(format!("many/{i}")), noise(i, 1000 + (i as usize * 997) % 60_000)).unwrap();
    }
    let before = sums(&src);
    let zip = dir.path().join("a.zip");
    assert!(zipw().args(["pack", "-l", "fast"]).arg(&src).arg("-o").arg(&zip).status().unwrap().success());
    std::fs::remove_dir_all(&src).unwrap();
    let out = dir.path().join("out");
    let mut kills = 0;
    for round in 1.. {
        let mut c = zipw().args(["unpack", "--free", "--room", "64MB", "-t"]).arg(&out).arg(&zip).spawn().unwrap();
        // A little later every time, and much later when the computer is a slow one
        std::thread::sleep(Duration::from_millis(15 + round * 23 + (round / 40) * 1000));
        if let Some(s) = c.try_wait().unwrap() {
            // A disk that cannot free parts says so with 2.
            if s.code() == Some(2) && kills == 0 && std::env::var_os("ZIPWRIGHT_NEEDS_FREEING").is_none() {
                eprintln!("not possible on this disk");
                return;
            }
            assert!(s.success(), "{s}");
            break;
        }
        c.kill().unwrap();
        c.wait().unwrap();
        kills += 1;
        assert!(kills < 200);
    }
    println!("killed {kills} times");
    assert!(kills > 3);
    assert!(!zip.exists());
    assert!(sums(&out.join("src")) == before, "every byte is there");
    let left = || -> Vec<_> { std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name()).collect() };
    // On Windows, a deleted file keeps its name while a virus scanner still has it open.
    for _ in 0..50 {
        if left().len() > 1 {
            eprintln!("still there: {:?}", left());
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    assert_eq!(left(), ["out"], "no journal is left");
}

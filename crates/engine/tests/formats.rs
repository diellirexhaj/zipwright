//! RAR, 7z and passwords. The archives in `data` were made by WinRAR 7.01, all from the same files.

use sevenz_rust2 as sz;
use std::path::{Path, PathBuf};
use zipwright_engine::other::{self, Format};
use zipwright_engine::secret::Locked;
use zipwright_engine::{Progress, unpack};

fn text(k: u32, n: u32) -> Vec<u8> {
    (0..n).flat_map(|i| format!("{k}: line {}\n", i * i % 977).into_bytes()).collect()
}

fn noise(n: u64) -> Vec<u8> {
    (0..n).map(|i| ((i * 2654435761) >> 13) as u8).collect()
}

fn files() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("a/deep/second.txt", text(2, 300)),
        ("a/text.txt", text(1, 9000)),
        ("empty", vec![]),
        ("noise.bin", noise(150_000)),
        ("same as text.txt", text(1, 9000)),
        ("ünï çødé/文字.txt", text(3, 50)),
    ]
}

fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data").join(name)
}

fn options(to: &Path, password: Option<&str>) -> unpack::Options {
    unpack::Options { target: to.into(), password: password.map(str::to_string), ..Default::default() }
}

fn all_there(at: &Path) {
    let n = walkdir::WalkDir::new(at).into_iter().filter(|e| e.as_ref().unwrap().file_type().is_file()).count();
    assert_eq!(n, files().len());
    for (name, d) in files() {
        assert!(std::fs::read(at.join(name)).unwrap() == d, "{name}");
    }
}

fn locked(e: &anyhow::Error) -> Option<bool> {
    e.downcast_ref::<Locked>().map(|l| l.wrong)
}

#[test]
fn everything_comes_out() {
    let dir = tempfile::tempdir().unwrap();
    for (name, format, password) in [
        ("plain.rar", Format::Rar, None),
        ("solid.rar", Format::Rar, None),
        ("copies.rar", Format::Rar, None),
        ("split.part001.rar", Format::Rar, None),
        // Any part will do.
        ("split.part002.rar", Format::Rar, None),
        ("password.rar", Format::Rar, Some("secret")),
        ("hidden.rar", Format::Rar, Some("secret")),
        ("aes.zip", Format::Zip, Some("secret")),
        ("oldpassword.zip", Format::Zip, Some("secret")),
    ] {
        let to = dir.path().join(name);
        let l = other::list(&data(name), password).unwrap();
        assert_eq!(l.format, format);
        assert_eq!(l.entries.iter().any(|e| e.encrypted), password.is_some(), "{name}");
        assert_eq!(unpack::test(&data(name), password, &Progress::default()).unwrap(), []);
        let r = unpack::run(&data(name), &options(&to, password), &Progress::default()).unwrap();
        assert!(r.failed.is_empty() && r.files == 6, "{name}: {r:?}");
        all_there(&to);
    }
}

#[test]
fn passwords_are_asked_for() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(other::list(&data("hidden.rar"), None).err().as_ref().and_then(locked), Some(false));
    assert_eq!(other::list(&data("hidden.rar"), Some("wrong")).err().as_ref().and_then(locked), Some(true));
    for name in ["password.rar", "aes.zip", "oldpassword.zip"] {
        for (password, wrong) in [(None, false), (Some("wrong"), true)] {
            let to = dir.path().join(name);
            let e = unpack::run(&data(name), &options(&to, password), &Progress::default()).unwrap_err();
            assert_eq!(locked(&e), Some(wrong), "{name}: {e:#}");
            let e = unpack::test(&data(name), password, &Progress::default()).unwrap_err();
            assert_eq!(locked(&e), Some(wrong), "{name}: {e:#}");
        }
    }
}

#[test]
fn only_some_of_it() {
    let dir = tempfile::tempdir().unwrap();
    let seven = dir.path().join("a.7z");
    pack_seven(&seven, None, true);
    for (k, p) in [data("plain.rar"), data("solid.rar"), data("split.part001.rar"), data("aes.zip"), seven].into_iter().enumerate() {
        let to = dir.path().join(k.to_string());
        let l = other::list(&p, None).unwrap();
        let only = l.entries.iter().position(|e| e.name.replace('\\', "/") == "a/deep/second.txt").unwrap();
        let o = unpack::Options { only: Some(vec![only]), base: "a/".into(), ..options(&to, Some("secret")) };
        assert_eq!(unpack::check(&p, &o).unwrap().files, 1);
        let r = unpack::run(&p, &o, &Progress::default()).unwrap();
        assert!(r.failed.is_empty() && r.files == 1, "{r:?}");
        // The other one of this folder, and really nothing else
        let next = dir.path().join(format!("next {k}"));
        let only = l.entries.iter().position(|e| e.name.replace('\\', "/") == "a/text.txt").unwrap();
        unpack::run(&p, &unpack::Options { only: Some(vec![only]), target: next.clone(), ..o }, &Progress::default()).unwrap();
        let there: Vec<_> = std::fs::read_dir(&next).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(there, ["text.txt"], "{}", p.display());
        assert!(std::fs::read(to.join("deep/second.txt")).unwrap() == text(2, 300));
        assert_eq!(walkdir::WalkDir::new(&to).into_iter().filter(|e| e.as_ref().unwrap().file_type().is_file()).count(), 1);
    }
}

fn pack_seven(to: &Path, password: Option<&str>, solid: bool) {
    let mut w = sz::ArchiveWriter::create(to).unwrap();
    if let Some(p) = password {
        let aes = sz::encoder_options::AesEncoderOptions::new(sz::Password::new(p));
        w.set_content_methods(vec![aes.into(), sz::EncoderMethod::LZMA2.into()]);
    }
    let of = |name: &str| sz::ArchiveEntry::new_file(name);
    if solid {
        let f: Vec<_> = files().into_iter().filter(|f| !f.1.is_empty()).collect();
        let readers = f.iter().map(|(_, d)| sz::SourceReader::new(std::io::Cursor::new(d.clone()))).collect();
        w.push_archive_entries(f.iter().map(|(n, _)| of(n)).collect(), readers).unwrap();
        w.push_archive_entry::<&[u8]>(of("empty"), None).unwrap();
    } else {
        for (n, d) in files() {
            w.push_archive_entry(of(n), Some(&d[..]).filter(|d| !d.is_empty())).unwrap();
        }
    }
    w.finish().unwrap();
}

#[test]
fn seven_zip() {
    let dir = tempfile::tempdir().unwrap();
    for (k, (password, solid)) in [(None, false), (None, true), (Some("secret"), false)].into_iter().enumerate() {
        let p = dir.path().join(format!("{k}.7z"));
        pack_seven(&p, password, solid);
        assert_eq!(unpack::test(&p, password, &Progress::default()).unwrap(), []);
        let to = dir.path().join(k.to_string());
        let r = unpack::run(&p, &options(&to, password), &Progress::default()).unwrap();
        assert!(r.failed.is_empty() && r.files == 6, "{r:?}");
        all_there(&to);
        if password.is_some() {
            for (password, wrong) in [(None, false), (Some("wrong"), true)] {
                let e = unpack::run(&p, &options(&dir.path().join("no"), password), &Progress::default()).unwrap_err();
                assert_eq!(locked(&e), Some(wrong), "{e:#}");
            }
        }
    }
}

/// Never a panic, never something outside the folder, and never a wrong file that counts as good.
#[test]
fn damaged() {
    let dir = tempfile::tempdir().unwrap();
    let seven = dir.path().join("a.7z");
    pack_seven(&seven, None, false);
    let mut seed = 7u32;
    for (k, p) in [data("plain.rar"), data("solid.rar"), data("aes.zip"), data("oldpassword.zip"), seven].into_iter().enumerate() {
        let good = std::fs::read(&p).unwrap();
        let bad = dir.path().join(format!("bad{k}"));
        for round in 0..60 {
            let mut b = good.clone();
            for _ in 0..=round % 3 {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let at = 8 + (seed >> 4) as usize % (b.len() - 8);
                b[at] ^= 1 << (seed >> 29);
            }
            if round % 10 == 9 {
                b.truncate(b.len() * (round / 10 + 1) / 8);
            }
            std::fs::write(&bad, b).unwrap();
            let to = dir.path().join(format!("out{k}-{round}"));
            let Ok(r) = unpack::run(&bad, &options(&to, Some("secret")), &Progress::default()) else { continue };
            for (name, d) in files() {
                let told = r.failed.iter().any(|f| f.0.replace('\\', "/") == name);
                if let Ok(there) = std::fs::read(to.join(name)) {
                    assert!(there == d || told, "{k} {round}: {name} is wrong and nobody says so");
                }
            }
        }
    }
}

#[test]
fn only_zip_can_be_freed() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("a.rar");
    std::fs::copy(data("plain.rar"), &p).unwrap();
    let o = unpack::Options { free: true, ..options(&dir.path().join("out"), None) };
    assert!(unpack::run(&p, &o, &Progress::default()).is_err());
    assert_eq!(std::fs::read(&p).unwrap(), std::fs::read(data("plain.rar")).unwrap());
}

#[cfg(windows)]
#[test]
fn the_mark_of_the_internet_stays() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("tool.exe");
    std::fs::write(&src, "not a real program").unwrap();
    let zip = dir.path().join("a.zip");
    zipwright_engine::pack::run(&[src], &zip, &Default::default(), &Progress::default()).unwrap();
    let mark = |p: &Path| std::fs::read_to_string(format!("{}:Zone.Identifier", p.display()));
    for (to, foreign) in [("no", false), ("yes", true)] {
        if foreign {
            std::fs::write(format!("{}:Zone.Identifier", zip.display()), "[ZoneTransfer]\r\nZoneId=3\r\nHostUrl=https://example.com/\r\n").unwrap();
        }
        let to = dir.path().join(to);
        unpack::run(&zip, &options(&to, None), &Progress::default()).unwrap();
        assert_eq!(mark(&to.join("tool.exe")).is_ok_and(|m| m.contains("ZoneId=3") && !m.contains("example")), foreign);
    }
}

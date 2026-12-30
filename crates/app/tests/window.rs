//! The real window, drawn into memory, with a mouse and keys that follow a script. Needs a graphics
//! card or a program that acts as one. Without it, these tests say so and pass.

use std::path::Path;
use std::process::Command;
use zipwright_engine::{Progress, disk, pack};

/// `DIR` in a script is a new folder with `things` and `things.zip` in it. False if there is no card.
fn play(dir: &Path, script: &str) -> bool {
    let things = dir.join("things");
    std::fs::create_dir_all(things.join("deep")).unwrap();
    for (name, n) in [("apple.txt", 300_000), ("pear.txt", 100), ("deep/plum.bin", 3 << 20)] {
        let data: Vec<u8> = (0..n).map(|i: u32| (i.wrapping_mul(2654435761) >> 27) as u8).collect();
        std::fs::write(things.join(name), data).unwrap();
    }
    pack::run(&[things], &dir.join("things.zip"), &pack::Options::default(), &Progress::default()).unwrap();
    std::fs::write(dir.join("broken.zip"), "PK\x03\x04 and nothing else").unwrap();
    let file = dir.join("steps.txt");
    std::fs::write(&file, script.replace("DIR", &dir.to_string_lossy())).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_zipwright")).arg("--script").arg(&file).output().unwrap();
    let (said, errors) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    if !out.status.success() && said.is_empty() && !errors.contains("panicked") {
        assert!(std::env::var_os("ZIPWRIGHT_NEEDS_WINDOW").is_none(), "{errors}");
        eprintln!("not tested, there is no graphics card: {errors}");
        return false;
    }
    assert!(out.status.success(), "{said}\n{errors}");
    true
}

fn same(a: &Path, b: &Path) {
    for f in ["apple.txt", "pear.txt", "deep/plum.bin"] {
        assert!(std::fs::read(a.join(f)).unwrap() == std::fs::read(b.join(f)).unwrap(), "{f}");
    }
}

#[test]
fn unpacks_and_keeps() {
    let dir = tempfile::tempdir().unwrap();
    let played = play(
        dir.path(),
        "
        expect Drop an archive here to open it
        drop DIR/broken.zip
        wait
        expect This is not a zip file
        drop DIR/things.zip
        wait
        expect 3 files
        without plum.bin
        twice things
        expect pear.txt
        without plum.bin
        press Search
        type plum
        expect things/deep
        without pear.txt
        do target DIR/out
        wait
        press Test the archive
        wait
        expect Everything in this archive is good
        drop DIR/things.zip
        wait
        do target DIR/out
        wait
        press Unpack all
        wait
        expect Unpacked
        expect 3
        # Once more into the same folder: nothing may be replaced
        drop DIR/things.zip
        wait
        do target DIR/out
        wait
        press Unpack all
        wait
        expect It did not work
        drop DIR/things.zip
        wait
        do target DIR/out
        wait
        press Replace files that are there
        press Unpack all
        wait
        expect Unpacked
        press Start page
        expect Drop an archive here to open it
        ",
    );
    if played {
        same(&dir.path().join("things"), &dir.path().join("out/things"));
        assert!(dir.path().join("things.zip").exists());
    }
}

#[test]
fn unpacks_and_frees() {
    let dir = tempfile::tempdir().unwrap();
    if !disk::can_free_parts(dir.path()).unwrap() {
        return;
    }
    let played = play(
        dir.path(),
        "
        drop DIR/things.zip
        wait
        do target DIR/out
        wait
        press Archive: Free it meanwhile
        wait
        expect At the end the archive is gone.
        press Unpack and free the archive
        wait
        expect The archive is gone, its files are all there.
        ",
    );
    if played {
        same(&dir.path().join("things"), &dir.path().join("out/things"));
        assert!(!dir.path().join("things.zip").exists() && !dir.path().join("things.zip.zipwright").exists());
    }
}

#[test]
fn packs() {
    let dir = tempfile::tempdir().unwrap();
    let played = play(
        dir.path(),
        "
        drop DIR/things
        wait
        expect things (2).zip
        press Compression: Fast
        do out DIR/new.zip
        press Pack
        wait
        expect Packed
        drop DIR/new.zip
        wait
        expect 3 files
        do target DIR/out
        wait
        press Unpack all
        wait
        expect Unpacked
        ",
    );
    if played {
        same(&dir.path().join("things"), &dir.path().join("out/things"));
    }
}

#[test]
fn walks_through_folders() {
    let dir = tempfile::tempdir().unwrap();
    let played = play(
        dir.path(),
        "
        drop DIR/things.zip
        wait
        key Down
        key Enter
        expect pear.txt
        twice deep
        expect plum.bin
        key Backspace
        expect deep
        press Go to things.zip
        without pear.txt
        frames 60
        twice things
        press Sort by Size
        frames 60
        twice pear.txt
        wait
        expect pear.txt is open as a copy.
        press Unpack only what is picked
        wait
        expect Unpacked
        press Back to the archive
        wait
        do target DIR/out
        wait
        frames 60
        press deep
        press Unpack only what is picked
        wait
        expect Unpacked
        press Back to the archive
        wait
        expect pear.txt
        ",
    );
    if played {
        // Without the folder that was open
        let out = dir.path().join("out");
        assert!(std::fs::read(out.join("deep/plum.bin")).unwrap() == std::fs::read(dir.path().join("things/deep/plum.bin")).unwrap());
        assert!(!out.join("pear.txt").exists() && !out.join("things").exists());
    }
}

#[test]
fn passwords_and_other_formats() {
    let dir = tempfile::tempdir().unwrap();
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../engine/tests/data");
    for f in ["hidden.rar", "aes.zip", "split.part001.rar", "split.part002.rar", "split.part003.rar"] {
        std::fs::copy(data.join(f), dir.path().join(f)).unwrap();
    }
    let played = play(
        dir.path(),
        "
        drop DIR/hidden.rar
        wait
        expect Even the names in this archive are behind a password.
        press Password
        type wrong
        key Enter
        wait
        expect This password is wrong.
        press Password
        key ctrl A
        type secret
        key Enter
        wait
        expect noise.bin
        do target DIR/one
        wait
        press Unpack all
        wait
        expect Unpacked
        drop DIR/aes.zip
        wait
        do target DIR/two
        wait
        expect Free it meanwhile
        press Password
        type wrong
        key Enter
        wait
        expect password
        press Password
        key ctrl A
        type secret
        press Unpack all
        wait
        expect Unpacked
        drop DIR/split.part002.rar
        wait
        expect RAR in 3 parts
        do target DIR/three
        wait
        press Unpack all
        wait
        expect Unpacked
        drop DIR/split.part002.rar
        wait
        do target DIR/four
        wait
        press Archive: Free it meanwhile
        wait
        press Unpack and free the archive
        wait
        expect The archive is gone, its files are all there.
        ",
    );
    if played {
        assert!(!dir.path().join("split.part001.rar").exists() || !disk::can_free_parts(dir.path()).unwrap());
        for k in ["two", "three", "four"] {
            for f in ["a/text.txt", "noise.bin"] {
                assert!(std::fs::read(dir.path().join("one").join(f)).unwrap() == std::fs::read(dir.path().join(k).join(f)).unwrap());
            }
        }
    }
}

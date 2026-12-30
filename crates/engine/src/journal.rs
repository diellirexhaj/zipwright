//! What is already done, in a small file next to the archive. Nothing is freed before it is written
//! here and on the disk, so an unpacking that was cut off at any moment can go on.
//!
//! One line for each note: a checksum and JSON. A last line that was only half written is ignored.

use crate::disk::settle;
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// How far a huge file is
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Part {
    /// Bytes of the file that are written
    pub out: u64,
    /// Bytes of its compressed data that are not needed any more
    pub used: u64,
    /// Bits left over from the last byte
    pub bits: u8,
    pub bit_buf: u8,
    /// Checksum of what is written
    pub crc: u32,
    /// Where the old encryption is and a checksum, locked with the password
    pub lock: Option<[u32; 4]>,
}

/// How far a RAR archive is. It is read from the front to the back.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Flow {
    /// Everything before this entry is finished.
    pub entry: usize,
    /// As in `Part`
    pub out: u64,
    pub used: u64,
    pub crc: u32,
    /// Which of the two files next to the archive has the state of the decoder, and its checksum
    pub side: Option<(u8, u32)>,
}

#[derive(Default, Debug)]
pub struct State {
    pub flow: Option<Flow>,
    pub done: HashSet<usize>,
    pub tested: HashSet<usize>,
    pub parts: HashMap<usize, Part>,
}

pub struct Journal {
    file: File,
    pub path: PathBuf,
}

pub fn path_for(archive: &Path) -> PathBuf {
    let mut n = archive.file_name().unwrap_or_default().to_os_string();
    n.push(".zipwright");
    archive.with_file_name(n)
}

fn line(v: &Value) -> String {
    let s = v.to_string();
    format!("{:08x} {s}\n", crc32fast::hash(s.as_bytes()))
}

fn parse(l: &str) -> Option<Value> {
    let (crc, s) = l.split_once(' ')?;
    (u32::from_str_radix(crc, 16).ok()? == crc32fast::hash(s.as_bytes())).then(|| serde_json::from_str(s).ok())?
}

/// Where an unfinished job puts its files
pub fn target_of(archive: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(path_for(archive)).ok()?;
    parse(text.lines().next()?)?["to"].as_str().map(PathBuf::from)
}

impl Journal {
    /// Begins a journal, or goes on with the one that is there.
    pub fn open(archive: &Path, size: u64, list_crc: u32, target: &Path) -> Result<(Self, Option<State>)> {
        let path = path_for(archive);
        let to = target.to_str().context("The name of the target folder has characters that cannot be written down")?;
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .with_context(|| format!("Cannot write {}", path.display()))?;
        ensure!(file.try_lock().is_ok(), "Another Zipwright is unpacking this archive");
        let mut raw = Vec::new();
        file.read_to_end(&mut raw)?;
        let mut state = State::default();
        let mut good = 0;
        let mut first = true;
        for l in raw.split_inclusive(|&b| b == b'\n') {
            let Some(v) = l.strip_suffix(b"\n").and_then(|l| std::str::from_utf8(l).ok()).and_then(parse) else { break };
            if first {
                ensure!(
                    v["zipwright"] == 1 && v["size"] == size && v["list"] == list_crc,
                    "{} belongs to another archive. Move it away if you do not need it any more",
                    path.display()
                );
                if v["to"] != to {
                    bail!("This archive was already partly unpacked into {}. Go on there", v["to"].as_str().unwrap_or("?"));
                }
                first = false;
            }
            state.note(&v);
            good += l.len() as u64;
        }
        crate::disk::patiently(|| file.set_len(good))?;
        file.seek(SeekFrom::End(0))?;
        let mut journal = Self { file, path };
        if first {
            journal.file.write_all(line(&json!({"zipwright": 1, "size": size, "list": list_crc, "to": to})).as_bytes())?;
            journal.file.sync_all()?;
            #[cfg(unix)]
            if let Some(p) = journal.path.parent() {
                crate::disk::open_folder(p)?.sync_all()?;
            }
            return Ok((journal, None));
        }
        Ok((journal, Some(state)))
    }

    /// First everything that was written so far has to be on the disk, then the note about it.
    fn write(&mut self, folder: &File, notes: &str) -> Result<()> {
        settle(&self.file, folder).context("The disk did not take the data")?;
        self.file.write_all(notes.as_bytes())?;
        self.file.sync_all().context("The disk did not take the notes")
    }

    pub fn done(&mut self, folder: &File, entries: &[usize]) -> Result<()> {
        self.write(folder, &line(&json!({ "done": entries })))
    }

    pub fn tested(&mut self, folder: &File, entry: usize) -> Result<()> {
        self.write(folder, &line(&json!({ "tested": entry })))
    }

    pub fn part(&mut self, folder: &File, entry: usize, p: &Part) -> Result<()> {
        self.write(folder, &line(&json!({"part": entry, "out": p.out, "used": p.used, "bits": p.bits, "buf": p.bit_buf, "crc": p.crc, "lock": p.lock})))
    }

    pub fn flow(&mut self, folder: &File, f: &Flow) -> Result<()> {
        self.write(folder, &line(&json!({"flow": f.entry, "out": f.out, "used": f.used, "crc": f.crc, "side": f.side})))
    }

    pub fn remove(self) -> Result<()> {
        drop(self.file);
        crate::disk::patiently(|| std::fs::remove_file(&self.path)).with_context(|| format!("Cannot delete {}", self.path.display()))
    }
}

impl State {
    fn note(&mut self, v: &Value) {
        let index = |v: &Value| v.as_u64().map(|n| n as usize);
        if let Some(list) = v["done"].as_array() {
            self.done.extend(list.iter().filter_map(index));
        } else if let Some(i) = index(&v["tested"]) {
            self.tested.insert(i);
        } else if let Some(entry) = index(&v["flow"]) {
            let n = |k: &str| v[k].as_u64().unwrap_or(0);
            let side = v["side"][0].as_u64().zip(v["side"][1].as_u64()).map(|(k, crc)| (k as u8, crc as u32));
            self.flow = Some(Flow { entry, out: n("out"), used: n("used"), crc: n("crc") as u32, side });
        } else if let Some(i) = index(&v["part"]) {
            let n = |k: &str| v[k].as_u64().unwrap_or(0);
            let word = |k: usize| v["lock"][k].as_u64().map(|n| n as u32);
            let lock = word(0).zip(word(1)).zip(word(2).zip(word(3))).map(|((a, b), (c, d))| [a, b, c, d]);
            self.parts.insert(i, Part { out: n("out"), used: n("used"), bits: n("bits") as u8, bit_buf: n("buf") as u8, crc: n("crc") as u32, lock });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembers_and_ignores_half_a_line() {
        let dir = tempfile::tempdir().unwrap();
        let folder = crate::disk::open_folder(dir.path()).unwrap();
        let zip = dir.path().join("a.zip");
        let part = Part { out: 1 << 40, used: 77, bits: 5, bit_buf: 19, crc: 0xdead_beef, lock: Some([1, 0, u32::MAX, 7]) };
        let (mut j, old) = Journal::open(&zip, 10, 20, dir.path()).unwrap();
        assert!(old.is_none());
        assert!(Journal::open(&zip, 10, 20, dir.path()).is_err(), "two at the same time");
        j.done(&folder, &[1, 5]).unwrap();
        j.tested(&folder, 7).unwrap();
        j.part(&folder, 7, &part).unwrap();
        drop(j);
        let path = path_for(&zip);
        let whole = std::fs::read(&path).unwrap();
        for cut in 0..40 {
            std::fs::write(&path, &whole[..whole.len() - cut]).unwrap();
            let s = Journal::open(&zip, 10, 20, dir.path()).unwrap().1.unwrap();
            assert_eq!(s.done, HashSet::from([1, 5]));
            assert_eq!(s.parts.get(&7), (cut == 0).then_some(&part));
        }
        assert!(Journal::open(&zip, 11, 20, dir.path()).is_err(), "another archive");
        assert!(Journal::open(&zip, 10, 20, &dir.path().join("x")).is_err(), "another folder");
        assert_eq!(target_of(&zip).unwrap(), dir.path());
    }
}

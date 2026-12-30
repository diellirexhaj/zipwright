//! An archive as folders and files to walk through, like on a disk.

use crate::desk::{Archive, Column};
use std::collections::{BTreeSet, HashMap};
use std::time::SystemTime;
use zipwright_engine::zip::Kind;

pub enum What {
    Folder,
    /// Its place in the list of the archive
    File(usize),
}

pub struct Row {
    pub what: What,
    /// Without the folder
    pub name: String,
    pub size: u64,
    pub packed: u64,
    pub modified: Option<SystemTime>,
    /// Files in a folder
    pub files: u64,
}

/// Names with "/" everywhere, and one at the end of every folder
pub fn clean(name: &str, kind: Kind) -> String {
    let n = name.replace('\\', "/");
    let n = n.trim_start_matches("./").trim_start_matches('/');
    if kind == Kind::Folder && !n.ends_with('/') && !n.is_empty() { format!("{n}/") } else { n.to_string() }
}

impl Archive {
    /// What the list shows, and in which order
    pub fn arrange(&mut self) {
        self.picked.clear();
        self.anchor = None;
        self.rows = if self.search.is_empty() { self.inside() } else { self.found() };
        let (by, back) = self.sort;
        self.rows.sort_by_cached_key(|r| {
            let number = match by {
                Column::Name => 0,
                Column::Size => u64::MAX - r.size,
                Column::Packed => u64::MAX - r.packed,
                Column::Changed => u64::MAX - r.modified.and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs()),
            };
            (number, r.name.to_lowercase())
        });
        if back {
            self.rows.reverse();
        }
        // Folders are always first.
        self.rows.sort_by_key(|r| matches!(r.what, What::File(_)));
    }

    fn file(&self, i: usize, name: &str) -> Row {
        let e = &self.entries[i];
        Row { what: What::File(i), name: name.into(), size: e.size, packed: e.packed, modified: e.modified, files: 1 }
    }

    fn found(&self) -> Vec<Row> {
        let words = self.search.to_lowercase();
        let hit = |i: &usize| self.entries[*i].kind != Kind::Folder && self.names[*i].to_lowercase().contains(&words);
        (0..self.names.len()).filter(hit).map(|i| self.file(i, self.names[i].rsplit('/').next().unwrap_or_default())).collect()
    }

    fn inside(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        let mut folders: HashMap<&str, Row> = HashMap::new();
        for (i, name) in self.names.iter().enumerate() {
            let Some(rest) = name.strip_prefix(&self.folder).filter(|r| !r.is_empty()) else { continue };
            let Some((folder, deeper)) = rest.split_once('/') else {
                rows.push(self.file(i, rest));
                continue;
            };
            let e = &self.entries[i];
            let f = folders.entry(folder).or_insert_with(|| Row { what: What::Folder, name: folder.into(), size: 0, packed: 0, modified: None, files: 0 });
            if e.kind != Kind::Folder {
                f.files += 1;
                f.size = f.size.saturating_add(e.size);
                f.packed = f.packed.saturating_add(e.packed);
            } else if deeper.is_empty() {
                f.modified = e.modified;
            }
        }
        rows.extend(folders.into_values());
        rows
    }

    /// The entries behind the picked rows, with everything in the folders
    pub fn picked_entries(&self) -> Vec<usize> {
        let mut all = BTreeSet::new();
        for r in self.picked.iter().filter_map(|&k| self.rows.get(k)) {
            match r.what {
                What::File(i) => drop(all.insert(i)),
                What::Folder => {
                    let front = format!("{}{}/", self.folder, r.name);
                    all.extend((0..self.names.len()).filter(|&i| self.names[i].starts_with(&front)));
                }
            }
        }
        all.into_iter().collect()
    }

    pub fn go(&mut self, folder: String) {
        let from = std::mem::replace(&mut self.folder, folder);
        self.search.clear();
        self.arrange();
        // Going up, the folder that was left stays picked.
        let child = from.strip_prefix(&self.folder).and_then(|r| r.split('/').next()).unwrap_or_default();
        let k = self.rows.iter().position(|r| matches!(r.what, What::Folder) && r.name == child);
        self.pick_one(k.unwrap_or(0));
        if k.is_none() {
            self.picked.clear();
        }
    }

    pub fn up(&mut self) {
        let up = self.folder.trim_end_matches('/').rsplit_once('/').map_or(String::new(), |(a, _)| format!("{a}/"));
        self.go(up);
    }

    pub fn pick_one(&mut self, k: usize) {
        self.picked.clear();
        if k < self.rows.len() {
            self.picked.insert(k);
            self.anchor = Some(k);
            self.show_row = Some(k);
        }
    }

    pub fn pick(&mut self, k: usize, one_more: bool, range: bool) {
        match self.anchor {
            Some(a) if range => self.picked = (a.min(k)..=a.max(k)).collect(),
            _ if one_more => {
                if !self.picked.remove(&k) {
                    self.picked.insert(k);
                }
                self.anchor = Some(k);
            }
            _ => {
                self.picked = [k].into();
                self.anchor = Some(k);
            }
        }
    }

    /// If everything lies in one folder: that folder, with "/" at its end
    pub fn only_folder(&self) -> Option<String> {
        let first = self.names.iter().find(|n| !n.is_empty())?.split_once('/')?.0;
        let front = format!("{first}/");
        self.names.iter().all(|n| n.is_empty() || n.starts_with(&front)).then_some(front)
    }
}

//! What a running job tells the outside, and the way to stop it.

use std::ops::Deref;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

/// Copies of it are the same one.
#[derive(Clone, Default)]
pub struct Progress(Arc<Numbers>);

impl Deref for Progress {
    type Target = Numbers;

    fn deref(&self) -> &Numbers {
        &self.0
    }
}

#[derive(Default)]
pub struct Numbers {
    /// Bytes of files that have to be done, before compression
    pub total: AtomicU64,
    pub done: AtomicU64,
    pub files_total: AtomicU64,
    pub files_done: AtomicU64,
    /// Bytes that this job wrote to the disk
    pub written: AtomicU64,
    /// Bytes of the archive that were given back
    pub freed: AtomicU64,
    /// The most that `written` was ahead of `freed`
    pub peak: AtomicI64,
    /// Bytes read in the test before a huge file, and how many there are
    pub testing: AtomicU64,
    pub to_test: AtomicU64,
    /// The archive in equal parts, and how many bytes of each are done with
    map: Map,
    stop: Arc<AtomicBool>,
    now: Mutex<String>,
}

/// Parts of the map
pub const CELLS: usize = 1024;

struct Map {
    span: AtomicU64,
    cells: Vec<AtomicU64>,
}

impl Default for Map {
    fn default() -> Self {
        Self { span: AtomicU64::new(0), cells: (0..CELLS).map(|_| AtomicU64::new(0)).collect() }
    }
}

impl Numbers {
    /// How much of each part of the archive is done with, from 0 to 1
    pub fn map(&self) -> Vec<f32> {
        let each = self.map.span.load(Relaxed) as f32 / CELLS as f32;
        self.map.cells.iter().map(|c| if each > 0.0 { (c.load(Relaxed) as f32 / each).min(1.0) } else { 0.0 }).collect()
    }

    pub(crate) fn span(&self, archive: u64) {
        self.map.span.store(archive, Relaxed);
    }

    pub(crate) fn mark(&self, from: u64, to: u64) {
        let span = self.map.span.load(Relaxed).max(1) as u128;
        let edge = |k: usize| (k as u128 * span / CELLS as u128) as u64;
        let mut k = ((from as u128 * CELLS as u128 / span) as usize).min(CELLS - 1);
        while k < CELLS && edge(k) < to {
            let part = to.min(edge(k + 1)).saturating_sub(from.max(edge(k)));
            self.map.cells[k].fetch_add(part, Relaxed);
            k += 1;
        }
    }

    pub fn stop(&self) {
        self.stop.store(true, Relaxed);
    }

    /// The sign itself, for code that does not know this one
    pub(crate) fn stop_sign(&self) -> Arc<AtomicBool> {
        self.stop.clone()
    }

    pub fn stopped(&self) -> bool {
        self.stop.load(Relaxed)
    }

    pub fn now(&self) -> String {
        self.now.lock().unwrap().clone()
    }

    pub(crate) fn working_on(&self, name: &str) {
        // Only a display: never wait for it.
        if let Ok(mut n) = self.now.try_lock() {
            n.clear();
            n.push_str(name);
        }
    }

    pub(crate) fn wrote(&self, n: u64) {
        let w = self.written.fetch_add(n, Relaxed) + n;
        self.peak.fetch_max(w as i64 - self.freed.load(Relaxed) as i64, Relaxed);
    }
}

/// The user stopped the job.
#[derive(Debug)]
pub struct Stopped;

impl std::fmt::Display for Stopped {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("stopped")
    }
}

impl std::error::Error for Stopped {}

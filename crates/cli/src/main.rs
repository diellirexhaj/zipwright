//! `zipw`: Zipwright without a window.

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use zipwright_engine::progress::Stopped;
use zipwright_engine::text::{count, files, parse_size, size, time};
use zipwright_engine::zip::Kind;
use zipwright_engine::{Progress, other, pack, unpack};

#[derive(Parser)]
#[command(name = "zipw", version, about = "Packs and unpacks zip files on all cores, unpacks RAR and 7z, and can free the archive while it is unpacked")]
struct Args {
    #[command(subcommand)]
    what: What,
}

#[derive(Subcommand)]
enum What {
    /// Unpack a zip, RAR or 7z archive
    #[command(visible_alias = "x")]
    Unpack {
        archive: PathBuf,
        /// Folder for the files [default: next to the archive, with its name]
        #[arg(long, short)]
        to: Option<PathBuf>,
        /// Free the zip file piece by piece while its files come out. It is GONE at the end
        #[arg(long, short)]
        free: bool,
        /// With --free: how much extra space may be used at a time [default: a tenth of the archive]
        #[arg(long, value_parser = bytes, requires = "free")]
        room: Option<u64>,
        /// Replace files that are already there
        #[arg(long)]
        overwrite: bool,
        /// For archives with a password
        #[arg(long, short)]
        password: Option<String>,
        /// Only say what would happen
        #[arg(long)]
        plan: bool,
        #[arg(long)]
        threads: Option<usize>,
        /// No progress line
        #[arg(long, short)]
        quiet: bool,
    },
    /// Pack files and folders into a zip file
    #[command(visible_alias = "a")]
    Pack {
        #[arg(required = true)]
        what: Vec<PathBuf>,
        /// The zip file to make [default: next to the first one, with its name]
        #[arg(long, short)]
        out: Option<PathBuf>,
        #[arg(long, short, value_enum, default_value_t = Level::Normal)]
        level: Level,
        /// Replace the zip file if it is already there
        #[arg(long)]
        overwrite: bool,
        #[arg(long)]
        threads: Option<usize>,
        /// No progress line
        #[arg(long, short)]
        quiet: bool,
    },
    /// Show what is in an archive
    #[command(visible_alias = "l")]
    List {
        archive: PathBuf,
        /// For archives with a password
        #[arg(long, short)]
        password: Option<String>,
    },
    /// Read an archive completely and compare all checksums
    #[command(visible_alias = "t")]
    Test {
        archive: PathBuf,
        /// For archives with a password
        #[arg(long, short)]
        password: Option<String>,
        #[arg(long, short)]
        quiet: bool,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum Level {
    /// No compression
    Store,
    Fast,
    Normal,
    /// Slow
    Small,
}

fn bytes(s: &str) -> Result<u64, String> {
    parse_size(s).ok_or_else(|| "a size like 2GB or 500MB".into())
}

static PROGRESS: OnceLock<Arc<Progress>> = OnceLock::new();

/// Runs a job and shows a line about it, until it is finished or Ctrl+C is pressed.
fn watched<T: Send>(quiet: bool, freeing: bool, f: impl FnOnce(&Progress) -> Result<T> + Send) -> Result<(T, f64)> {
    let p = Arc::new(Progress::default());
    let _ = PROGRESS.set(p.clone());
    ctrlc::set_handler(|| {
        if let Some(p) = PROGRESS.get() {
            p.stop();
        }
    })?;
    let begin = Instant::now();
    let ended = AtomicBool::new(false);
    let show = !quiet && std::io::stderr().is_terminal();
    std::thread::scope(|s| {
        if show {
            s.spawn(|| {
                while !ended.load(Relaxed) {
                    line(&p, freeing, begin.elapsed().as_secs_f64());
                    std::thread::park_timeout(Duration::from_millis(200));
                }
                eprint!("\r\x1b[K");
            });
        }
        let r = f(&p);
        ended.store(true, Relaxed);
        r
    })
    .map(|r| (r, begin.elapsed().as_secs_f64()))
}

fn line(p: &Progress, freeing: bool, seconds: f64) {
    let (done, total) = (p.done.load(Relaxed), p.total.load(Relaxed));
    let share = |a: u64, b: u64| if b == 0 { 0.0 } else { a as f64 * 100.0 / b as f64 };
    let mut l = match p.to_test.load(Relaxed) {
        0 => format!("{:5.1} %  {} of {}  {}/s", share(done, total), size(done), size(total), size((done as f64 / seconds.max(0.1)) as u64)),
        n => format!("{:5.1} %  testing a huge file before it is freed: {:.0} %", share(done, total), share(p.testing.load(Relaxed), n)),
    };
    if freeing {
        l += &format!("  freed {}", size(p.freed.load(Relaxed)));
    }
    eprint!("\r\x1b[K{l}");
    let _ = std::io::stderr().flush();
}

fn problems(failed: &[(String, String)], notes: &[String]) -> bool {
    for n in notes {
        println!("Note: {n}.");
    }
    const MOST: usize = 20;
    for (name, why) in failed.iter().take(MOST) {
        eprintln!("Failed: {name}: {why}");
    }
    if failed.len() > MOST {
        eprintln!("and {} more", count((failed.len() - MOST) as u64));
    }
    failed.is_empty()
}

fn speed(bytes: u64, seconds: f64) -> String {
    format!("{} ({}/s)", time(seconds), size((bytes as f64 / seconds.max(0.001)) as u64))
}

fn go(a: Args) -> Result<bool> {
    match a.what {
        What::Unpack { archive, to, free, room, overwrite, password, plan, threads, quiet } => {
            let target = to.unwrap_or_else(|| unpack::default_target(&archive));
            let o = unpack::Options { target, free, room, overwrite, threads, password, ..Default::default() };
            if plan {
                let p = unpack::check(&archive, &o)?;
                println!("{} with {}, from an archive of {}", files(p.files), size(p.size), size(p.archive));
                if free {
                    println!("At most {} ahead of what is freed", size(p.room));
                }
                println!("Needs {} of free space, there are {}", size(p.need), size(p.have));
                return Ok(p.need <= p.have);
            }
            let (r, s) = watched(quiet, free, |p| unpack::run(&archive, &o, p))
                .map_err(|e| if free && e.is::<Stopped>() { e.context("Stopped. Run the same command again to go on, nothing is lost") } else { e })?;
            println!("{}, {} in {}", files(r.files), size(r.size), speed(r.size, s));
            println!("In {}", unpack::show(&o.target));
            if free {
                println!("Never more than {} of extra space", size(r.peak));
            }
            if r.archive_gone {
                println!("The archive is gone");
            }
            Ok(problems(&r.failed, &r.notes))
        }
        What::Pack { what, out, level, overwrite, threads, quiet } => {
            let out = out.unwrap_or_else(|| pack::default_archive(&what));
            let level = match level {
                Level::Store => pack::Level::Store,
                Level::Fast => pack::Level::Fast,
                Level::Normal => pack::Level::Normal,
                Level::Small => pack::Level::Small,
            };
            let (r, s) = watched(quiet, false, |p| pack::run(&what, &out, &pack::Options { level, overwrite, threads }, p))?;
            println!("{}, {} in {}", files(r.files), size(r.size), speed(r.size, s));
            let share = if r.size == 0 { 100.0 } else { r.packed as f64 * 100.0 / r.size as f64 };
            println!("{}: {}, {share:.1} % of the original", unpack::show(&out), size(r.packed));
            Ok(problems(&r.failed, &r.notes))
        }
        What::List { archive, password } => {
            let z = other::list(&archive, password.as_deref()).with_context(|| archive.display().to_string())?;
            println!("{:>10}  {:>10}  {:<10}  Name", "Size", "Packed", "Method");
            for e in &z.entries {
                let how = if e.kind == Kind::Folder { String::new() } else { e.method.name() };
                // A name must not be able to control the terminal.
                let name: String = e.name.chars().map(|c| if c.is_control() { '?' } else { c }).collect();
                println!("{:>10}  {:>10}  {how:<10}  {name}{}", size(e.size), size(e.packed), if e.encrypted { "  (password)" } else { "" });
            }
            let n = z.entries.iter().filter(|e| e.kind != Kind::Folder).count() as u64;
            println!("{}, {}, packed {}", files(n), size(z.entries.iter().map(|e| e.size).sum()), size(z.size));
            Ok(true)
        }
        What::Test { archive, password, quiet } => {
            let mut total = 0;
            let (bad, s) = watched(quiet, false, |p| {
                let r = unpack::test(&archive, password.as_deref(), p);
                total = p.total.load(Relaxed);
                r
            })?;
            if bad.is_empty() {
                println!("All good, {} in {}", size(total), speed(total, s));
            }
            Ok(problems(&bad, &[]))
        }
    }
}

fn main() -> ExitCode {
    // A closed pipe, like in `zipw list a.zip | head`, is no reason to complain.
    match go(Args::parse()) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("{e:#}");
            ExitCode::from(2)
        }
    }
}

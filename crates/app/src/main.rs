//! Zipwright in a window.

// Without this, Windows opens a console next to the window.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod browse;
mod chart;
mod desk;
mod icons;
mod pages;
mod shot;
mod standard;
mod theme;
mod widgets;

use desk::Desk;
use eframe::egui::{Context, IconData, Ui, ViewportBuilder};
use std::path::PathBuf;
use std::process::ExitCode;

const HELP: &str = "\
Zipwright opens zip, RAR and 7z archives, packs zip files on all cores, and can free a zip file while
it is unpacked

zipwright [an archive, or files and folders to pack]

  --unpack <archive>   unpack it next to itself, then close
  --pack <files>       pack them, also if they are archives
  --register           add Zipwright to Windows, for this user: to the programs that can open
                       archives and to the menu of the right mouse button
  --unregister         take that back
  --version            print the version
  --help               print this text

The program \"zipw\" does the same without a window.";

struct App(Desk);

impl eframe::App for App {
    fn logic(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        self.0.tick(ctx);
    }

    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        self.0.show(ui);
    }
}

fn icon() -> IconData {
    let read = || {
        let mut r = png::Decoder::new(std::io::Cursor::new(include_bytes!("../assets/icon.png"))).read_info().ok()?;
        let mut rgba = vec![0; r.output_buffer_size()?];
        let info = r.next_frame(&mut rgba).ok()?;
        Some(IconData { width: info.width, height: info.height, rgba })
    };
    read().unwrap_or_default()
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
    match args.first().map(String::as_str) {
        Some("--version") => {
            println!("zipwright {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Some("--help" | "-h") => {
            println!("{HELP}");
            return ExitCode::SUCCESS;
        }
        // For the pictures of this project and its tests. Not a part of what the program promises.
        Some("--script") => {
            return match shot::run(&args) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("{e}");
                    ExitCode::FAILURE
                }
            };
        }
        Some(how @ ("--register" | "--unregister")) => {
            return match if how == "--register" { standard::add() } else { standard::remove() } {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("{e}");
                    ExitCode::FAILURE
                }
            };
        }
        Some("--unpack" | "--pack") => {}
        Some(other) if other.starts_with("--") => {
            eprintln!("zipwright does not know {other:?}.\n\n{HELP}");
            return ExitCode::from(2);
        }
        _ => {}
    }
    let how = args.first().filter(|a| a.starts_with("--")).cloned();
    let mut files: Vec<PathBuf> = std::env::args_os().skip(if how.is_some() { 2 } else { 1 }).map(PathBuf::from).collect();
    let pack = how.as_deref() == Some("--pack");
    if pack {
        match standard::together(files) {
            Some(all) => files = all,
            None => return ExitCode::SUCCESS,
        }
    }
    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title("Zipwright")
            .with_app_id("io.github.diellirexhaj.zipwright")
            .with_icon(icon())
            .with_inner_size([1120.0, 720.0])
            .with_min_inner_size([860.0, 560.0]),
        centered: true,
        ..Default::default()
    };
    let ran = eframe::run_native(
        "Zipwright",
        options,
        Box::new(move |cc| {
            theme::install(&cc.egui_ctx);
            let mut desk = Desk::new(&cc.egui_ctx);
            if pack {
                desk.take_to_pack(files);
            } else {
                desk.at_once = how.is_some();
                desk.take(files);
            }
            Ok(Box::new(App(desk)))
        }),
    );
    match ran {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("The window could not be opened: {e}");
            ExitCode::FAILURE
        }
    }
}

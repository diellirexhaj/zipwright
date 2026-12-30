//! Zipwright as a program that Windows knows: for opening archives, and in the menu of the right
//! mouse button. Everything is only for this user and can be taken back.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

#[cfg(windows)]
mod registry {
    use windows_registry::CURRENT_USER;
    use windows_sys::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify};

    const CLASSES: &str = r"Software\Classes";
    const OWN: &str = r"Software\Zipwright";
    const PATHS: &str = r"Software\Microsoft\Windows\CurrentVersion\App Paths\zipwright.exe";
    const KINDS: [(&str, &str); 3] = [("zip", "Zip archive"), ("rar", "RAR archive"), ("7z", "7z archive")];

    fn set(key: &str, name: &str, value: &str) -> Result<(), String> {
        CURRENT_USER.create(key).and_then(|k| k.set_string(name, value)).map_err(|e| format!("{key}: {e}"))
    }

    fn told() {
        // SAFETY: with this event both places may be empty.
        unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED as i32, SHCNF_IDLIST, std::ptr::null(), std::ptr::null()) }
    }

    pub fn add() -> Result<(), String> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let exe = exe.to_str().ok_or("The folder of the program has a name that Windows cannot store")?;
        let run = |how: &str| format!("\"{exe}\" {how}\"%1\"");
        let icon = format!("\"{exe}\",0");
        let capable = format!(r"{OWN}\Capabilities");
        set(&capable, "ApplicationName", "Zipwright")?;
        set(&capable, "ApplicationDescription", "Opens zip, RAR and 7z archives and packs zip files")?;
        set(&capable, "ApplicationIcon", &icon)?;
        set(r"Software\RegisteredApplications", "Zipwright", &capable)?;
        set(PATHS, "", exe)?;
        let app = format!(r"{CLASSES}\Applications\zipwright.exe");
        set(&app, "FriendlyAppName", "Zipwright")?;
        set(&format!(r"{app}\shell\open\command"), "", &run(""))?;
        for (kind, name) in KINDS {
            let id = format!("Zipwright.{kind}");
            set(&format!(r"{CLASSES}\{id}"), "", name)?;
            set(&format!(r"{CLASSES}\{id}\DefaultIcon"), "", &icon)?;
            set(&format!(r"{CLASSES}\{id}\shell\open\command"), "", &run(""))?;
            set(&format!(r"{app}\SupportedTypes"), &format!(".{kind}"), "")?;
            set(&format!(r"{CLASSES}\.{kind}\OpenWithProgids"), &id, "")?;
            set(&format!(r"{capable}\FileAssociations"), &format!(".{kind}"), &id)?;
            // Counts only for a kind of file that the user has not chosen a program for.
            let ext = format!(r"{CLASSES}\.{kind}");
            let there = CURRENT_USER.open(&ext).and_then(|k| k.get_string("")).unwrap_or_default();
            if there.is_empty() {
                set(&ext, "", &id)?;
            }
            menu(&format!(r"{CLASSES}\SystemFileAssociations\.{kind}\shell\ZipwrightUnpack"), "Unpack with Zipwright", &icon, &run("--unpack "))?;
        }
        for all in ["*", "Directory"] {
            menu(&format!(r"{CLASSES}\{all}\shell\ZipwrightPack"), "Pack with Zipwright…", &icon, &run("--pack "))?;
        }
        told();
        Ok(())
    }

    fn menu(key: &str, words: &str, icon: &str, run: &str) -> Result<(), String> {
        set(key, "MUIVerb", words)?;
        set(key, "Icon", icon)?;
        // Also with many files at once
        set(key, "MultiSelectModel", "Player")?;
        set(&format!(r"{key}\command"), "", run)
    }

    pub fn remove() -> Result<(), String> {
        let gone = |key: &str| drop(CURRENT_USER.remove_tree(key));
        let value = |key: &str, name: &str| drop(CURRENT_USER.options().read().write().open(key).and_then(|k| k.remove_value(name)));
        for (kind, _) in KINDS {
            let id = format!("Zipwright.{kind}");
            let ext = format!(r"{CLASSES}\.{kind}");
            if CURRENT_USER.open(&ext).and_then(|k| k.get_string("")).is_ok_and(|v| v == id) {
                value(&ext, "");
            }
            value(&format!(r"{ext}\OpenWithProgids"), &id);
            gone(&format!(r"{CLASSES}\{id}"));
            gone(&format!(r"{CLASSES}\SystemFileAssociations\.{kind}\shell\ZipwrightUnpack"));
        }
        for all in ["*", "Directory"] {
            gone(&format!(r"{CLASSES}\{all}\shell\ZipwrightPack"));
        }
        gone(&format!(r"{CLASSES}\Applications\zipwright.exe"));
        gone(PATHS);
        value(r"Software\RegisteredApplications", "Zipwright");
        gone(OWN);
        told();
        Ok(())
    }
}

#[cfg(windows)]
pub use registry::{add, remove};

#[cfg(not(windows))]
pub fn add() -> Result<(), String> {
    Err("This is only possible on Windows".into())
}

#[cfg(not(windows))]
pub fn remove() -> Result<(), String> {
    add()
}

/// The Explorer starts the program once for every file that is picked. They all leave their file in
/// one folder, and the first one takes them together. The others get nothing and end.
pub fn together(files: Vec<PathBuf>) -> Option<Vec<PathBuf>> {
    gather(&std::env::temp_dir().join("zipwright-pack"), files, Duration::from_millis(500))
}

fn gather(at: &Path, files: Vec<PathBuf>, quiet: Duration) -> Option<Vec<PathBuf>> {
    if files.is_empty() || std::fs::create_dir_all(at).is_err() {
        return Some(files);
    }
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_nanos();
    let words: Vec<String> = files.iter().map(|f| f.to_string_lossy().into_owned()).collect();
    let own = at.join(format!("{now:040}-{}.txt", std::process::id()));
    // Written under another name first, so that nobody reads half of it
    let draft = own.with_extension("new");
    if std::fs::write(&draft, words.join("\n")).and_then(|()| std::fs::rename(&draft, &own)).is_err() {
        return Some(files);
    }
    let first = at.join("first");
    let old = |p: &Path| p.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|e| e > Duration::from_secs(20)));
    if old(&first) {
        // One that crashed
        let _ = std::fs::remove_file(&first);
    }
    if std::fs::File::create_new(&first).is_err() {
        return None;
    }
    let all = || -> Vec<PathBuf> {
        let mut v: Vec<_> =
            std::fs::read_dir(at).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "txt")).collect();
        v.sort();
        v
    };
    let mut n = 0;
    loop {
        std::thread::sleep(quiet);
        let m = all().len();
        if m == n {
            break;
        }
        n = m;
    }
    let mut out = Vec::new();
    for p in all() {
        let lost = old(&p);
        if let Ok(t) = std::fs::read_to_string(&p)
            && !lost
        {
            out.extend(t.lines().map(PathBuf::from));
        }
        let _ = std::fs::remove_file(p);
    }
    let _ = std::fs::remove_file(first);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_gets_all() {
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path().join("x");
        let got: Vec<_> = std::thread::scope(|s| {
            let all: Vec<_> = (0..20)
                .map(|i| {
                    let at = &at;
                    s.spawn(move || {
                        std::thread::sleep(Duration::from_millis(i * 7));
                        gather(at, vec![format!("file {i}").into()], Duration::from_millis(500))
                    })
                })
                .collect();
            all.into_iter().filter_map(|t| t.join().unwrap()).collect()
        });
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].len(), 20);
        assert_eq!(std::fs::read_dir(at).unwrap().count(), 0);
    }
}

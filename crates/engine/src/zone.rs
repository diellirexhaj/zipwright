//! Windows remembers which files came from the internet and warns before it starts them. What comes
//! out of such an archive has to keep that mark.

use std::path::Path;

const MARK: &[u8] = b"[ZoneTransfer]\r\nZoneId=3\r\n";
/// Files that can do something when they are opened
const RISKY: &[&str] = &[
    "exe", "com", "scr", "msi", "msix", "msp", "appx", "bat", "cmd", "ps1", "psm1", "vbs", "vbe", "js", "jse", "wsf", "wsh", "hta", "cpl", "dll", "sys", "lnk",
    "url", "reg", "inf", "jar", "pif", "scf", "chm", "msc", "iso", "img", "vhd", "vhdx", "zip", "rar", "7z", "cab", "doc", "docm", "docx", "dotm", "rtf",
    "xls", "xlsm", "xlsx", "xlsb", "xlam", "ppt", "pptm", "pptx", "ppam", "one", "pdf",
];

fn stream(p: &Path) -> std::path::PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(":Zone.Identifier");
    s.into()
}

/// Whether a file came from the internet or another place that is not trusted
pub fn marked(p: &Path) -> bool {
    cfg!(windows)
        && std::fs::read(stream(p)).is_ok_and(|b| {
            let s = String::from_utf8_lossy(&b);
            s.lines().filter_map(|l| l.trim().strip_prefix("ZoneId=")).any(|z| z.trim().parse::<u8>().is_ok_and(|z| z >= 3))
        })
}

/// Not every file system can hold it. That is no reason to fail.
pub fn mark(p: &Path) {
    let risky = p.extension().is_some_and(|x| RISKY.iter().any(|r| x.eq_ignore_ascii_case(r)));
    if cfg!(windows) && risky {
        let _ = std::fs::write(stream(p), MARK);
    }
}

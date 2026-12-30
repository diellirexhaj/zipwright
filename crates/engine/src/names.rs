//! Names from an archive are not to be trusted: they must stay inside the target folder and be
//! possible on this system. What does not fit is changed, never left out.

/// The upper half of code page 437, which old zip files use for names
const CP437: &str = "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜ¢£¥₧ƒáíóúñÑªº¿⌐¬½¼¡«»░▒▓│┤╡╢╖╕╣║╗╝╜╛┐└┴┬├─┼╞╟╚╔╩╦╠═╬╧╨╤╥╙╘╒╓╫╪┘┌█▄▌▐▀αßΓπΣσµτΦΘΩδ∞φε∩≡±≥≤⌠⌡÷≈°∙·√ⁿ²■\u{a0}";

pub fn decode(raw: &[u8], utf8: bool) -> String {
    match std::str::from_utf8(raw) {
        // Many programs write UTF-8 without saying so.
        Ok(s) => s.to_string(),
        Err(_) if utf8 => String::from_utf8_lossy(raw).into_owned(),
        Err(_) => {
            let table: Vec<char> = CP437.chars().collect();
            raw.iter().map(|&b| if b < 128 { b as char } else { table[b as usize - 128] }).collect()
        }
    }
}

fn reserved(part: &str) -> bool {
    let stem = part.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || (stem.chars().count() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.ends_with(|c: char| c.is_ascii_digit() || "¹²³".contains(c)))
}

fn safe_part(part: &str, windows: bool) -> String {
    if part == ".." {
        return "__".into();
    }
    let mut out: String = part.chars().map(|c| if c == '\0' || (windows && (c < ' ' || "<>:\"|?*".contains(c))) { '_' } else { c }).collect();
    if windows {
        if out.ends_with(['.', ' ']) {
            out.pop();
            out.push('_');
        }
        if reserved(&out) {
            out.insert(0, '_');
        }
    }
    out
}

/// The parts of a path below the target folder. Empty if nothing is left of it.
pub fn safe(name: &str) -> Vec<String> {
    safe_for(name, cfg!(windows))
}

fn safe_for(name: &str, windows: bool) -> Vec<String> {
    name.split(['/', '\\']).filter(|p| !p.is_empty() && *p != ".").map(|p| safe_part(p, windows)).collect()
}

/// Two names with the same key are the same file on this system.
pub fn key(parts: &[String]) -> String {
    let s = parts.join("/");
    if cfg!(any(windows, target_os = "macos")) { s.to_lowercase() } else { s }
}

/// "a/photo.jpg" with 2 becomes "a/photo (2).jpg"
pub fn numbered(parts: &[String], n: usize) -> Vec<String> {
    let mut out = parts.to_vec();
    if let Some(last) = out.last_mut() {
        let at = last.rfind('.').filter(|&i| i > 0).unwrap_or(last.len());
        last.insert_str(at, &format!(" ({n})"));
    }
    out
}

/// Whether a link at `from` that says `target` stays inside the target folder
#[cfg_attr(windows, allow(dead_code))]
pub fn link_stays_inside(from: &[String], target: &str) -> bool {
    if target.is_empty() || target.starts_with('/') || target.contains('\0') {
        return false;
    }
    let mut depth = from.len() as i64 - 1;
    for p in target.split('/') {
        match p {
            "" | "." => {}
            ".." => depth -= 1,
            _ => depth += 1,
        }
        if depth < 0 {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_escapes() {
        for (name, windows, unix) in [
            ("../../etc/passwd", "__/__/etc/passwd", "__/__/etc/passwd"),
            ("/abs/file", "abs/file", "abs/file"),
            ("C:\\Windows\\x.dll", "C_/Windows/x.dll", "C:/Windows/x.dll"),
            ("\\\\server\\share", "server/share", "server/share"),
            ("a/./b//c", "a/b/c", "a/b/c"),
            ("file.txt:stream", "file.txt_stream", "file.txt:stream"),
            ("con", "_con", "con"),
            ("NUL.txt", "_NUL.txt", "NUL.txt"),
            ("com1.log", "_com1.log", "com1.log"),
            ("end. ", "end._", "end. "),
            ("...", ".._", "..."),
        ] {
            assert_eq!(safe_for(name, true).join("/"), windows, "{name}");
            assert_eq!(safe_for(name, false).join("/"), unix, "{name}");
        }
    }

    #[test]
    fn links() {
        let from = vec!["a".to_string(), "b".into(), "link".into()];
        assert!(link_stays_inside(&from, "../x"));
        assert!(link_stays_inside(&from, "../../x"));
        assert!(!link_stays_inside(&from, "../../../x"));
        assert!(!link_stays_inside(&from, "c/../../../../x/y"));
        assert!(!link_stays_inside(&from, "/etc"));
    }

    #[test]
    fn old_names() {
        assert_eq!(CP437.chars().count(), 128);
        assert_eq!(decode(&[b'M', 0x81, b'n'], false), "Mün");
        assert_eq!(numbered(&["a".into(), "p.tar.gz".into()], 2), ["a", "p.tar (2).gz"]);
    }
}

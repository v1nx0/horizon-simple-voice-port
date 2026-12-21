//! Java-properties config files, shared by the server and client mods (keep both copies identical).

use std::collections::HashMap;
use std::path::Path;


/// One entry of a properties file: key, default text, comment lines.
pub struct Entry {
    pub key: &'static str,
    pub default: String,
    pub comments: &'static [&'static str],
}

/// A config file's text, empty when there is none yet. Bytes that aren't UTF-8 are read as
/// Latin-1, Java's old encoding for these files.
pub fn read(path: &Path) -> std::io::Result<String> {
    match std::fs::read(path) {
        Ok(b) => Ok(String::from_utf8(b).unwrap_or_else(|e| e.as_bytes().iter().map(|&b| b as char).collect())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e),
    }
}

pub fn load(path: &Path, header: &[String], entries: &[Entry]) -> HashMap<&'static str, String> {
    let text = read(path);
    let existing = text.as_deref().map(parse_properties).unwrap_or_default();
    let mut out = String::new();
    for h in header {
        out += &format!("# {h}\n");
    }
    let mut values = HashMap::new();
    for e in entries {
        let v = existing.get(e.key).cloned().unwrap_or_else(|| e.default.clone());
        for c in e.comments {
            out += &format!("# {c}\n");
        }
        out += &format!("{}={}\n", e.key, escape(&v));
        values.insert(e.key, v);
    }
    if let Err(e) = text {
        log::warn!("Can't read config {}, using defaults and leaving it as it is: {e}", path.display());
        return values;
    }
    // Rewrite so new keys and comments appear, like ConfigBuilder does on load.
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Err(e) = std::fs::write(path, out) {
        log::warn!("Failed to save config {}: {e}", path.display());
    }
    values
}

/// Changes one saved value in place, keeping the file's comments and order.
pub fn set(path: &Path, key: &str, value: &str) {
    let text = match read(path) {
        Ok(t) => t,
        Err(e) => return log::warn!("Can't read config {}, so {key} was not saved: {e}", path.display()),
    };
    let line = format!("{key}={}", escape(value));
    let is_key = |l: &str| {
        let l = l.trim_start();
        !l.starts_with(['#', '!']) && l.find(['=', ':']).is_some_and(|i| unescape(l[..i].trim()) == key)
    };
    let mut lines: Vec<&str> = text.lines().collect();
    match lines.iter().position(|l| is_key(l)) {
        Some(i) => lines[i] = &line,
        None => lines.push(&line),
    }
    if let Err(e) = std::fs::write(path, lines.join("\n") + "\n") {
        log::warn!("Failed to save config {}: {e}", path.display());
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_java_unicode_escapes() {
        let v = |t: &str| super::parse_properties(&format!("k={t}"))["k"].clone();
        assert_eq!(v(r"acci\u00f3n \u4F60\u597d"), "acción 你好");
        assert_eq!(v(r"\uD83D\uDE00!"), "😀!");
        // Not escapes: a hand-written path, a cut-off code, and an escaped backslash.
        assert_eq!((v(r"C:\users"), v(r"\u00"), v(r"\\u00f3"), v(r"\uéa")), ("C:users".into(), "u00".into(), r"\u00f3".into(), "uéa".into()));
        // Half an emoji can't be shown, but what follows it stays.
        assert_eq!((v(r"\uD83Dx"), v(r"\uD83D\u0041"), v(r"\uD83D\n")), ("\u{FFFD}x".into(), "\u{FFFD}A".into(), "\u{FFFD}\n".into()));
    }

    #[test]
    fn set_replaces_one_value_and_keeps_comments() {
        let p = std::env::temp_dir().join(format!("props-set-{}.properties", std::process::id()));
        std::fs::write(&p, "# note\nmuted=true\n# muted=x\nother=1\n").unwrap();
        super::set(&p, "muted", "false");
        super::set(&p, "added", "a\\b");
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "# note\nmuted=false\n# muted=x\nother=1\nadded=a\\\\b\n");
        assert_eq!(super::parse_properties(&std::fs::read_to_string(&p).unwrap())["added"], "a\\b");
        let _ = std::fs::remove_file(p);
    }
}

/// Java Properties lines: `key=value` or `key:value`, `#`/`!` comments, backslash escapes.
pub fn parse_properties(text: &str) -> HashMap<String, String> {
    text.lines()
        .map(str::trim_start)
        .filter(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with('!'))
        .filter_map(|l| {
            let i = l.find(['=', ':'])?;
            Some((unescape(l[..i].trim()), unescape(l[i + 1..].trim_start())))
        })
        .collect()
}

fn escape(v: &str) -> String {
    v.replace('\\', "\\\\").replace('\n', "\\n")
}

/// The four hex digits after `\u`; takes nothing when they aren't.
fn utf16_unit(it: &mut std::str::Chars) -> Option<u16> {
    let hex = it.as_str().get(..4).filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit()))?;
    *it = it.as_str()[4..].chars();
    u16::from_str_radix(hex, 16).ok()
}

fn unescape(v: &str) -> String {
    let mut out = String::new();
    let mut it = v.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            // Java writes other alphabets as UTF-16 units in hex, two of them for an emoji.
            Some('u') => match utf16_unit(&mut it) {
                Some(first) => {
                    let mut units = vec![first];
                    let mut ahead = it.clone();
                    if (0xD800..0xDC00).contains(&first) && ahead.next() == Some('\\') && ahead.next() == Some('u') {
                        if let Some(second) = utf16_unit(&mut ahead) {
                            units.push(second);
                            it = ahead;
                        }
                    }
                    out += &String::from_utf16_lossy(&units);
                }
                None => out.push('u'),
            },
            Some(o) => out.push(o),
            None => {}
        }
    }
    out
}

pub fn int(v: &HashMap<&str, String>, k: &str, def: i32, min: i32, max: i32) -> i32 {
    v[k].trim().parse::<i32>().ok().filter(|x| (min..=max).contains(x)).unwrap_or(def)
}

pub fn dbl(v: &HashMap<&str, String>, k: &str, def: f64, min: f64, max: f64) -> f64 {
    v[k].trim().parse::<f64>().ok().filter(|x| (min..=max).contains(x)).unwrap_or(def)
}

pub fn boolean(v: &HashMap<&str, String>, k: &str, def: bool) -> bool {
    v[k].trim().parse().unwrap_or(def)
}

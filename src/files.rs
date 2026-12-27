use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

pub fn path(root: &Path, p: &str) -> PathBuf {
    root.join(p.trim_start_matches('/'))
}

pub fn atomic_write(path: &Path, data: &str) -> io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let mode = fs::metadata(path)
        .map(|m| m.permissions().mode() & 0o7777)
        .unwrap_or(0o644);
    let tmp = dir.join(format!(
        ".{}.settingsd.{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("tmp"),
        std::process::id()
    ));
    let result = write_new(&tmp, data, mode).and_then(|()| fs::rename(&tmp, path));
    if result.is_err() {
        remove(&tmp)?;
    }
    result
}

fn write_new(path: &Path, data: &str, mode: u32) -> io::Result<()> {
    let mut f = fs::File::create(path)?;
    f.write_all(data.as_bytes())?;
    f.set_permissions(fs::Permissions::from_mode(mode))?;
    f.sync_all()
}

/// Remove a file that may not exist.
pub fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(io::Error::new(
            e.kind(),
            format!("cannot remove {}: {e}", path.display()),
        )),
        _ => Ok(()),
    }
}

/// The text of a file, or "" if it is missing or cannot be read. Never write
/// a file back from this; use `read_existing` for that.
pub fn read(path: &Path) -> String {
    read_existing(path).unwrap_or_default()
}

/// The text of a file, or "" only if it does not exist.
pub fn read_existing(path: &Path) -> io::Result<String> {
    match fs::read_to_string(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(io::Error::new(
            e.kind(),
            format!("cannot read {}: {e}", path.display()),
        )),
        text => text,
    }
}

/// What a backslash escapes inside double quotes, in a shell.
const ESCAPED: [char; 4] = ['\\', '"', '$', '`'];

fn unquote(v: &str) -> String {
    let v = v.trim();
    if let Some(inner) = v.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')) {
        return inner.to_string();
    }
    let Some(inner) = v.strip_prefix('"').and_then(|v| v.strip_suffix('"')) else {
        return v.to_string();
    };
    let mut out = String::new();
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        match chars.next_if(|next| c == '\\' && ESCAPED.contains(next)) {
            Some(escaped) => out.push(escaped),
            None => out.push(c),
        }
    }
    out
}

fn quote(v: &str) -> String {
    if v.chars()
        .all(|c| c.is_ascii_alphanumeric() || "._-/:@+,".contains(c))
    {
        return v.to_string();
    }
    let mut out = String::from('"');
    for c in v.chars() {
        if ESCAPED.contains(&c) {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

fn assignment(line: &str) -> Option<(&str, &str, &str)> {
    let l = line.trim();
    if l.starts_with('#') {
        return None;
    }
    let (prefix, rest) = match l.strip_prefix("export ") {
        Some(r) => ("export ", r.trim_start()),
        None => ("", l),
    };
    let (k, v) = rest.split_once('=')?;
    Some((prefix, k.trim(), v))
}

/// False for a quoted value that continues on the next line.
fn quotes_balanced(v: &str) -> bool {
    let v = v.trim();
    if let Some(rest) = v.strip_prefix('\'') {
        return rest.ends_with('\'');
    }
    let Some(rest) = v.strip_prefix('"') else {
        return true;
    };
    // An odd number of backslashes escapes the last quote.
    rest.strip_suffix('"')
        .is_some_and(|inner| (inner.len() - inner.trim_end_matches('\\').len()) % 2 == 0)
}

pub fn env_get(path: &Path, key: &str) -> Option<String> {
    let mut found = None;
    for line in read(path).lines() {
        if let Some((_, k, v)) = assignment(line) {
            if k == key {
                found = Some(unquote(v));
            }
        }
    }
    found
}

/// Set (Some) or remove (None) KEY in a shell-style KEY=VALUE file.
/// Returns Ok(true) if the file content changed.
pub fn env_set(path: &Path, key: &str, value: Option<&str>) -> io::Result<bool> {
    env_set_all(path, &[(key, value)])
}

/// Make all changes in one write, or none of them.
pub fn env_set_all(path: &Path, changes: &[(&str, Option<&str>)]) -> io::Result<bool> {
    let old = read_existing(path)?;
    let mut new = old.clone();
    for (key, value) in changes {
        new = with_value(&new, key, *value)
            .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))?;
    }
    if new == old {
        return Ok(false);
    }
    atomic_write(path, &new)?;
    Ok(true)
}

/// Only uncommented assignments are replaced; a missing key is appended.
fn with_value(old: &str, key: &str, value: Option<&str>) -> io::Result<String> {
    if value.is_some_and(|v| v.contains(char::is_control)) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("Invalid value for {key}"),
        ));
    }
    let mut out = Vec::new();
    let mut done = false;
    for line in old.lines() {
        let hit = assignment(line).filter(|(_, k, _)| *k == key);
        if let Some((prefix, _, raw)) = hit {
            if !quotes_balanced(raw) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{key} is not a simple assignment"),
                ));
            }
            if let (Some(v), false) = (value, done) {
                out.push(format!("{prefix}{key}={}", quote(v)));
                done = true;
            }
        } else {
            out.push(line.to_string());
        }
    }
    if let (Some(v), false) = (value, done) {
        out.push(format!("{}={}", key, quote(v)));
    }
    let mut new = out.join("\n");
    if !new.is_empty() {
        new.push('\n');
    }
    Ok(new)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_roundtrip() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("rc.conf");
        fs::write(&p, "#KEYMAP=\"us\"\nKEYMAP=no\nFOO=bar\n").unwrap();
        assert_eq!(env_get(&p, "KEYMAP").as_deref(), Some("no"));
        assert!(env_set(&p, "KEYMAP", Some("de-latin1")).unwrap());
        assert_eq!(read(&p), "#KEYMAP=\"us\"\nKEYMAP=de-latin1\nFOO=bar\n");
        assert!(!env_set(&p, "KEYMAP", Some("de-latin1")).unwrap());
        env_set(&p, "PRETTY", Some("My Laptop \"x\"")).unwrap();
        assert_eq!(env_get(&p, "PRETTY").as_deref(), Some("My Laptop \"x\""));
        env_set(&p, "KEYMAP", None).unwrap();
        assert_eq!(env_get(&p, "KEYMAP"), None);
    }

    #[test]
    fn env_handles_export_and_refuses_multiline() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("rc.conf");
        fs::write(&p, "export KEYMAP=us\n").unwrap();
        assert_eq!(env_get(&p, "KEYMAP").as_deref(), Some("us"));
        env_set(&p, "KEYMAP", Some("de")).unwrap();
        assert_eq!(read(&p), "export KEYMAP=de\n");
        fs::write(&p, "KEYMAP=\"a\nb\"\n").unwrap();
        assert!(env_set(&p, "KEYMAP", Some("de")).is_err());
        assert_eq!(read(&p), "KEYMAP=\"a\nb\"\n");
    }

    #[test]
    fn env_set_creates_file() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("sub/machine-info");
        env_set(&p, "CHASSIS", Some("laptop")).unwrap();
        assert_eq!(read(&p), "CHASSIS=laptop\n");
    }

    #[test]
    fn env_set_leaves_a_file_it_cannot_read() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("rc.conf");
        let old = b"# caf\xe9\nTIMEZONE=UTC\nHARDWARECLOCK=UTC\n";
        fs::write(&p, old).unwrap();
        assert!(env_set(&p, "KEYMAP", Some("us")).is_err());
        assert_eq!(fs::read(&p).unwrap(), old);
    }

    #[test]
    fn a_shell_reads_back_exactly_what_was_set() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("machine-info");
        for value in [
            "plain",
            "two words",
            "a \"quoted\" word",
            "$(echo injected)",
            "`echo injected`",
            "$HOME",
            "back\\slash \\$x",
            "ends in \\",
            "it's",
        ] {
            env_set(&p, "A", Some(value)).unwrap();
            assert_eq!(env_get(&p, "A").as_deref(), Some(value));
            let out = std::process::Command::new("sh")
                .args(["-c", ". \"$1\"; printf %s \"$A\"", "sh"])
                .arg(&p)
                .output()
                .unwrap();
            assert_eq!(String::from_utf8(out.stdout).unwrap(), value);
        }
    }

    #[test]
    fn control_characters_are_refused() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("machine-info");
        for value in ["a\nCHASSIS=vm", "a\0", "a\r"] {
            assert!(env_set(&p, "A", Some(value)).is_err());
            assert!(!p.exists());
        }
    }

    #[test]
    fn single_quotes_are_literal() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("rc.conf");
        fs::write(&p, "A='a\\\\b\\'\n").unwrap();
        assert_eq!(env_get(&p, "A").as_deref(), Some("a\\\\b\\"));
        env_set(&p, "A", Some("c")).unwrap();
        assert_eq!(read(&p), "A=c\n");
    }
}

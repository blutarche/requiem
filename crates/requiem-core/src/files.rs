//! Files a user keeps: the queue, saved pages, window preferences, sign-ins.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Replaces `path` with `bytes`.
///
/// A reader sees the previous contents or the new ones, never a prefix of the write. The
/// file is mode `0600`. `File::create` and `fs::write` use mode `0666` masked by the umask,
/// so with the usual umask `022` every account on the machine can read them.
///
/// The parent directory is created if it is missing, mode `0700`. A directory that already
/// exists is left as it is: an override may name a directory this process must not chmod.
pub fn replace_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) else {
        return Err(io::Error::other("path has no parent"));
    };
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    let tmp = temp_path(path);
    let result = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|mut f| {
            f.write_all(bytes)?;
            f.sync_all()
        })
        .and_then(|()| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

fn temp_path(path: &Path) -> PathBuf {
    let mut name = std::ffi::OsString::from(".");
    name.push(path.file_name().unwrap_or(std::ffi::OsStr::new("file")));
    name.push(".");
    name.push(std::process::id().to_string());
    name.push(".");
    name.push(TMP_SEQ.fetch_add(1, Ordering::Relaxed).to_string());
    name.push(".tmp");
    path.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!(
                "requiem-files-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_kept_file_is_owner_only_and_replaced_whole() {
        let dir = TempDir::new();
        let path = dir.0.join("requiem/state.json");
        replace_private(&path, b"one").unwrap();
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(path.parent().unwrap()), 0o700);
        replace_private(&path, b"two").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"two");
        assert_eq!(mode(&path), 0o600);
        let names: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["state.json"]);
    }

    #[test]
    fn an_existing_directory_is_left_as_it_was() {
        let dir = TempDir::new();
        let parent = dir.0.join("loose");
        fs::create_dir(&parent).unwrap();
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o755)).unwrap();
        let path = parent.join("window.conf");
        replace_private(&path, b"appearance=dark\n").unwrap();
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(&parent), 0o755);
    }

    #[test]
    fn a_failed_replace_leaves_the_previous_file_and_no_temp() {
        let dir = TempDir::new();
        let parent = dir.0.join("requiem");
        let path = parent.join("state.json");
        replace_private(&path, b"old").unwrap();
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o500)).unwrap();
        assert!(replace_private(&path, b"new").is_err());
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"old");
        let names: Vec<_> = fs::read_dir(&parent)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["state.json"]);
    }

    /// `fs::write` and `File::create` in code that ships, outside `#[cfg(test)]`.
    ///
    /// Window preferences were `fs::write` until c2fb438, so with umask `022` other
    /// accounts could read a pinned playlist. The queue file has been `File::create`
    /// since 2256b5a. Both belong in [`replace_private`].
    #[test]
    fn kept_files_are_not_written_with_fs_write_or_file_create() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut misses = Vec::new();
        for path in rust_files(&root.join("crates")) {
            let rel = path
                .strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if ALLOWED.contains(&rel.as_str()) || is_test_only(&path) {
                continue;
            }
            let src = fs::read_to_string(&path).unwrap();
            for (line, call) in calls(&src) {
                misses.push(format!(
                    "{rel}:{line}: `{call}` writes a kept file as the umask allows, so other \
                     accounts can read it (window.conf until c2fb438; the queue file since \
                     2256b5a).\nWrite it with requiem_core::replace_private, which makes the \
                     file mode 0600 and replaces it whole.\nA snapshot path the caller named, \
                     a release artifact, or the artwork cache is not a kept file: add that \
                     path to ALLOWED with the reason."
                ));
            }
        }
        assert!(misses.is_empty(), "\n{}\n", misses.join("\n\n"));
    }

    /// Not files Requiem keeps for the user.
    const ALLOWED: &[&str] = &[
        // Downloaded cover bytes in the cache directory.
        "crates/requiem-macos/src/art.rs",
        // A PNG path the caller passed to `--snapshot`.
        "crates/requiem-gui/src/app/snapshot.rs",
        "crates/requiem-macos/src/macos/mod.rs",
        // Manifest, signature and archive the release command was asked to write.
        "crates/requiem-update/src/bin/requiem-release.rs",
    ];

    fn is_test_only(path: &Path) -> bool {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        name == "tests.rs"
            || name.ends_with("_tests.rs")
            || path.components().any(|c| c.as_os_str() == "tests")
    }

    fn rust_files(dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut stack = vec![dir.to_owned()];
        while let Some(dir) = stack.pop() {
            let entries = match fs::read_dir(&dir) {
                Ok(e) => e,
                Err(_) => continue,
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    out.push(path);
                }
            }
        }
        out
    }

    fn calls(src: &str) -> Vec<(usize, &'static str)> {
        let mut hits = Vec::new();
        for (n, line) in visible_code(src).lines().enumerate() {
            if let Some(call) = forbidden(line) {
                hits.push((n + 1, call));
            }
        }
        hits
    }

    fn forbidden(line: &str) -> Option<&'static str> {
        let write = line.find("fs::write(");
        let create = line.find("File::create(");
        match (write, create) {
            (Some(w), Some(c)) if w <= c => Some("fs::write("),
            (Some(_), Some(_)) => Some("File::create("),
            (Some(_), None) => Some("fs::write("),
            (None, Some(_)) => Some("File::create("),
            (None, None) => None,
        }
    }

    /// Code that ships: comments, strings and `#[cfg(test)]` items are blanked, and
    /// newlines stay so a hit's line number is the source line.
    fn visible_code(src: &str) -> String {
        let b = src.as_bytes();
        let mut out = vec![b' '; b.len()];
        let mut i = 0;
        let mut lex = Lex::Code;
        while i < b.len() {
            if b[i] == b'\n' {
                out[i] = b'\n';
            }
            match lex {
                Lex::LineComment => {
                    if b[i] == b'\n' {
                        lex = Lex::Code;
                    }
                    i += 1;
                }
                Lex::BlockComment => {
                    if b[i] == b'*' && i + 1 < b.len() && b[i + 1] == b'/' {
                        i += 2;
                        lex = Lex::Code;
                    } else {
                        i += 1;
                    }
                }
                Lex::String => {
                    if b[i] == b'\\' && i + 1 < b.len() {
                        i += 2;
                    } else if b[i] == b'"' {
                        i += 1;
                        lex = Lex::Code;
                    } else {
                        i += 1;
                    }
                }
                Lex::Char => {
                    if b[i] == b'\\' && i + 1 < b.len() {
                        i += 2;
                    } else if b[i] == b'\'' {
                        i += 1;
                        lex = Lex::Code;
                    } else {
                        i += 1;
                    }
                }
                Lex::Raw { hashes } => {
                    if b[i] == b'"' && has_hashes(&b[i + 1..], hashes) {
                        i += 1 + hashes;
                        lex = Lex::Code;
                    } else {
                        i += 1;
                    }
                }
                Lex::Code => {
                    if b[i] == b'/' && i + 1 < b.len() && b[i + 1] == b'/' {
                        lex = Lex::LineComment;
                        i += 2;
                        continue;
                    }
                    if b[i] == b'/' && i + 1 < b.len() && b[i + 1] == b'*' {
                        lex = Lex::BlockComment;
                        i += 2;
                        continue;
                    }
                    if is_test_attr(b, i) {
                        let end = end_of_item(b, i);
                        for k in i..end {
                            if b[k] == b'\n' {
                                out[k] = b'\n';
                            }
                        }
                        i = end;
                        continue;
                    }
                    if let Some((start, hashes)) = raw_string(b, i) {
                        lex = Lex::Raw { hashes };
                        i = start;
                        continue;
                    }
                    if b[i] == b'"' {
                        lex = Lex::String;
                        i += 1;
                        continue;
                    }
                    if b[i] == b'\'' && looks_like_char(b, i) {
                        lex = Lex::Char;
                        i += 1;
                        continue;
                    }
                    out[i] = b[i];
                    i += 1;
                }
            }
        }
        String::from_utf8(out).expect("blanking keeps the source's bytes")
    }

    #[derive(Clone, Copy)]
    enum Lex {
        Code,
        LineComment,
        BlockComment,
        String,
        Char,
        Raw { hashes: usize },
    }

    fn is_test_attr(b: &[u8], i: usize) -> bool {
        let rest = &b[i..];
        rest.starts_with(b"#[cfg(test)]") || rest.starts_with(b"#[cfg(all(test,")
    }

    fn has_hashes(b: &[u8], hashes: usize) -> bool {
        b.len() >= hashes && b[..hashes].iter().all(|c| *c == b'#')
    }

    /// The byte after the opening quote of a raw string that starts at `i`, and how many
    /// hashes close it. `None` when `i` is not the `r` of one.
    fn raw_string(b: &[u8], i: usize) -> Option<(usize, usize)> {
        let rest = &b[i..];
        let off = if rest.starts_with(b"br") || rest.starts_with(b"cr") {
            2
        } else if rest.first() == Some(&b'r') {
            1
        } else {
            return None;
        };
        let mut hashes = 0;
        while rest.get(off + hashes) == Some(&b'#') {
            hashes += 1;
        }
        (rest.get(off + hashes) == Some(&b'"')).then_some((i + off + hashes + 1, hashes))
    }

    fn end_of_item(b: &[u8], attr: usize) -> usize {
        let mut j = skip_attribute(b, attr);
        let mut lex = Lex::Code;
        let mut depth = 0i32;
        let mut seen_brace = false;
        while j < b.len() {
            match lex {
                Lex::LineComment => {
                    if b[j] == b'\n' {
                        lex = Lex::Code;
                    }
                    j += 1;
                }
                Lex::BlockComment => {
                    if b[j] == b'*' && j + 1 < b.len() && b[j + 1] == b'/' {
                        j += 2;
                        lex = Lex::Code;
                    } else {
                        j += 1;
                    }
                }
                Lex::String => {
                    if b[j] == b'\\' && j + 1 < b.len() {
                        j += 2;
                    } else if b[j] == b'"' {
                        j += 1;
                        lex = Lex::Code;
                    } else {
                        j += 1;
                    }
                }
                Lex::Char => {
                    if b[j] == b'\\' && j + 1 < b.len() {
                        j += 2;
                    } else if b[j] == b'\'' {
                        j += 1;
                        lex = Lex::Code;
                    } else {
                        j += 1;
                    }
                }
                Lex::Raw { hashes } => {
                    if b[j] == b'"' && has_hashes(&b[j + 1..], hashes) {
                        j += 1 + hashes;
                        lex = Lex::Code;
                    } else {
                        j += 1;
                    }
                }
                Lex::Code => {
                    if b[j] == b'/' && j + 1 < b.len() && b[j + 1] == b'/' {
                        lex = Lex::LineComment;
                        j += 2;
                        continue;
                    }
                    if b[j] == b'/' && j + 1 < b.len() && b[j + 1] == b'*' {
                        lex = Lex::BlockComment;
                        j += 2;
                        continue;
                    }
                    if let Some((start, hashes)) = raw_string(b, j) {
                        lex = Lex::Raw { hashes };
                        j = start;
                        continue;
                    }
                    if b[j] == b'"' {
                        lex = Lex::String;
                        j += 1;
                        continue;
                    }
                    if b[j] == b'\'' && looks_like_char(b, j) {
                        lex = Lex::Char;
                        j += 1;
                        continue;
                    }
                    match b[j] {
                        b'{' => {
                            depth += 1;
                            seen_brace = true;
                        }
                        b'}' => {
                            depth -= 1;
                            if seen_brace && depth == 0 {
                                return j + 1;
                            }
                        }
                        b';' if depth == 0 && !seen_brace => return j + 1,
                        _ => {}
                    }
                    j += 1;
                }
            }
        }
        j
    }

    /// `'x'` or `'\n'`, as opposed to a lifetime `'a`.
    fn looks_like_char(b: &[u8], i: usize) -> bool {
        match b.get(i + 1) {
            Some(b'\\') => true,
            Some(_) => b.get(i + 2) == Some(&b'\''),
            None => false,
        }
    }

    fn skip_attribute(b: &[u8], i: usize) -> usize {
        let mut j = i;
        let mut depth = 0i32;
        while j < b.len() {
            match b[j] {
                b'[' => depth += 1,
                b']' => {
                    depth -= 1;
                    j += 1;
                    if depth == 0 {
                        return j;
                    }
                    continue;
                }
                _ => {}
            }
            j += 1;
        }
        j
    }

    #[test]
    fn the_check_sees_a_shipped_create_and_not_a_test_or_a_comment() {
        let src = r#"
fn save<'a>(s: &'a str) {
    fs::File::create(&path);
}
#[cfg(test)]
mod tests {
    fn t() { fs::write(&p, b"x"); }
}
// File::create(&old) was the queue file
fn after() {
    let s = "fs::write(";
}
#[cfg(all(test, not(target_os = "macos")))]
mod tests {
    fn t() { std::fs::write(&p, b"y"); }
}
#[cfg(test)]
mod live_tests;
fn tail() {
    std::fs::write(&p, b"z");
}
"#;
        assert_eq!(calls(src), vec![(3, "File::create("), (20, "fs::write(")]);
    }
}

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
    replace_via(path, &temp_path(path), bytes)
}

fn replace_via(path: &Path, tmp: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = parent_dir(path)?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(tmp)?;
    // From here the staging file is ours alone to remove.
    let result = file
        .write_all(bytes)
        .and_then(|()| file.sync_all())
        .and_then(|()| fs::rename(tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

/// `path`'s directory; a bare file name is in the current directory.
fn parent_dir(path: &Path) -> io::Result<&Path> {
    match path.parent() {
        Some(d) if d.as_os_str().is_empty() => Ok(Path::new(".")),
        Some(d) => Ok(d),
        None => Err(io::Error::other("path has no parent")),
    }
}

/// A staging path beside `path`, unique per process and call. It does not embed the
/// destination's name, which may already be at the file system's name-length limit.
fn temp_path(path: &Path) -> PathBuf {
    let name = format!(
        ".rq.{}.{}.tmp",
        std::process::id(),
        TMP_SEQ.fetch_add(1, Ordering::Relaxed)
    );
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

    #[test]
    fn a_bare_file_name_is_in_the_current_directory() {
        assert_eq!(parent_dir(Path::new("state.json")).unwrap(), Path::new("."));
        assert_eq!(
            parent_dir(Path::new("a/state.json")).unwrap(),
            Path::new("a")
        );
        assert!(parent_dir(Path::new("/")).is_err());
    }

    #[test]
    fn an_existing_staging_file_is_not_ours_to_delete() {
        let dir = TempDir::new();
        let path = dir.0.join("state.json");
        let tmp = dir.0.join("staging");
        fs::write(&tmp, b"someone else's").unwrap();
        let err = replace_via(&path, &tmp, b"new").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&tmp).unwrap(), b"someone else's");
        assert!(!path.exists());
    }

    #[test]
    fn a_name_at_the_length_limit_still_saves() {
        let dir = TempDir::new();
        let path = dir.0.join("n".repeat(250));
        fs::write(&path, b"old").unwrap();
        replace_private(&path, b"new").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
    }

    /// `fs::write` and `File::create` in code that ships. Window preferences were
    /// `fs::write` until c2fb438 and the queue file `File::create` until this change, so
    /// with umask `022` other accounts could read them. Use [`replace_private`].
    #[test]
    fn kept_files_are_not_written_with_fs_write_or_file_create() {
        // Not files Requiem keeps: cover art cache, snapshot PNG paths, release artifacts.
        const ALLOWED: [&str; 5] = [
            "/tests.rs",
            "/art.rs",
            "/snapshot.rs",
            "/macos/mod.rs",
            "/requiem-release.rs",
        ];
        let mut stack = vec![PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")];
        let mut hits = Vec::new();
        while let Some(dir) = stack.pop() {
            for entry in fs::read_dir(&dir).unwrap().flatten() {
                let path = entry.path();
                let text = path.to_string_lossy();
                if path.is_dir() {
                    if entry.file_name() != "tests" && entry.file_name() != "target" {
                        stack.push(path);
                    }
                } else if text.ends_with(".rs") && !ALLOWED.iter().any(|a| text.ends_with(a)) {
                    let src = fs::read_to_string(&path).unwrap();
                    // Test modules sit at the end of a file.
                    let shipped = src.lines().take_while(|l| {
                        !(l.trim_start().starts_with("#[cfg(") && l.contains("test"))
                    });
                    for (n, line) in shipped.enumerate() {
                        let code = line.trim_start();
                        if !code.starts_with("//")
                            && (code.contains("fs::write(") || code.contains("File::create("))
                        {
                            hits.push(format!("{text}:{}", n + 1));
                        }
                    }
                }
            }
        }
        assert!(
            hits.is_empty(),
            "write kept files with replace_private: {hits:#?}"
        );
    }
}

//! What the window keeps between launches: `key=value` lines in
//! `$XDG_CONFIG_HOME/requiem/window.conf` (`~/.config` without it).

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::vm::{Appearance, HomeLayout, LibrarySort, ServiceFilter};

const SERVICE_FILTER: &str = "serviceFilter";
const LIBRARY_SORT: &str = "librarySort";
const APPEARANCE: &str = "appearance";
const HOME_LAYOUT: &str = "homeLayout";

fn path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|h| h.join(".config"))
        })?;
    Some(base.join("requiem").join("window.conf"))
}

fn read() -> Vec<(String, String)> {
    let Some(text) = path().and_then(|p| fs::read_to_string(p).ok()) else {
        return Vec::new();
    };
    parse(&text)
}

fn parse(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        .collect()
}

fn render(pairs: &[(String, String)]) -> String {
    pairs.iter().map(|(k, v)| format!("{k}={v}\n")).collect()
}

fn get(key: &str) -> Option<String> {
    read().into_iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn set(key: &str, value: &str) {
    let Some(path) = path() else { return };
    let mut pairs = read();
    match pairs.iter_mut().find(|(k, _)| k == key) {
        Some(pair) => pair.1 = value.to_owned(),
        None => pairs.push((key.to_owned(), value.to_owned())),
    }
    if let Err(e) = write(&path, &render(&pairs)) {
        eprintln!("requiem-gui: cannot save {}: {e}", path.display());
    }
}

fn write(path: &Path, text: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let staged = path.with_extension(format!("conf.{}.{nonce}.tmp", std::process::id()));
    // A saved pin can contain a private playlist's title and identifier.
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&staged)?;
    let result = file
        .write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
        .and_then(|()| fs::rename(&staged, path));
    if result.is_err() {
        let _ = fs::remove_file(&staged);
    }
    result
}

/// The saved service filter; All when none is saved or the value is unknown.
pub fn service_filter() -> ServiceFilter {
    get(SERVICE_FILTER).map_or(ServiceFilter::All, |v| ServiceFilter::from_key(&v))
}

pub fn save_service_filter(filter: ServiceFilter) {
    set(SERVICE_FILTER, filter.key());
}

/// The saved Library sort; Recent when none is saved or the value is unknown.
pub fn library_sort() -> LibrarySort {
    get(LIBRARY_SORT).map_or(LibrarySort::Recent, |v| LibrarySort::from_key(&v))
}

pub fn save_library_sort(sort: LibrarySort) {
    set(LIBRARY_SORT, sort.key());
}

/// The saved appearance; System when none is saved or the value is unknown.
pub fn appearance() -> Appearance {
    get(APPEARANCE).map_or(Appearance::System, |v| Appearance::from_key(&v))
}

pub fn save_appearance(appearance: Appearance) {
    set(APPEARANCE, appearance.key());
}

/// The saved Home layout; none, as the feed has it, when none is saved or it cannot be read.
pub fn home_layout() -> HomeLayout {
    get(HOME_LAYOUT).map_or_else(HomeLayout::default, |v| HomeLayout::decode(&v))
}

pub fn save_home_layout(layout: &HomeLayout) {
    set(HOME_LAYOUT, &layout.encode());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_without_an_equals_sign_are_skipped() {
        assert_eq!(
            parse("a=1\nnoise\n b = two \n"),
            vec![("a".into(), "1".into()), ("b".into(), "two".into())]
        );
    }

    #[test]
    fn an_appearance_reads_back_as_saved_beside_the_other_keys() {
        for a in Appearance::CHOICES {
            let pairs = vec![
                (SERVICE_FILTER.to_owned(), "spotify".to_owned()),
                (APPEARANCE.to_owned(), a.key().to_owned()),
            ];
            let read = parse(&render(&pairs));
            assert_eq!(read, pairs);
            let value = read.iter().find(|(k, _)| k == APPEARANCE).map(|(_, v)| v);
            assert_eq!(value.map(|v| Appearance::from_key(v)), Some(a));
        }
        assert_eq!(Appearance::from_key("sepia"), Appearance::System);
    }

    #[test]
    fn a_home_layout_reads_back_whole_beside_the_other_keys() {
        use crate::vm::ShelfKey;
        let mut layout = HomeLayout::default();
        // An equals sign in a title, which the line's own `=` must not split.
        let odd = ShelfKey::Feed {
            title: "1 = 2, and more".into(),
            nth: 1,
        };
        layout.order = vec![odd.clone(), ShelfKey::Pinned];
        layout.hidden.insert(odd);
        let pairs = vec![
            (LIBRARY_SORT.to_owned(), "title".to_owned()),
            (HOME_LAYOUT.to_owned(), layout.encode()),
        ];
        let text = render(&pairs);
        assert_eq!(text.lines().count(), 2);
        let read = parse(&text);
        let value = read.iter().find(|(k, _)| k == HOME_LAYOUT).map(|(_, v)| v);
        assert_eq!(value.map(|v| HomeLayout::decode(v)), Some(layout));
    }
}

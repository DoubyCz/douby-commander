//! The user's own places in the drive bar: buttons defined by hand in
//! `~/.config/doubycmd/places.toml`, shown before the drives the program
//! finds itself (not in the original, whose drive bar has only drives).
//!
//! ```toml
//! # Drives found by the program that the bar leaves out: by mount point,
//! # or by the name on the button; `*` any characters (`/` too), `?` one.
//! hide_drives = ["/boot", "/var/lib/docker/*", "log"]
//!
//! [[place]]
//! name = "Home"
//! path = "~"
//!
//! [[place.item]]
//! name = "Documents"
//! path = "~/Documents"
//!
//! [[place]]
//! name = "PC1"
//! path = "sftp://pc1/home/jirka"
//! # Said when it cannot be opened, for its items too.
//! unavailable = "PC1 is probably off: wake it up with the space bar."
//! ```
//!
//! A place leads to a directory (`~` and `$VAR` replaced) or to a URI of
//! the desktop's virtual file systems (`sftp://`, `smb://`, ...), which the
//! GUI mounts through GIO first. Its items are a menu under the arrow of its
//! button: the user's own links again, not the directory's content. A place
//! with items but no path is only the menu.

use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use dc_i18n::{fill, gettext};
use serde::Deserialize;

use crate::{mask, path_input};

/// All places of the file, in its order.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Places {
    /// Drives the bar leaves out (the drive menu of the header keeps
    /// them): a mount point (`/boot`) or the name on the button (`boot`),
    /// with `*` and `?` (`/var/lib/docker/*`).
    #[serde(default)]
    pub hide_drives: Vec<String>,
    #[serde(default, rename = "place")]
    pub list: Vec<Place>,
}

/// One button of the bar.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Place {
    pub name: String,
    /// Where a click leads; none for a button that only opens its items.
    #[serde(default)]
    pub path: Option<String>,
    /// Icon name of the icon theme instead of the default one.
    #[serde(default)]
    pub icon: Option<String>,
    /// The user's own words when it cannot be opened (the computer
    /// behind it off, ...), shown above the reason; also for its items
    /// without their own.
    #[serde(default)]
    pub unavailable: Option<String>,
    /// The menu under the arrow of the button.
    #[serde(default, rename = "item")]
    pub items: Vec<Item>,
}

/// One link in the menu of a place.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Item {
    pub name: String,
    pub path: String,
    #[serde(default)]
    pub icon: Option<String>,
    /// As [`Place::unavailable`], in place of the place's own.
    #[serde(default)]
    pub unavailable: Option<String>,
}

impl Place {
    /// What to say when `item` cannot be opened: its own words, else the
    /// place's.
    #[must_use]
    pub fn unavailable_of<'a>(&'a self, item: &'a Item) -> Option<&'a str> {
        item.unavailable.as_deref().or(self.unavailable.as_deref())
    }
}

/// Where a place or an item leads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// A directory of the local file system (or anything mounted there).
    Local(PathBuf),
    /// A URI for GIO (`sftp://host/dir`), mounted before use.
    Uri(String),
}

impl Target {
    /// What `text` from the file stands for: a URI as written, otherwise a
    /// path with `~` and `$VAR` replaced, relative ones relative to `home`.
    /// `None` for an empty text.
    #[must_use]
    pub fn parse(text: &str, home: &Path, var: impl Fn(&str) -> Option<OsString>) -> Option<Self> {
        let text = text.trim();
        if is_uri(text) {
            return Some(Self::Uri(text.to_owned()));
        }
        path_input::expand(text, home, home, var).map(Self::Local)
    }
}

/// `scheme://...`, the scheme as RFC 3986 allows it.
fn is_uri(text: &str) -> bool {
    text.split_once("://").is_some_and(|(scheme, _)| {
        let mut chars = scheme.chars();
        chars.next().is_some_and(|first| first.is_ascii_alphabetic())
            && chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.'))
    })
}

/// The file of places cannot be read or understood.
#[derive(Debug)]
pub struct PlacesError {
    pub path: PathBuf,
    pub reason: String,
}

impl fmt::Display for PlacesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&fill(&gettext("Own places in {path} cannot be used"), &[("path", &self.path.display())]))
    }
}

impl std::error::Error for PlacesError {}

impl Places {
    /// Whether the drive mounted at `mount_point`, `name` on its button,
    /// is left out of the bar.
    #[must_use]
    pub fn hides_drive(&self, mount_point: &Path, name: &str) -> bool {
        let mount_point = mount_point.to_string_lossy();
        self.hide_drives.iter().map(|entry| entry.trim()).any(|entry| {
            if entry.starts_with('/') {
                // `/boot/` is `/boot`, as a path; `/` stays.
                let entry = if entry.len() > 1 { entry.trim_end_matches('/') } else { entry };
                mask::wildcard(entry, &mount_point)
            } else {
                mask::wildcard(entry, name)
            }
        })
    }

    /// Every local directory the places and their items lead to. A drive
    /// mounted at one of them is left out of the bar: the own place stands
    /// for it.
    #[must_use]
    pub fn own_dirs(&self, home: &Path, var: impl Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
        self.list
            .iter()
            .flat_map(|place| place.path.iter().map(String::as_str).chain(place.items.iter().map(|item| item.path.as_str())))
            .filter_map(|text| match Target::parse(text, home, &var) {
                Some(Target::Local(dir)) => Some(dir),
                _ => None,
            })
            .collect()
    }

    /// `path` as the user's names show it, for the path line of a panel:
    /// the place or item leading the deepest into it in place of its
    /// directory (`Soubory PC1 > Disk D`), the rest as a path after it
    /// (`Soubory PC1 > Disk D/EU`). On a tie the place wins over its item
    /// (an item "All" leading where the place leads). `None` outside all.
    #[must_use]
    pub fn named_path(&self, path: &Path, home: &Path, var: impl Fn(&str) -> Option<OsString>) -> Option<String> {
        let local = |text: &str| match Target::parse(text, home, &var) {
            Some(Target::Local(dir)) => Some(dir),
            _ => None,
        };
        let mut best: Option<(usize, bool, PathBuf, Vec<&str>)> = None;
        for place in &self.list {
            let own = place.path.as_deref().and_then(local).map(|dir| (dir, true, vec![place.name.as_str()]));
            let items = place.items.iter().filter_map(|item| {
                local(&item.path).map(|dir| (dir, false, vec![place.name.as_str(), item.name.as_str()]))
            });
            for (dir, is_place, names) in own.into_iter().chain(items) {
                if !path.starts_with(&dir) {
                    continue;
                }
                let depth = dir.components().count();
                if best.as_ref().is_none_or(|(best_depth, best_place, ..)| (depth, is_place) > (*best_depth, *best_place)) {
                    best = Some((depth, is_place, dir, names));
                }
            }
        }
        let (_, _, dir, names) = best?;
        // The names by arrows, the real directories below them by slashes.
        let virtual_part = names.join(" > ");
        match path.strip_prefix(&dir) {
            Ok(rest) if !rest.as_os_str().is_empty() => Some(format!("{virtual_part}/{}", rest.display())),
            _ => Some(virtual_part),
        }
    }

    /// The places in `path`, none when there is no such file.
    ///
    /// # Errors
    /// When the file is there but cannot be read or understood.
    pub fn load(path: &Path) -> Result<Self, PlacesError> {
        let error = |reason: String| PlacesError { path: path.to_owned(), reason };
        match fs::read_to_string(path) {
            Ok(text) => Self::parse(&text).map_err(error),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(error(err.to_string())),
        }
    }

    /// The places written in `text`.
    ///
    /// # Errors
    /// The reason, when the text is not valid TOML of places.
    pub fn parse(text: &str) -> Result<Self, String> {
        toml::from_str(text).map_err(|err| err.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(text: &str) -> Option<Target> {
        Target::parse(text, Path::new("/home/u"), |name| (name == "X").then(|| "/data".into()))
    }

    #[test]
    fn targets_are_paths_or_uris() {
        assert_eq!(target("~"), Some(Target::Local("/home/u".into())));
        assert_eq!(target("~/Dokumenty"), Some(Target::Local("/home/u/Dokumenty".into())));
        assert_eq!(target("Hudba"), Some(Target::Local("/home/u/Hudba".into())));
        assert_eq!(target("$X/a"), Some(Target::Local("/data/a".into())));
        assert_eq!(target(" /mnt/disk "), Some(Target::Local("/mnt/disk".into())));
        assert_eq!(target("sftp://pc1/home/u"), Some(Target::Uri("sftp://pc1/home/u".into())));
        assert_eq!(target("smb://server/share"), Some(Target::Uri("smb://server/share".into())));
        assert_eq!(target("/a://b"), Some(Target::Local("/a:/b".into())));
        assert_eq!(target("  "), None);
    }

    #[test]
    fn places_from_toml() {
        let places = Places::parse(
            r#"
hide_drives = ["/boot", "log"]

[[place]]
name = "Home"
path = "~"

[[place.item]]
name = "Documents"
path = "~/Documents"
icon = "folder-documents"

[[place]]
name = "Menu only"

[[place.item]]
name = "Music"
path = "~/Music"
"#,
        )
        .unwrap();
        assert_eq!(places.hide_drives, ["/boot", "log"]);
        assert_eq!(places.list.len(), 2);
        assert_eq!(places.list[0].path.as_deref(), Some("~"));
        assert_eq!(places.list[0].items[0].icon.as_deref(), Some("folder-documents"));
        assert_eq!(places.list[1].path, None);
        assert_eq!(places.list[1].items[0].name, "Music");
        assert_eq!(Places::parse("").unwrap(), Places::default());
    }

    #[test]
    fn drives_hidden_by_mount_point_or_name() {
        let places = Places { hide_drives: vec!["/boot".into(), "log".into(), " /var/cache/pacman/pkg/ ".into()], ..Places::default() };
        assert!(places.hides_drive(Path::new("/boot"), "boot"));
        assert!(places.hides_drive(Path::new("/var/log"), "log"));
        assert!(places.hides_drive(Path::new("/var/cache/pacman/pkg"), "pkg"));
        assert!(!places.hides_drive(Path::new("/home"), "home"));
        assert!(!places.hides_drive(Path::new("/mnt/boot2"), "boot2"));
        assert!(!Places::default().hides_drive(Path::new("/boot"), "boot"));
        let places = Places { hide_drives: vec!["/var/lib/docker/*".into(), "/boot*".into(), "pc?_*".into()], ..Places::default() };
        assert!(places.hides_drive(Path::new("/var/lib/docker/overlay2/abc/merged"), "merged"));
        assert!(places.hides_drive(Path::new("/var/lib/docker/x"), "x"));
        assert!(!places.hides_drive(Path::new("/var/lib/docker"), "docker"));
        assert!(places.hides_drive(Path::new("/boot"), "boot"));
        assert!(places.hides_drive(Path::new("/boot/efi"), "efi"));
        assert!(places.hides_drive(Path::new("/mnt/pc1_d"), "pc1_d"));
        assert!(!places.hides_drive(Path::new("/mnt/pc12_d"), "pc12_d"));
        assert!(!places.hides_drive(Path::new("/home"), "home"));
    }

    #[test]
    fn paths_named_by_the_deepest_place_or_item() {
        let places = Places::parse(
            r#"
[[place]]
name = "Místní soubory"
path = "~"

[[place.item]]
name = "Všechny"
path = "~"

[[place.item]]
name = "Dokumenty"
path = "~/Dokumenty"

[[place]]
name = "Soubory PC1"
path = "/mnt/pc1_home"

[[place.item]]
name = "Disk D"
path = "/mnt/pc1_d"

[[place]]
name = "Vzdálené"
path = "sftp://pc1/"
"#,
        )
        .unwrap();
        let named = |path: &str| places.named_path(Path::new(path), Path::new("/home/u"), |_| None);
        let dirs = places.own_dirs(Path::new("/home/u"), |_| None);
        let expected: Vec<PathBuf> =
            ["/home/u", "/home/u", "/home/u/Dokumenty", "/mnt/pc1_home", "/mnt/pc1_d"].iter().map(PathBuf::from).collect();
        assert_eq!(dirs, expected);
        assert_eq!(named("/home/u").as_deref(), Some("Místní soubory"));
        assert_eq!(named("/home/u/Projekty/x").as_deref(), Some("Místní soubory/Projekty/x"));
        assert_eq!(named("/home/u/Dokumenty").as_deref(), Some("Místní soubory > Dokumenty"));
        assert_eq!(named("/home/u/Dokumenty/a b").as_deref(), Some("Místní soubory > Dokumenty/a b"));
        assert_eq!(named("/home/u/Dokumentyx").as_deref(), Some("Místní soubory/Dokumentyx"));
        assert_eq!(named("/mnt/pc1_d/EU").as_deref(), Some("Soubory PC1 > Disk D/EU"));
        assert_eq!(named("/mnt/pc1_home").as_deref(), Some("Soubory PC1"));
        assert_eq!(named("/mnt"), None);
        assert_eq!(named("/usr/lib"), None);
    }

    #[test]
    fn items_say_the_place_s_words_unless_their_own() {
        let places = Places::parse(
            r#"
[[place]]
name = "PC1"
path = "/mnt/pc1"
unavailable = "PC1 je vypnutý."

[[place.item]]
name = "A"
path = "/mnt/pc1/a"

[[place.item]]
name = "B"
path = "/mnt/b"
unavailable = "B chybí."
"#,
        )
        .unwrap();
        let place = &places.list[0];
        assert_eq!(place.unavailable.as_deref(), Some("PC1 je vypnutý."));
        assert_eq!(place.unavailable_of(&place.items[0]), Some("PC1 je vypnutý."));
        assert_eq!(place.unavailable_of(&place.items[1]), Some("B chybí."));
    }

    #[test]
    fn typos_are_reported() {
        assert!(Places::parse("[[place]]\nname = \"A\"\npaht = \"~\"\n").is_err());
        assert!(Places::parse("[[place]]\npath = \"~\"\n").is_err());
    }

    #[test]
    fn missing_file_means_no_places() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(Places::load(&dir.path().join("places.toml")).unwrap(), Places::default());
        let file = dir.path().join("bad.toml");
        fs::write(&file, "hide_drives = 3").unwrap();
        assert!(Places::load(&file).is_err());
    }
}

//! Source bookmarks: the user's own sources in the bar above a panel,
//! defined by hand in `~/.config/doubycmd/source-bookmarks.toml` and shown
//! before the sources the program finds itself (drives). Not in the
//! original, whose drive bar has only drives.
//!
//! They work like the bookmarks of a web browser: a bookmark leads to a
//! source, and holds other bookmarks nested to any depth (a bookmark with
//! no path is only a folder of them).
//!
//! ```toml
//! # Sources found by the program that the bar leaves out: by mount point,
//! # or by the name on the button; `*` any characters (`/` too), `?` one.
//! hide = ["/boot", "/var/lib/docker/*", "log"]
//!
//! [[bookmark]]
//! name = "Home"
//! path = "~"
//!
//! [[bookmark.bookmark]]
//! name = "Documents"
//! path = "~/Documents"
//!
//! [[bookmark]]
//! name = "PC1"
//! path = "sftp://pc1/home/user"
//! # Said when it cannot be opened, for the bookmarks in it too.
//! unavailable = "PC1 is probably off: wake it up with the space bar."
//! ```
//!
//! A bookmark leads to a directory (`~` and `$VAR` replaced) or to a URI
//! of the desktop's virtual file systems (`sftp://`, `smb://`, ...), which
//! the GUI mounts through GIO first.
//!
//! Or it is connected by a program of the system first (`connect`, its
//! `path` then unused): an encrypted folder of gocryptfs unlocked into its
//! mount point.
//!
//! ```toml
//! [[bookmark]]
//! name = "Safe"
//! connect = { type = "gocryptfs", cipher_dir = "/mnt/server/safe", mountpoint = "~/safe" }
//! ```
//!
//! The sources found by the program give way to the bookmarks in two
//! ways: a drive whose mount point a bookmark leads to is left out (the
//! bookmark stands for it), and `hide` leaves out the ones it names.
//!
//! Before they were bookmarks they were "places" of the drive bar in
//! `places.toml`, two levels deep; [`SourceBookmarks::load_or_convert`]
//! turns such a file into the new one once.

use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use dc_i18n::{fill, gettext};
use serde::{Deserialize, Serialize};

pub use dc_vfs::gocryptfs::Vault;

use crate::{mask, path_input};

/// All bookmarks of the file, in its order.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SourceBookmarks {
    /// Sources found by the program that the bar leaves out (the drive
    /// menu of the header keeps them): a mount point (`/boot`) or the name
    /// on the button (`boot`), with `*` and `?` (`/var/lib/docker/*`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hide: Vec<String>,
    /// The bookmarks of the bar itself.
    #[serde(default, rename = "bookmark", skip_serializing_if = "Vec::is_empty")]
    pub list: Vec<Bookmark>,
}

/// One bookmark, and the bookmarks in it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Bookmark {
    pub name: String,
    /// Where a click leads; none for a folder of bookmarks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Icon name of the icon theme instead of the default one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// The user's own words when it cannot be opened (the computer
    /// behind it off, ...), shown above the reason; also for the
    /// bookmarks in it without their own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<String>,
    /// How the source is connected, when it is more than a path: it then
    /// leads where the connection makes the source available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connect: Option<Connect>,
    /// The bookmarks in it: a menu under the arrow of its button.
    #[serde(default, rename = "bookmark", skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<Bookmark>,
}

/// A source connected by a program of the system before it is shown.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Connect {
    /// An encrypted folder of gocryptfs, unlocked into `mountpoint`.
    Gocryptfs(GocryptfsConnect),
}

/// `type = "gocryptfs"`: the paths as written (`~`, `$VAR`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GocryptfsConnect {
    /// The encrypted directory, with `gocryptfs.conf` in it.
    pub cipher_dir: String,
    /// Where it is unlocked to; created when missing.
    pub mountpoint: String,
    /// A file with the password; without it the password is asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keyfile: Option<String>,
}

impl Bookmark {
    /// Where it leads in the user's environment: its connection, else its
    /// path; `None` for a folder of bookmarks (or an empty path).
    #[must_use]
    pub fn target(&self, home: &Path, var: impl Fn(&str) -> Option<OsString>) -> Option<Target> {
        let path = |text: &str| path_input::expand(text.trim(), home, home, &var);
        match &self.connect {
            Some(Connect::Gocryptfs(vault)) => Some(Target::Gocryptfs(Vault {
                cipher_dir: path(&vault.cipher_dir)?,
                mountpoint: path(&vault.mountpoint)?,
                keyfile: vault.keyfile.as_deref().and_then(path),
            })),
            None => Target::parse(self.path.as_deref()?, home, var),
        }
    }

    /// What to say when it cannot be opened: its own words, else
    /// `inherited`, the words of the nearest bookmark above it with some.
    #[must_use]
    pub fn unavailable_or<'a>(&'a self, inherited: Option<&'a str>) -> Option<&'a str> {
        self.unavailable.as_deref().or(inherited)
    }

    /// It and every bookmark in it, depth first, each with its chain of
    /// names from the bar (`["PC1", "Disks", "D"]`).
    fn walk<'a>(&'a self, names: &mut Vec<&'a str>, visit: &mut impl FnMut(&'a Self, &[&'a str])) {
        names.push(&self.name);
        visit(self, names);
        for child in &self.children {
            child.walk(names, visit);
        }
        names.pop();
    }
}

/// Where a bookmark leads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// A directory of the local file system (or anything mounted there).
    Local(PathBuf),
    /// A URI for GIO (`sftp://host/dir`), mounted before use.
    Uri(String),
    /// An encrypted folder, unlocked before use; shown in its mount point.
    Gocryptfs(Vault),
}

impl Target {
    /// The local directory it shows, when known before it is opened (not
    /// for a URI, whose local path the desktop gives when mounted).
    #[must_use]
    pub fn local_dir(&self) -> Option<&Path> {
        match self {
            Self::Local(dir) => Some(dir),
            Self::Gocryptfs(vault) => Some(&vault.mountpoint),
            Self::Uri(_) => None,
        }
    }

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

/// The file of bookmarks cannot be read, understood or written.
#[derive(Debug)]
pub struct BookmarksError {
    pub path: PathBuf,
    pub reason: String,
}

impl fmt::Display for BookmarksError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&fill(&gettext("Source bookmarks in {path} cannot be used"), &[("path", &self.path.display())]))
    }
}

impl std::error::Error for BookmarksError {}

impl SourceBookmarks {
    /// Whether the source mounted at `mount_point`, `name` on its button,
    /// is left out of the bar.
    #[must_use]
    pub fn hides_source(&self, mount_point: &Path, name: &str) -> bool {
        let mount_point = mount_point.to_string_lossy();
        self.hide.iter().map(|entry| entry.trim()).any(|entry| {
            if entry.starts_with('/') {
                // `/boot/` is `/boot`, as a path; `/` stays.
                let entry = if entry.len() > 1 { entry.trim_end_matches('/') } else { entry };
                mask::wildcard(entry, &mount_point)
            } else {
                mask::wildcard(entry, name)
            }
        })
    }

    /// Every bookmark, depth first, with its chain of names from the bar.
    fn walk<'a>(&'a self, mut visit: impl FnMut(&'a Bookmark, &[&'a str])) {
        let mut names = Vec::new();
        for bookmark in &self.list {
            bookmark.walk(&mut names, &mut visit);
        }
    }

    /// Every local directory the bookmarks lead to, at any depth. A drive
    /// mounted at one of them is left out of the bar: the bookmark stands
    /// for it.
    #[must_use]
    pub fn own_dirs(&self, home: &Path, var: impl Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        self.walk(|bookmark, _| {
            if let Some(dir) = local_dir(bookmark, home, &var) {
                dirs.push(dir);
            }
        });
        dirs
    }

    /// `path` as the user's names show it, for the path line of a panel:
    /// the chain of names of the bookmark leading the deepest into it in
    /// place of its directory (`PC1 > Disks > D`), the rest as a path after
    /// it (`PC1 > Disks > D/EU`). On a tie the bookmark nearer the bar wins
    /// (one "All" in a bookmark, leading where the bookmark leads). `None`
    /// outside all.
    #[must_use]
    pub fn named_path(&self, path: &Path, home: &Path, var: impl Fn(&str) -> Option<OsString>) -> Option<String> {
        // (directory depth, how near the bar, directory, names)
        let mut best: Option<(usize, std::cmp::Reverse<usize>, PathBuf, Vec<&str>)> = None;
        self.walk(|bookmark, names| {
            let Some(dir) = local_dir(bookmark, home, &var) else { return };
            if !path.starts_with(&dir) {
                return;
            }
            let rank = (dir.components().count(), std::cmp::Reverse(names.len()));
            if best.as_ref().is_none_or(|(depth, level, ..)| rank > (*depth, *level)) {
                best = Some((rank.0, rank.1, dir, names.to_vec()));
            }
        });
        let (_, _, dir, names) = best?;
        // The names by arrows, the real directories below them by slashes.
        let virtual_part = names.join(" > ");
        match path.strip_prefix(&dir) {
            Ok(rest) if !rest.as_os_str().is_empty() => Some(format!("{virtual_part}/{}", rest.display())),
            _ => Some(virtual_part),
        }
    }

    /// The user's words for when `path` cannot be opened: of the bookmark
    /// leading the deepest into it (on a tie the one nearer the bar), its
    /// own or inherited from the bookmarks above it. `None` outside all
    /// or without words.
    #[must_use]
    pub fn unavailable_for(&self, path: &Path, home: &Path, var: impl Fn(&str) -> Option<OsString>) -> Option<String> {
        fn visit<'a>(
            bookmark: &'a Bookmark,
            inherited: Option<&'a str>,
            level: usize,
            look: &mut impl FnMut(&'a Bookmark, Option<&'a str>, usize),
        ) {
            let words = bookmark.unavailable_or(inherited);
            look(bookmark, words, level);
            for child in &bookmark.children {
                visit(child, words, level + 1, look);
            }
        }
        // (directory depth, how near the bar, words)
        let mut best: Option<(usize, std::cmp::Reverse<usize>, Option<&str>)> = None;
        let mut look = |bookmark: &Bookmark, words, level| {
            let Some(dir) = local_dir(bookmark, home, &var) else { return };
            if !path.starts_with(&dir) {
                return;
            }
            let rank = (dir.components().count(), std::cmp::Reverse(level));
            if best.as_ref().is_none_or(|(depth, near, _)| rank > (*depth, *near)) {
                best = Some((rank.0, rank.1, words));
            }
        };
        for bookmark in &self.list {
            visit(bookmark, None, 0, &mut look);
        }
        best?.2.map(str::to_owned)
    }

    /// The bookmarks in `path`, none when there is no such file.
    ///
    /// # Errors
    /// When the file is there but cannot be read or understood.
    pub fn load(path: &Path) -> Result<Self, BookmarksError> {
        let error = |reason: String| BookmarksError { path: path.to_owned(), reason };
        match fs::read_to_string(path) {
            Ok(text) => Self::parse(&text).map_err(error),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(error(err.to_string())),
        }
    }

    /// As [`Self::load`], but when `path` is missing and the older
    /// `places` file is there, it is turned into bookmarks and written to
    /// `path` first. The older file stays for older versions of the program
    /// (another computer sharing it).
    ///
    /// # Errors
    /// When a file cannot be read, understood or written.
    pub fn load_or_convert(path: &Path, places: &Path) -> Result<Self, BookmarksError> {
        if path.exists() || !places.exists() {
            return Self::load(path);
        }
        let read_error = |reason: String| BookmarksError { path: places.to_owned(), reason };
        let text = fs::read_to_string(places).map_err(|err| read_error(err.to_string()))?;
        let bookmarks = legacy::convert(&text).map_err(read_error)?;
        let write_error = |reason: String| BookmarksError { path: path.to_owned(), reason };
        let body = toml::to_string_pretty(&bookmarks).map_err(|err| write_error(err.to_string()))?;
        let header = fill(
            &gettext(
                "Source bookmarks of Douby Commander, converted from {file}.\n\
                 Saving the file takes effect at once, without a restart.\n\
                 hide: sources found by the program that the bar leaves out;\n\
                 with \"/\" at the start a mount point, otherwise the name on the button;\n\
                 \"*\" any characters (\"/\" too), \"?\" one character.",
            ),
            &[("file", &places.display())],
        );
        let mut text = String::new();
        for line in header.lines() {
            text.push_str("# ");
            text.push_str(line);
            text.push('\n');
        }
        text.push('\n');
        text.push_str(&body);
        fs::write(path, text).map_err(|err| write_error(err.to_string()))?;
        Ok(bookmarks)
    }

    /// The bookmarks written in `text`.
    ///
    /// # Errors
    /// The reason, when the text is not valid TOML of bookmarks.
    pub fn parse(text: &str) -> Result<Self, String> {
        toml::from_str(text).map_err(|err| err.to_string())
    }
}

fn local_dir(bookmark: &Bookmark, home: &Path, var: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    bookmark.target(home, var)?.local_dir().map(Path::to_path_buf)
}

/// `places.toml` of versions 0.0.25 to 0.0.30: places of the drive bar
/// with one level of items under them.
mod legacy {
    use serde::Deserialize;

    use super::{Bookmark, SourceBookmarks};

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Places {
        #[serde(default)]
        hide_drives: Vec<String>,
        #[serde(default)]
        place: Vec<Place>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Place {
        name: String,
        #[serde(default)]
        path: Option<String>,
        #[serde(default)]
        icon: Option<String>,
        #[serde(default)]
        unavailable: Option<String>,
        #[serde(default)]
        item: Vec<Item>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Item {
        name: String,
        path: String,
        #[serde(default)]
        icon: Option<String>,
        #[serde(default)]
        unavailable: Option<String>,
    }

    pub(super) fn convert(text: &str) -> Result<SourceBookmarks, String> {
        let places: Places = toml::from_str(text).map_err(|err| err.to_string())?;
        let list = places
            .place
            .into_iter()
            .map(|place| Bookmark {
                name: place.name,
                path: place.path,
                icon: place.icon,
                unavailable: place.unavailable,
                connect: None,
                children: place
                    .item
                    .into_iter()
                    .map(|item| Bookmark {
                        name: item.name,
                        path: Some(item.path),
                        icon: item.icon,
                        unavailable: item.unavailable,
                        connect: None,
                        children: Vec::new(),
                    })
                    .collect(),
            })
            .collect();
        Ok(SourceBookmarks { hide: places.hide_drives, list })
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
    fn bookmarks_from_toml_nested_to_any_depth() {
        let bookmarks = SourceBookmarks::parse(
            r#"
hide = ["/boot", "log"]

[[bookmark]]
name = "Home"
path = "~"

[[bookmark.bookmark]]
name = "Documents"
path = "~/Documents"
icon = "folder-documents"

[[bookmark]]
name = "Folder only"

[[bookmark.bookmark]]
name = "Disks"

[[bookmark.bookmark.bookmark]]
name = "D"
path = "/mnt/d"
"#,
        )
        .unwrap();
        assert_eq!(bookmarks.hide, ["/boot", "log"]);
        assert_eq!(bookmarks.list.len(), 2);
        assert_eq!(bookmarks.list[0].path.as_deref(), Some("~"));
        assert_eq!(bookmarks.list[0].children[0].icon.as_deref(), Some("folder-documents"));
        assert_eq!(bookmarks.list[1].path, None);
        assert_eq!(bookmarks.list[1].children[0].path, None);
        assert_eq!(bookmarks.list[1].children[0].children[0].name, "D");
        assert_eq!(SourceBookmarks::parse("").unwrap(), SourceBookmarks::default());
    }

    #[test]
    fn sources_hidden_by_mount_point_or_name() {
        let bookmarks =
            SourceBookmarks { hide: vec!["/boot".into(), "log".into(), " /var/cache/pacman/pkg/ ".into()], ..SourceBookmarks::default() };
        assert!(bookmarks.hides_source(Path::new("/boot"), "boot"));
        assert!(bookmarks.hides_source(Path::new("/var/log"), "log"));
        assert!(bookmarks.hides_source(Path::new("/var/cache/pacman/pkg"), "pkg"));
        assert!(!bookmarks.hides_source(Path::new("/home"), "home"));
        assert!(!bookmarks.hides_source(Path::new("/mnt/boot2"), "boot2"));
        assert!(!SourceBookmarks::default().hides_source(Path::new("/boot"), "boot"));
        let bookmarks = SourceBookmarks {
            hide: vec!["/var/lib/docker/*".into(), "/boot*".into(), "pc?_*".into()],
            ..SourceBookmarks::default()
        };
        assert!(bookmarks.hides_source(Path::new("/var/lib/docker/overlay2/abc/merged"), "merged"));
        assert!(bookmarks.hides_source(Path::new("/var/lib/docker/x"), "x"));
        assert!(!bookmarks.hides_source(Path::new("/var/lib/docker"), "docker"));
        assert!(bookmarks.hides_source(Path::new("/boot"), "boot"));
        assert!(bookmarks.hides_source(Path::new("/boot/efi"), "efi"));
        assert!(bookmarks.hides_source(Path::new("/mnt/pc1_d"), "pc1_d"));
        assert!(!bookmarks.hides_source(Path::new("/mnt/pc12_d"), "pc12_d"));
        assert!(!bookmarks.hides_source(Path::new("/home"), "home"));
    }

    #[test]
    fn paths_named_by_the_deepest_bookmark() {
        let bookmarks = SourceBookmarks::parse(
            r#"
[[bookmark]]
name = "Místní soubory"
path = "~"

[[bookmark.bookmark]]
name = "Všechny"
path = "~"

[[bookmark.bookmark]]
name = "Dokumenty"
path = "~/Dokumenty"

[[bookmark]]
name = "Soubory PC1"
path = "/mnt/pc1_home"

[[bookmark.bookmark]]
name = "Disky"

[[bookmark.bookmark.bookmark]]
name = "Disk D"
path = "/mnt/pc1_d"

[[bookmark.bookmark.bookmark]]
name = "Projekty"
path = "/mnt/pc1_home/Projekty"

[[bookmark]]
name = "Vzdálené"
path = "sftp://pc1/"
"#,
        )
        .unwrap();
        let named = |path: &str| bookmarks.named_path(Path::new(path), Path::new("/home/u"), |_| None);
        let dirs = bookmarks.own_dirs(Path::new("/home/u"), |_| None);
        let expected: Vec<PathBuf> =
            ["/home/u", "/home/u", "/home/u/Dokumenty", "/mnt/pc1_home", "/mnt/pc1_d", "/mnt/pc1_home/Projekty"]
                .iter()
                .map(PathBuf::from)
                .collect();
        assert_eq!(dirs, expected);
        assert_eq!(named("/home/u").as_deref(), Some("Místní soubory"));
        assert_eq!(named("/home/u/Projekty/x").as_deref(), Some("Místní soubory/Projekty/x"));
        assert_eq!(named("/home/u/Dokumenty").as_deref(), Some("Místní soubory > Dokumenty"));
        assert_eq!(named("/home/u/Dokumenty/a b").as_deref(), Some("Místní soubory > Dokumenty/a b"));
        assert_eq!(named("/home/u/Dokumentyx").as_deref(), Some("Místní soubory/Dokumentyx"));
        assert_eq!(named("/mnt/pc1_d/EU").as_deref(), Some("Soubory PC1 > Disky > Disk D/EU"));
        assert_eq!(named("/mnt/pc1_home/Projekty/a").as_deref(), Some("Soubory PC1 > Disky > Projekty/a"));
        assert_eq!(named("/mnt/pc1_home").as_deref(), Some("Soubory PC1"));
        assert_eq!(named("/mnt"), None);
        assert_eq!(named("/usr/lib"), None);
    }

    #[test]
    fn words_for_a_path_from_the_deepest_bookmark_or_above_it() {
        let bookmarks = SourceBookmarks::parse(
            r#"
[[bookmark]]
name = "Soubory PC1"
path = "/mnt/pc1_home"
unavailable = "PC1 je vypnutý."

[[bookmark.bookmark]]
name = "Disk D"
path = "/mnt/pc1_d"

[[bookmark.bookmark]]
name = "USB"
path = "/mnt/pc1_home/usb"
unavailable = "USB chybí."

[[bookmark]]
name = "Doma"
path = "~"
"#,
        )
        .unwrap();
        let words = |path: &str| bookmarks.unavailable_for(Path::new(path), Path::new("/home/u"), |_| None);
        assert_eq!(words("/mnt/pc1_d/_Aleš/Obrazy").as_deref(), Some("PC1 je vypnutý."));
        assert_eq!(words("/mnt/pc1_home/usb/x").as_deref(), Some("USB chybí."));
        assert_eq!(words("/mnt/pc1_home/x").as_deref(), Some("PC1 je vypnutý."));
        assert_eq!(words("/home/u/x"), None);
        assert_eq!(words("/mnt"), None);
    }

    #[test]
    fn bookmarks_say_the_words_from_above_unless_their_own() {
        let bookmarks = SourceBookmarks::parse(
            r#"
[[bookmark]]
name = "PC1"
path = "/mnt/pc1"
unavailable = "PC1 je vypnutý."

[[bookmark.bookmark]]
name = "A"
path = "/mnt/pc1/a"

[[bookmark.bookmark]]
name = "B"
path = "/mnt/b"
unavailable = "B chybí."
"#,
        )
        .unwrap();
        let pc1 = &bookmarks.list[0];
        let inherited = pc1.unavailable_or(None);
        assert_eq!(inherited, Some("PC1 je vypnutý."));
        assert_eq!(pc1.children[0].unavailable_or(inherited), Some("PC1 je vypnutý."));
        assert_eq!(pc1.children[1].unavailable_or(inherited), Some("B chybí."));
    }

    #[test]
    fn encrypted_folders_lead_to_their_mount_point() {
        let bookmarks = SourceBookmarks::parse(
            r#"
[[bookmark]]
name = "Safe"

[bookmark.connect]
type = "gocryptfs"
cipher_dir = "/mnt/server/safe"
mountpoint = "~/safe"
keyfile = "$X/safe.key"

[[bookmark]]
name = "Asks"
connect = { type = "gocryptfs", cipher_dir = "/c", mountpoint = "/m" }
"#,
        )
        .unwrap();
        let home = Path::new("/home/u");
        let var = |name: &str| (name == "X").then(|| "/keys".into());
        let vault = Vault {
            cipher_dir: "/mnt/server/safe".into(),
            mountpoint: "/home/u/safe".into(),
            keyfile: Some("/keys/safe.key".into()),
        };
        assert_eq!(bookmarks.list[0].target(home, var), Some(Target::Gocryptfs(vault)));
        let Some(Target::Gocryptfs(asks)) = bookmarks.list[1].target(home, var) else { panic!() };
        assert_eq!(asks.keyfile, None);
        assert_eq!(bookmarks.own_dirs(home, var), [PathBuf::from("/home/u/safe"), PathBuf::from("/m")]);
        assert_eq!(bookmarks.named_path(Path::new("/home/u/safe/a"), home, var).as_deref(), Some("Safe/a"));
        // A typo, or a type not known.
        assert!(SourceBookmarks::parse("[[bookmark]]\nname = \"A\"\n[bookmark.connect]\ntype = \"gocryptfs\"\ncipher_dir = \"/c\"\nmountpoint = \"/m\"\nkeyfle = \"k\"\n").is_err());
        assert!(SourceBookmarks::parse("[[bookmark]]\nname = \"A\"\nconnect = { type = \"veracrypt\" }\n").is_err());
    }

    #[test]
    fn typos_are_reported() {
        assert!(SourceBookmarks::parse("[[bookmark]]\nname = \"A\"\npaht = \"~\"\n").is_err());
        assert!(SourceBookmarks::parse("[[bookmark]]\npath = \"~\"\n").is_err());
        assert!(SourceBookmarks::parse("[[place]]\nname = \"A\"\n").is_err());
    }

    #[test]
    fn missing_file_means_no_bookmarks() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(SourceBookmarks::load(&dir.path().join("source-bookmarks.toml")).unwrap(), SourceBookmarks::default());
        let file = dir.path().join("bad.toml");
        fs::write(&file, "hide = 3").unwrap();
        assert!(SourceBookmarks::load(&file).is_err());
    }

    #[test]
    fn places_are_converted_once() {
        let dir = tempfile::tempdir().unwrap();
        let (file, places) = (dir.path().join("source-bookmarks.toml"), dir.path().join("places.toml"));
        // Neither file: no bookmarks, nothing written.
        assert_eq!(SourceBookmarks::load_or_convert(&file, &places).unwrap(), SourceBookmarks::default());
        assert!(!file.exists());

        let old = r#"
# The user's comment.
hide_drives = ["/boot"]

[[place]]
name = "PC1"
path = "/mnt/pc1"
unavailable = "Off."

[[place.item]]
name = "D"
path = "/mnt/pc1_d"
icon = "drive-harddisk"

[[place]]
name = "Menu"
"#;
        fs::write(&places, old).unwrap();
        let converted = SourceBookmarks::load_or_convert(&file, &places).unwrap();
        let expected = SourceBookmarks {
            hide: vec!["/boot".into()],
            list: vec![
                Bookmark {
                    name: "PC1".into(),
                    path: Some("/mnt/pc1".into()),
                    icon: None,
                    unavailable: Some("Off.".into()),
                    connect: None,
                    children: vec![Bookmark {
                        name: "D".into(),
                        path: Some("/mnt/pc1_d".into()),
                        icon: Some("drive-harddisk".into()),
                        unavailable: None,
                        connect: None,
                        children: Vec::new(),
                    }],
                },
                Bookmark { name: "Menu".into(), path: None, icon: None, unavailable: None, connect: None, children: Vec::new() },
            ],
        };
        assert_eq!(converted, expected);
        // Written, read back the same; the older file stays as it was.
        assert_eq!(SourceBookmarks::load(&file).unwrap(), expected);
        assert!(fs::read_to_string(&file).unwrap().starts_with("# "));
        assert_eq!(fs::read_to_string(&places).unwrap(), old);

        // The new file wins from now on, even when the older one changes.
        fs::write(&places, "[[place]]\nname = \"Other\"\n").unwrap();
        assert_eq!(SourceBookmarks::load_or_convert(&file, &places).unwrap(), expected);

        // A broken older file is reported, nothing written.
        fs::remove_file(&file).unwrap();
        fs::write(&places, "hide_drives = 3").unwrap();
        let error = SourceBookmarks::load_or_convert(&file, &places).unwrap_err();
        assert_eq!(error.path, places);
        assert!(!file.exists());
    }
}

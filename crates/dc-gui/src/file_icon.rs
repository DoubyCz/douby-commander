//! Icons of the items in the panels, from the desktop's icon theme.
//!
//! The type of a file is guessed from its name (shared-mime-info, nothing
//! read from the disk), its icon is looked up by GTK in the theme the
//! desktop has set: Breeze on KDE, Adwaita on GNOME and Omarchy, whatever
//! the user picked elsewhere. A theme without an icon for the type falls
//! back along the names of the [`gio::ThemedIcon`] (`application-pdf`,
//! `x-office-document`, ...) to a generic one, which Adwaita, a dependency
//! of GTK 4, always has.
//!
//! [`IconStyle::Symbolic`] (the default) takes the one-color line icons
//! of the theme, which GTK paints in the color of the text, directories in
//! the accent of the theme (`.dc-folder-icon`); [`IconStyle::Colored`]
//! the full-color ones.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use gtk::gio;
use gtk::glib;
use gtk::prelude::*;

use crate::file_row::{RowKind, RowTexts};
use crate::settings::IconStyle;

/// Icon of an item: of its type, of a special directory, or the one a
/// desktop entry names.
pub struct FileIcon {
    pub icon: gio::Icon,
    /// A picture, whose preview the icons view shows instead.
    pub image: bool,
    /// A directory (`..` too): painted in the accent when symbolic.
    pub folder: bool,
}

thread_local! {
    /// Icons by content type and style: looked up once per type.
    static BY_TYPE: RefCell<HashMap<(String, bool), gio::Icon>> = RefCell::new(HashMap::new());
    /// Names of the icons of desktop entries by path: the file is read once.
    static DESKTOP_ENTRIES: RefCell<HashMap<PathBuf, Option<String>>> = RefCell::new(HashMap::new());
    /// Icons of the home directory and the user's special directories.
    static SPECIAL_DIRS: HashMap<PathBuf, &'static str> = special_dirs();
}

/// The icon of the item `texts` listed in `dir`. `local`: `dir` is on the
/// disk (not in an archive or among search results), its desktop entries
/// can be read.
pub fn file_icon(texts: &RowTexts, dir: &Path, local: bool, style: IconStyle) -> FileIcon {
    let symbolic = style == IconStyle::Symbolic;
    let of_theme = |names: &[&str], folder: bool| FileIcon { icon: themed(names, symbolic), image: false, folder };
    match texts.kind {
        RowKind::Parent => return of_theme(&["go-parent-folder", "go-up", "folder"], true),
        RowKind::Directory => {
            let path = dir.join(&texts.file_name);
            return match SPECIAL_DIRS.with(|dirs| dirs.get(&path).copied()) {
                Some(special) => of_theme(&[special, "folder"], true),
                None => of_theme(&["folder"], true),
            };
        }
        RowKind::Executable | RowKind::File => {}
    }
    let (content_type, _) = gio::content_type_guess(Some(Path::new(&texts.file_name)), None);
    if texts.kind == RowKind::Executable && gio::content_type_is_unknown(&content_type) {
        return of_theme(&["application-x-executable", "text-x-generic"], false);
    }
    if local
        && gio::content_type_is_a(&content_type, "application/x-desktop")
        && let Some(icon) = desktop_entry_icon(&dir.join(&texts.file_name), symbolic)
    {
        return FileIcon { icon, image: false, folder: false };
    }
    let icon = BY_TYPE.with(|icons| {
        icons
            .borrow_mut()
            .entry((content_type.to_string(), symbolic))
            .or_insert_with(|| {
                // The names of the type from the most to the least specific
                // (`application-pdf`, `x-office-document`), as the colored
                // ones: the theme decides on the style below.
                let icon = gio::content_type_get_icon(&content_type);
                let of_type = icon.downcast_ref::<gio::ThemedIcon>().map(gio::ThemedIcon::names).unwrap_or_default();
                let mut chain: Vec<&str> = of_type.iter().map(glib::GString::as_str).collect();
                chain.push("text-x-generic");
                themed(&chain, symbolic)
            })
            .clone()
    });
    FileIcon { icon, image: content_type.starts_with("image/"), folder: false }
}

/// The emblem of a symbolic link, laid over the icon.
pub fn link_emblem(style: IconStyle) -> gio::Icon {
    themed(&["emblem-symbolic-link", "insert-link"], style == IconStyle::Symbolic)
}

/// The icon of the first of `names` the theme has in the style. GTK alone
/// would take a colored icon where the theme lacks a symbolic one (Adwaita
/// has no symbolic script), which stands out among the one-color ones;
/// so the theme is asked here, and the generic icon taken instead.
fn themed(names: &[&str], symbolic: bool) -> gio::Icon {
    let Some(theme) = icon_theme() else {
        return gio::ThemedIcon::from_names(names).upcast();
    };
    let styled = |name: &str| if symbolic { format!("{name}-symbolic") } else { name.to_owned() };
    let found = names.iter().map(|name| styled(name)).find(|name| theme.has_icon(name));
    gio::ThemedIcon::new(&found.unwrap_or_else(|| styled(names.last().copied().unwrap_or("text-x-generic")))).upcast()
}

/// The icon theme of the display. When the desktop switches to another
/// one, the icons found in the old are forgotten; rows bound later show
/// the new ones.
fn icon_theme() -> Option<gtk::IconTheme> {
    thread_local! {
        static THEME: Option<gtk::IconTheme> = gtk::gdk::Display::default().map(|display| {
            let theme = gtk::IconTheme::for_display(&display);
            theme.connect_changed(|_| BY_TYPE.with(|icons| icons.borrow_mut().clear()));
            theme
        });
    }
    THEME.with(Clone::clone)
}

/// The `Icon=` of the desktop entry at `path`: a name in the theme, or a
/// path to a picture (left out when symbolic, a picture has one style).
fn desktop_entry_icon(path: &Path, symbolic: bool) -> Option<gio::Icon> {
    let name = DESKTOP_ENTRIES.with(|entries| {
        entries
            .borrow_mut()
            .entry(path.to_owned())
            .or_insert_with(|| {
                let file = glib::KeyFile::new();
                file.load_from_file(path, glib::KeyFileFlags::NONE).ok()?;
                let name = file.string("Desktop Entry", "Icon").ok()?;
                Some(name.trim().to_owned()).filter(|name| !name.is_empty())
            })
            .clone()
    })?;
    if Path::new(&name).is_absolute() {
        return (!symbolic).then(|| gio::FileIcon::new(&gio::File::for_path(&name)).upcast());
    }
    // Some entries give the name with an extension.
    let name = name.strip_suffix(".png").or_else(|| name.strip_suffix(".svg")).unwrap_or(&name);
    Some(themed(&[name, "application-x-executable"], symbolic))
}

/// The home directory and the special directories of `xdg-user-dirs`
/// (Documents, Downloads, ... under their localized names), with their
/// icons. Ones that are not set point to the home directory, which keeps
/// its own icon.
fn special_dirs() -> HashMap<PathBuf, &'static str> {
    let home = glib::home_dir();
    let mut dirs = HashMap::new();
    for (directory, icon) in [
        (glib::UserDirectory::Desktop, "user-desktop"),
        (glib::UserDirectory::Documents, "folder-documents"),
        (glib::UserDirectory::Downloads, "folder-download"),
        (glib::UserDirectory::Music, "folder-music"),
        (glib::UserDirectory::Pictures, "folder-pictures"),
        (glib::UserDirectory::PublicShare, "folder-publicshare"),
        (glib::UserDirectory::Templates, "folder-templates"),
        (glib::UserDirectory::Videos, "folder-videos"),
    ] {
        if let Some(path) = glib::user_special_dir(directory)
            && path != home
        {
            dirs.insert(path, icon);
        }
    }
    dirs.insert(home, "user-home");
    dirs
}

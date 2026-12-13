//! Everything above one file panel, as in the original:
//!
//! 1. drive bar (`dskLeft` / `dskRight`): the source bookmarks
//!    (`source-bookmarks.toml`, not in the original), then a button per
//!    mounted file system, the ones holding the current directory
//!    highlighted,
//! 2. header: drive menu button, free space, and the buttons `*` (directory
//!    hotlist), `/`, `..`, `~` and `<` / `>` (the other panel's directory),
//! 3. tabs (`nbLeft` / `nbRight`): for now the single tab of the panel.
//!
//! The buttons act on their own panel, which becomes active first.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use dc_core::command::Command;
use dc_core::format;
use dc_i18n::{fill, gettext, pgettext};
use dc_core::source_bookmarks::{Bookmark, BookmarksError, SourceBookmarks, Target};
use dc_vfs::mounts::{self, DriveKind, MountPoint};
use gtk::prelude::*;
use gtk::{gdk, gio, glib};

use crate::commander::Commander;
use crate::dialogs;
use crate::opener::{Link, Opener};
use crate::panel_view;
use crate::source_bookmarks::BookmarksFile;
use crate::texts;
use crate::wrap_layout::WrapLayout;

/// Builds the column of panel `side` (0 left, 1 right) around its view.
pub fn build(commander: &Rc<Commander>, side: usize, drives: &[MountPoint], bookmarks: &BookmarksFile) -> gtk::Box {
    let panel = Rc::clone(&commander.panels()[side]);
    let column = gtk::Box::new(gtk::Orientation::Vertical, 0);

    let (opener, files) = Opener::new(commander, side, panel.widget());
    let drive_bar = DriveBar::new(&opener, drives);
    let header = header(commander, side, &opener, drives);
    let (tabs, tab_label) = tabs();
    column.append(&drive_bar.widget);
    column.append(&header.row);
    column.append(&tabs);
    column.append(&files);

    let dropping = Rc::downgrade(commander);
    panel.connect_dropped(move |files, dir, mode, at| {
        if let Some(commander) = dropping.upgrade() {
            commander.drop_files(side, files, &dir, mode, at);
        }
    });
    column.add_controller(panel_drop_target(commander, side, &column));

    let (weak, named) = (Rc::downgrade(&drive_bar), Rc::downgrade(&panel));
    bookmarks.connect_changed(move |bookmarks| {
        if let Some(bar) = weak.upgrade() {
            bar.fill(bookmarks);
        }
        if let Some(panel) = named.upgrade() {
            panel.set_bookmarks(bookmarks.as_ref().ok().map(|bookmarks| Rc::new(bookmarks.clone())));
        }
    });
    let view = Rc::downgrade(&panel);
    panel.connect_path_changed(move |path| {
        opener.panel_moved(path);
        drive_bar.highlight(path);
        header.show_free_space(path);
        let found = view.upgrade().is_some_and(|view| view.is_found());
        tab_label.set_text(&if found { gettext("Search result") } else { tab_title(path) });
    });
    column
}

/// Files dropped anywhere on the column of a panel, but a directory row
/// (that one takes them itself): into the directory the panel shows. Not
/// into an archive or a list of items found.
fn panel_drop_target(commander: &Rc<Commander>, side: usize, column: &gtk::Box) -> gtk::DropTarget {
    let target = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY | gdk::DragAction::MOVE);
    let accepting = Rc::downgrade(commander);
    target.connect_accept(move |_, drop| {
        let Some(commander) = accepting.upgrade() else { return false };
        let panel = &commander.panels()[side];
        !panel.in_archive() && !panel.is_found() && !panel_view::pointless_drop(drop, &panel.path())
    });
    let highlighted = column.downgrade();
    target.connect_enter(move |target, _, _| {
        if let Some(column) = highlighted.upgrade() {
            column.add_css_class("dc-drop-panel");
        }
        panel_view::drop_action(target)
    });
    target.connect_motion(|target, _, _| panel_view::drop_action(target));
    let highlighted = column.downgrade();
    target.connect_leave(move |_| {
        if let Some(column) = highlighted.upgrade() {
            column.remove_css_class("dc-drop-panel");
        }
    });
    let dropping = Rc::downgrade(commander);
    target.connect_drop(move |target, value, x, y| {
        let (Some(commander), Ok(files)) = (dropping.upgrade(), value.get::<gdk::FileList>()) else { return false };
        let paths: Vec<PathBuf> = files.files().iter().filter_map(gio::prelude::FileExt::path).collect();
        if paths.is_empty() {
            return false;
        }
        let panel = &commander.panels()[side];
        let dir = panel.path();
        let at = panel_view::menu_point(panel, target.widget(), x, y);
        commander.drop_files(side, paths, &dir, panel_view::drop_mode(target), at);
        true
    });
    target
}

/// The bar of drives, after the source bookmarks (`source-bookmarks.toml`),
/// which are bold in the accent; drives hidden there, or mounted where a
/// bookmark leads, are left out (the drive menu of the header keeps them).
/// More lines when they do not fit, as in the original.
struct DriveBar {
    widget: gtk::Box,
    opener: Rc<Opener>,
    drives: Vec<MountPoint>,
    /// The bookmarks of the bar itself, each with every local directory it
    /// and the bookmarks in it lead to.
    own: RefCell<Vec<(Vec<PathBuf>, gtk::Widget)>>,
    drive_buttons: RefCell<Vec<(PathBuf, gtk::Widget)>>,
    /// The panel's directory, for highlighting again after a new filling.
    path: RefCell<PathBuf>,
}

impl DriveBar {
    fn new(opener: &Rc<Opener>, drives: &[MountPoint]) -> Rc<Self> {
        let widget = WrapLayout::new_box();
        widget.add_css_class("dc-bar");
        Rc::new(Self {
            widget,
            opener: Rc::clone(opener),
            drives: drives.to_vec(),
            own: RefCell::default(),
            drive_buttons: RefCell::default(),
            path: RefCell::default(),
        })
    }

    /// The bookmarks, then the drives; a broken file as a warning button
    /// in front of the drives.
    fn fill(&self, bookmarks: &Result<SourceBookmarks, BookmarksError>) {
        while let Some(child) = self.widget.first_child() {
            self.widget.remove(&child);
        }
        let mut own = Vec::new();
        // Hidden by the list, or standing in the bar as a bookmark already.
        let own_dirs = bookmarks.as_ref().map(|bookmarks| bookmarks.own_dirs(&glib::home_dir(), |name| std::env::var_os(name)));
        let hidden = |drive: &MountPoint| {
            bookmarks.as_ref().is_ok_and(|bookmarks| bookmarks.hides_source(&drive.path, &drive.display_name()))
                || own_dirs.as_ref().is_ok_and(|dirs| dirs.contains(&drive.path))
        };
        match bookmarks {
            Ok(bookmarks) => {
                for bookmark in &bookmarks.list {
                    let mut paths = Vec::new();
                    let button = bookmark_widget(&self.opener, bookmark, None, &[], &mut paths);
                    self.widget.append(&button);
                    own.push((paths, button));
                }
            }
            Err(error) => self.widget.append(&bookmarks_error_button(error)),
        }
        let mut drive_buttons = Vec::new();
        for drive in self.drives.iter().filter(|drive| !hidden(drive)) {
            let button = drive_button(&self.opener, drive, true);
            self.widget.append(&button);
            drive_buttons.push((drive.path.clone(), button.upcast()));
        }
        *self.own.borrow_mut() = own;
        *self.drive_buttons.borrow_mut() = drive_buttons;
        let path = self.path.borrow().clone();
        self.highlight(&path);
    }

    /// The drive holding `path` and the bookmark of the bar leading the
    /// deepest into it (itself or one in it), each highlighted.
    fn highlight(&self, path: &Path) {
        path.clone_into(&mut self.path.borrow_mut());
        let own = self.own.borrow();
        let bookmark = deepest(own.iter().map(|(paths, _)| paths.as_slice()), path);
        for (index, (_, button)) in own.iter().enumerate() {
            set_current(button, Some(index) == bookmark);
        }
        let drives = self.drive_buttons.borrow();
        let drive = deepest(drives.iter().map(|(drive, _)| std::slice::from_ref(drive)), path);
        for (index, (_, button)) in drives.iter().enumerate() {
            set_current(button, Some(index) == drive);
        }
    }
}

fn set_current(button: &gtk::Widget, current: bool) {
    if current {
        button.add_css_class("dc-current-drive");
    } else {
        button.remove_css_class("dc-current-drive");
    }
}

/// The button of `bookmark`: a click leads to its path, or with bookmarks
/// in it opens them (its own path first, as "All"), nested menus to any
/// depth. `inherited` is the text
/// for "cannot be opened" from above, `menus` the menus it lies in (all
/// close on a click), from the bar. Every local directory it and the
/// bookmarks in it lead to goes into `paths`.
fn bookmark_widget(
    opener: &Rc<Opener>,
    bookmark: &Bookmark,
    inherited: Option<&str>,
    menus: &[glib::WeakRef<gtk::Popover>],
    paths: &mut Vec<PathBuf>,
) -> gtk::Widget {
    let target = bookmark.target(&glib::home_dir(), |name| std::env::var_os(name));
    paths.extend(target.as_ref().and_then(Target::local_dir).map(Path::to_path_buf));
    let content = bookmark_content(&bookmark.name, bookmark.icon.as_deref(), target.as_ref());
    let unavailable = bookmark.unavailable_or(inherited);
    let link = target.map(|target| Link { target, unavailable: unavailable.map(Rc::from), name: Some(Rc::from(bookmark.name.as_str())) });
    let in_menu = !menus.is_empty();
    let widget: gtk::Widget = if bookmark.children.is_empty() {
        let button = target_button(opener, &content, link);
        close_on_click(&button, menus);
        button.upcast()
    } else {
        // A click always opens the menu (Jirka 13. 12. 2026). Its own
        // source, when it has one, is the first item, "All", then the
        // sources in it after a line.
        let menu = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let popover = gtk::Popover::builder().child(&menu).build();
        let mut inner = menus.to_vec();
        inner.push(popover.downgrade());
        let tooltip = link.as_ref().map(|link| target_tooltip(&link.target));
        if let Some(link) = link {
            let all = pgettext("source bookmark", "All");
            let all_content = bookmark_content(&all, bookmark.icon.as_deref(), Some(&link.target));
            let button = target_button(opener, &all_content, Some(link));
            close_on_click(&button, &inner);
            button.add_css_class("dc-source-bookmark");
            menu.append(&button);
            menu.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        }
        for child in &bookmark.children {
            menu.append(&bookmark_widget(opener, child, unavailable, &inner, paths));
        }
        // In a menu the bookmarks in it open beside it, as in a browser.
        let direction = if in_menu { gtk::ArrowType::Right } else { gtk::ArrowType::Down };
        let button = gtk::MenuButton::builder()
            .child(&content)
            .popover(&popover)
            .direction(direction)
            .always_show_arrow(true)
            .focusable(false)
            .focus_on_click(false)
            .build();
        button.set_tooltip_text(tooltip.as_deref());
        button.upcast()
    };
    widget.add_css_class("flat");
    widget.add_css_class("dc-source-bookmark");
    widget
}

/// Icon and name of a bookmark.
fn bookmark_content(name: &str, icon: Option<&str>, target: Option<&Target>) -> gtk::Box {
    let icon = icon.unwrap_or(match target {
        Some(Target::Uri(_)) => "folder-remote",
        Some(Target::Gocryptfs(_)) => "channel-secure-symbolic",
        Some(Target::Local(path)) if *path == glib::home_dir() => "user-home",
        _ => "folder",
    });
    let content = gtk::Box::builder().spacing(4).build();
    content.append(&gtk::Image::from_icon_name(icon));
    content.append(&bar_label(name));
    content
}

/// A name on a button of the bar: long ones shortened in the middle (a
/// mount point of Docker is a hash of 64 characters), so that a long name
/// does not make the whole panel wide. The tooltip has it whole.
fn bar_label(text: &str) -> gtk::Label {
    gtk::Label::builder().label(text).ellipsize(gtk::pango::EllipsizeMode::Middle).max_width_chars(28).build()
}

fn target_tooltip(target: &Target) -> String {
    match target {
        Target::Local(path) => path.display().to_string(),
        Target::Uri(uri) => uri.clone(),
        Target::Gocryptfs(vault) => fill(
            &gettext("{path} (encrypted folder {encrypted})"),
            &[("path", &vault.mountpoint.display()), ("encrypted", &vault.cipher_dir.display())],
        ),
    }
}

/// A flat button leading to `link`; insensitive without one.
fn target_button(opener: &Rc<Opener>, content: &gtk::Box, link: Option<Link>) -> gtk::Button {
    let button = gtk::Button::builder().child(content).focusable(false).focus_on_click(false).build();
    button.add_css_class("flat");
    match link {
        Some(link) => {
            button.set_tooltip_text(Some(&target_tooltip(&link.target)));
            let opener = Rc::downgrade(opener);
            button.connect_clicked(move |_| {
                if let Some(opener) = opener.upgrade() {
                    opener.open_link(&link);
                }
            });
        }
        None => button.set_sensitive(false),
    }
    button
}

/// A click on `button` closes `menus`, the menus it lies in.
fn close_on_click(button: &gtk::Button, menus: &[glib::WeakRef<gtk::Popover>]) {
    if menus.is_empty() {
        return;
    }
    let menus = menus.to_vec();
    button.connect_clicked(move |_| pop_down(&menus));
}

/// Closes `menus`, the innermost first.
fn pop_down(menus: &[glib::WeakRef<gtk::Popover>]) {
    for popover in menus.iter().rev().filter_map(glib::WeakRef::upgrade) {
        popover.popdown();
    }
}

/// `source-bookmarks.toml` cannot be used: a warning in the bar, the reason
/// in its tooltip and on a click.
fn bookmarks_error_button(error: &BookmarksError) -> gtk::Button {
    let (message, reason) = (error.to_string(), error.reason.clone());
    let button = gtk::Button::builder()
        .icon_name("dialog-warning")
        .tooltip_text(format!("{message}\n{reason}"))
        .focusable(false)
        .focus_on_click(false)
        .build();
    button.add_css_class("flat");
    button.connect_clicked(move |button| {
        let window = button.root().and_downcast::<gtk::Window>();
        dialogs::show_error(window.as_ref(), &message, &reason);
    });
    button
}

/// Icon and name; a click shows the drive in the panel of the opener.
fn drive_button(opener: &Rc<Opener>, drive: &MountPoint, flat: bool) -> gtk::Button {
    let content = gtk::Box::builder().spacing(4).build();
    content.append(&gtk::Image::from_icon_name(drive_icon(drive.kind)));
    content.append(&bar_label(&drive.display_name()));
    let tooltip = if drive.fs_type.is_empty() {
        drive.path.display().to_string()
    } else {
        fill(&dc_i18n::pgettext("drive tooltip", "{path} ({type})"), &[("path", &drive.path.display()), ("type", &drive.fs_type)])
    };
    let button = gtk::Button::builder()
        .child(&content)
        .tooltip_text(tooltip)
        .focusable(false)
        .focus_on_click(false)
        .build();
    if flat {
        button.add_css_class("flat");
    }
    let (opener, path) = (Rc::downgrade(opener), drive.path.clone());
    button.connect_clicked(move |_| {
        if let Some(opener) = opener.upgrade() {
            opener.open_link(&Link { target: Target::Local(path.clone()), unavailable: None, name: None });
        }
    });
    button
}

struct Header {
    row: gtk::Box,
    free_space: gtk::Label,
}

impl Header {
    /// "711.6 G free", the tooltip with the total (`rsFreeMsgShort` / `rsFreeMsg`).
    fn show_free_space(&self, path: &Path) {
        let Some(space) = mounts::free_space(path) else {
            self.free_space.set_text("");
            self.free_space.set_tooltip_text(None);
            return;
        };
        let (free, total) = (format::size(space.free), format::size(space.total));
        self.free_space.set_text(&fill(&gettext("{free} free"), &[("free", &free)]));
        self.free_space
            .set_tooltip_text(Some(&fill(&gettext("{free} of {total} free"), &[("free", &free), ("total", &total)])));
    }
}

fn header(commander: &Rc<Commander>, side: usize, opener: &Rc<Opener>, drives: &[MountPoint]) -> Header {
    let row = gtk::Box::builder().spacing(2).build();
    row.add_css_class("dc-bar");

    // Drive menu (`actLeftOpenDrives`): the root and all drives.
    let menu = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let popover = gtk::Popover::builder().child(&menu).build();
    let root = MountPoint {
        path: PathBuf::from("/"),
        device: String::new(),
        fs_type: String::new(),
        kind: DriveKind::HardDisk,
    };
    for drive in std::iter::once(&root).chain(drives) {
        let button = drive_button(opener, drive, true);
        let popover = popover.downgrade();
        button.connect_clicked(move |_| {
            if let Some(popover) = popover.upgrade() {
                popover.popdown();
            }
        });
        menu.append(&button);
    }
    let drive_menu = gtk::MenuButton::builder()
        .icon_name("drive-harddisk")
        .popover(&popover)
        .tooltip_text(gettext("Open drive list"))
        .focusable(false)
        .build();
    drive_menu.add_css_class("flat");
    row.append(&drive_menu);

    let free_space = gtk::Label::builder().hexpand(true).build();
    row.append(&free_space);

    let equal = if side == 0 {
        ("<", gettext("Show current directory of the right panel in the left panel"), Some(Command::LeftEqualRight))
    } else {
        (">", gettext("Show current directory of the left panel in the right panel"), Some(Command::RightEqualLeft))
    };
    let buttons = [
        ("*", gettext("Directory Hotlist"), None),
        ("/", gettext("Go to root directory"), Some(Command::ChangeDirToRoot)),
        ("..", gettext("Go to parent directory"), Some(Command::ChangeDirToParent)),
        ("~", gettext("Go to home directory"), Some(Command::ChangeDirToHome)),
        equal,
    ];
    for (caption, hint, command) in buttons {
        let button = gtk::Button::builder().label(caption).focusable(false).focus_on_click(false).build();
        button.add_css_class("flat");
        if let Some(command) = command {
            button.set_tooltip_text(Some(&hint));
            let commander = Rc::downgrade(commander);
            button.connect_clicked(move |_| {
                if let Some(commander) = commander.upgrade() {
                    commander.execute_on(side, command);
                }
            });
        } else {
            button.set_sensitive(false);
            button.set_tooltip_text(Some(&fill(
                &dc_i18n::pgettext("tooltip of a disabled button", "{hint} - {reason}"),
                &[("hint", &hint), ("reason", &texts::not_implemented())],
            )));
        }
        row.append(&button);
    }

    Header { row, free_space }
}

/// Tab strip with the panel's only tab until tabs exist (`nbLeft` of the original).
fn tabs() -> (gtk::Box, gtk::Label) {
    let strip = gtk::Box::builder().margin_start(4).margin_top(2).build();
    let label = gtk::Label::new(None);
    label.add_css_class("dc-tab");
    strip.append(&label);
    (strip, label)
}

/// Tab caption: the directory name, `/` for the root.
fn tab_title(path: &Path) -> String {
    path.file_name().map_or_else(|| path.display().to_string(), |name| name.to_string_lossy().into_owned())
}

/// The entry of `entries` (each with its directories) with the deepest
/// directory holding `path`.
fn deepest<'a>(entries: impl Iterator<Item = &'a [PathBuf]>, path: &Path) -> Option<usize> {
    entries
        .enumerate()
        .flat_map(|(index, dirs)| dirs.iter().map(move |dir| (index, dir)))
        .filter(|(_, dir)| path.starts_with(dir))
        .max_by_key(|(_, dir)| dir.components().count())
        .map(|(index, _)| index)
}

/// Icons of the original's theme (`devices`).
fn drive_icon(kind: DriveKind) -> &'static str {
    match kind {
        DriveKind::HardDisk => "drive-harddisk",
        DriveKind::Removable => "drive-removable-media-usb",
        DriveKind::Optical => "drive-optical",
        DriveKind::Network => "network-wired",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_drive_is_the_deepest_directory() {
        let drives: Vec<Vec<PathBuf>> =
            vec![vec!["/home".into()], vec!["/var/log".into()], vec!["/x".into(), "/home/jirka/mnt".into()], vec![]];
        let current = |path: &str| deepest(drives.iter().map(Vec::as_slice), Path::new(path));
        assert_eq!(current("/home/jirka/x"), Some(0));
        assert_eq!(current("/home/jirka/mnt/y"), Some(2));
        assert_eq!(current("/usr"), None);
        assert_eq!(tab_title(Path::new("/usr/lib/doublecmd")), "doublecmd");
        assert_eq!(tab_title(Path::new("/")), "/");
    }
}

//! Everything above one file panel, as in the original:
//!
//! 1. drive bar (`dskLeft` / `dskRight`): the user's own places
//!    (`places.toml`, not in the original), then a button per mounted file
//!    system, the ones holding the current directory highlighted,
//! 2. header: drive menu button, free space, and the buttons `*` (directory
//!    hotlist), `/`, `..`, `~` and `<` / `>` (the other panel's directory),
//! 3. tabs (`nbLeft` / `nbRight`): for now the single tab of the panel.
//!
//! The buttons act on their own panel, which becomes active first.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};

use dc_core::command::Command;
use dc_core::format;
use dc_i18n::{fill, gettext};
use dc_core::places::{Place, Places, PlacesError, Target};
use dc_vfs::mounts::{self, DriveKind, MountPoint};
use gtk::prelude::*;
use gtk::{gio, glib};

use crate::commander::Commander;
use crate::dialogs;
use crate::own_places::OwnPlaces;
use crate::texts;
use crate::wrap_layout::WrapLayout;

/// Builds the column of panel `side` (0 left, 1 right) around its view.
pub fn build(commander: &Rc<Commander>, side: usize, drives: &[MountPoint], places: &OwnPlaces) -> gtk::Box {
    let panel = Rc::clone(&commander.panels()[side]);
    let column = gtk::Box::new(gtk::Orientation::Vertical, 0);

    let drive_bar = DriveBar::new(commander, side, drives);
    let header = header(commander, side, drives);
    let (tabs, tab_label) = tabs();
    column.append(&drive_bar.widget);
    column.append(&header.row);
    column.append(&tabs);
    column.append(panel.widget());

    let (weak, named) = (Rc::downgrade(&drive_bar), Rc::downgrade(&panel));
    places.connect_changed(move |places| {
        if let Some(bar) = weak.upgrade() {
            bar.fill(places);
        }
        if let Some(panel) = named.upgrade() {
            panel.set_places(places.as_ref().ok().map(|places| Rc::new(places.clone())));
        }
    });
    let view = Rc::downgrade(&panel);
    panel.connect_path_changed(move |path| {
        drive_bar.highlight(path);
        header.show_free_space(path);
        let found = view.upgrade().is_some_and(|view| view.is_found());
        tab_label.set_text(&if found { gettext("Search result") } else { tab_title(path) });
    });
    column
}

/// The bar of drives, after the user's own places (`places.toml`), which
/// are bold in the accent; drives hidden there, or mounted where an own
/// place leads, are left out (the drive menu of the header keeps them). More lines when they do not fit, as in
/// the original.
struct DriveBar {
    widget: gtk::Box,
    commander: Weak<Commander>,
    side: usize,
    drives: Vec<MountPoint>,
    /// The own places with every local directory they lead to (items too).
    own: RefCell<Vec<(Vec<PathBuf>, gtk::Widget)>>,
    drive_buttons: RefCell<Vec<(PathBuf, gtk::Widget)>>,
    /// The panel's directory, for highlighting again after a new filling.
    path: RefCell<PathBuf>,
}

impl DriveBar {
    fn new(commander: &Rc<Commander>, side: usize, drives: &[MountPoint]) -> Rc<Self> {
        let widget = WrapLayout::new_box();
        widget.add_css_class("dc-bar");
        Rc::new(Self {
            widget,
            commander: Rc::downgrade(commander),
            side,
            drives: drives.to_vec(),
            own: RefCell::default(),
            drive_buttons: RefCell::default(),
            path: RefCell::default(),
        })
    }

    /// The own places, then the drives; a broken file as a warning button
    /// in front of the drives.
    fn fill(&self, places: &Result<Places, PlacesError>) {
        let Some(commander) = self.commander.upgrade() else { return };
        while let Some(child) = self.widget.first_child() {
            self.widget.remove(&child);
        }
        let mut own = Vec::new();
        // Hidden by the list, or standing in the bar as an own place already.
        let own_dirs = places.as_ref().map(|places| places.own_dirs(&glib::home_dir(), |name| std::env::var_os(name)));
        let hidden = |drive: &MountPoint| {
            places.as_ref().is_ok_and(|places| places.hides_drive(&drive.path, &drive.display_name()))
                || own_dirs.as_ref().is_ok_and(|dirs| dirs.contains(&drive.path))
        };
        match places {
            Ok(places) => {
                for place in &places.list {
                    let (button, paths) = own_place_button(&commander, self.side, place);
                    self.widget.append(&button);
                    own.push((paths, button));
                }
            }
            Err(error) => self.widget.append(&places_error_button(error)),
        }
        let mut drive_buttons = Vec::new();
        for drive in self.drives.iter().filter(|drive| !hidden(drive)) {
            let button = drive_button(&commander, self.side, drive, true);
            self.widget.append(&button);
            drive_buttons.push((drive.path.clone(), button.upcast()));
        }
        *self.own.borrow_mut() = own;
        *self.drive_buttons.borrow_mut() = drive_buttons;
        let path = self.path.borrow().clone();
        self.highlight(&path);
    }

    /// The drive holding `path` and the own place leading the deepest into
    /// it, each highlighted.
    fn highlight(&self, path: &Path) {
        path.clone_into(&mut self.path.borrow_mut());
        let own = self.own.borrow();
        let place = deepest(own.iter().map(|(paths, _)| paths.as_slice()), path);
        for (index, (_, button)) in own.iter().enumerate() {
            set_current(button, Some(index) == place);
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

/// The button of an own place: a click leads to its path, the arrow opens
/// its items. Also every local directory it leads to.
fn own_place_button(commander: &Rc<Commander>, side: usize, place: &Place) -> (gtk::Widget, Vec<PathBuf>) {
    let target = place.path.as_deref().and_then(config_target);
    let content = place_content(&place.name, place.icon.as_deref(), target.as_ref());
    let mut paths: Vec<PathBuf> = local_path(target.as_ref()).into_iter().collect();
    let unavailable: Option<Rc<str>> = place.unavailable.as_deref().map(Rc::from);
    let widget: gtk::Widget = if place.items.is_empty() {
        target_button(commander, side, &content, target.map(|target| Link { target, unavailable })).upcast()
    } else {
        let menu = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let popover = gtk::Popover::builder().child(&menu).build();
        for item in &place.items {
            let target = config_target(&item.path);
            paths.extend(local_path(target.as_ref()));
            let content = place_content(&item.name, item.icon.as_deref(), target.as_ref());
            let unavailable = place.unavailable_of(item).map(Rc::from);
            let button = target_button(commander, side, &content, target.map(|target| Link { target, unavailable }));
            button.add_css_class("dc-own-place");
            close_on_click(&button, &popover);
            menu.append(&button);
        }
        if let Some(target) = target {
            let link = Link { target, unavailable };
            let button = adw::SplitButton::builder()
                .child(&content)
                .popover(&popover)
                .focusable(false)
                .focus_on_click(false)
                .tooltip_text(target_tooltip(&link.target))
                .build();
            let commander = Rc::downgrade(commander);
            button.connect_clicked(move |_| {
                if let Some(commander) = commander.upgrade() {
                    open_link(&commander, side, &link);
                }
            });
            button.upcast()
        } else {
            gtk::MenuButton::builder()
                .child(&content)
                .popover(&popover)
                .focusable(false)
                .focus_on_click(false)
                .build()
                .upcast()
        }
    };
    widget.add_css_class("flat");
    widget.add_css_class("dc-own-place");
    (widget, paths)
}

/// What a path of `places.toml` leads to, in the user's environment.
fn config_target(text: &str) -> Option<Target> {
    Target::parse(text, &glib::home_dir(), |name| std::env::var_os(name))
}

fn local_path(target: Option<&Target>) -> Option<PathBuf> {
    match target {
        Some(Target::Local(path)) => Some(path.clone()),
        _ => None,
    }
}

/// Icon and name of an own place.
fn place_content(name: &str, icon: Option<&str>, target: Option<&Target>) -> gtk::Box {
    let icon = icon.unwrap_or(match target {
        Some(Target::Uri(_)) => "folder-remote",
        Some(Target::Local(path)) if *path == glib::home_dir() => "user-home",
        _ => "folder",
    });
    let content = gtk::Box::builder().spacing(4).build();
    content.append(&gtk::Image::from_icon_name(icon));
    content.append(&gtk::Label::new(Some(name)));
    content
}

fn target_tooltip(target: &Target) -> String {
    match target {
        Target::Local(path) => path.display().to_string(),
        Target::Uri(uri) => uri.clone(),
    }
}

/// Where an own place or item leads, and the user's words for when it
/// cannot be opened.
struct Link {
    target: Target,
    unavailable: Option<Rc<str>>,
}

/// A flat button leading to `link`; insensitive without one.
fn target_button(commander: &Rc<Commander>, side: usize, content: &gtk::Box, link: Option<Link>) -> gtk::Button {
    let button = gtk::Button::builder().child(content).focusable(false).focus_on_click(false).build();
    button.add_css_class("flat");
    match link {
        Some(link) => {
            button.set_tooltip_text(Some(&target_tooltip(&link.target)));
            let commander = Rc::downgrade(commander);
            button.connect_clicked(move |_| {
                if let Some(commander) = commander.upgrade() {
                    open_link(&commander, side, &link);
                }
            });
        }
        None => button.set_sensitive(false),
    }
    button
}

fn close_on_click(button: &gtk::Button, popover: &gtk::Popover) {
    let popover = popover.downgrade();
    button.connect_clicked(move |_| {
        if let Some(popover) = popover.upgrade() {
            popover.popdown();
        }
    });
}

/// Shows where `link` leads in the panel of `side`; a URI is mounted first
/// (GIO and gvfs, asking for a password in a window when needed) and shown
/// through the local path gvfs gives it. When it cannot be opened, the
/// user's own words of the link come first, the system's reason below.
fn open_link(commander: &Rc<Commander>, side: usize, link: &Link) {
    let unavailable = link.unavailable.clone();
    let uri = match &link.target {
        Target::Local(path) => return show_link_dir(commander, side, path.clone(), unavailable.as_deref()),
        Target::Uri(uri) => uri.clone(),
    };
    let window = commander.panels()[side].window();
    let file = gio::File::for_uri(&uri);
    let operation = gtk::MountOperation::new(window.as_ref());
    let message = fill(&gettext("Cannot open {place}"), &[("place", &uri)]);
    let no_path = gettext("The system gives it no local path; it needs gvfs and its gvfsd-fuse.");
    let (commander, mounted) = (Rc::downgrade(commander), file.clone());
    file.mount_enclosing_volume(gio::MountMountFlags::NONE, Some(&operation), None::<&gio::Cancellable>, move |result| {
        let detail = match result {
            Err(error) if !error.matches(gio::IOErrorEnum::AlreadyMounted) => error.message().to_owned(),
            _ => match (commander.upgrade(), mounted.path()) {
                (Some(commander), Some(path)) => return show_link_dir(&commander, side, path, unavailable.as_deref()),
                (None, _) => return,
                (Some(_), None) => no_path,
            },
        };
        match unavailable {
            Some(words) => dialogs::show_error(window.as_ref(), &words, &format!("{message}\n{detail}")),
            None => dialogs::show_error(window.as_ref(), &message, &detail),
        }
    });
}

/// `path` of an own link in the panel of `side`; when it cannot be listed,
/// the user's words (if any) above the error.
fn show_link_dir(commander: &Rc<Commander>, side: usize, path: PathBuf, unavailable: Option<&str>) {
    commander.set_active(side);
    let panel = &commander.panels()[side];
    if let Err(err) = panel.try_change_dir(path, None) {
        match unavailable {
            Some(words) => dialogs::show_error(panel.window().as_ref(), words, &format!("{err}\n{}", err.reason())),
            None => panel.show_error(&err),
        }
    }
    panel.focus();
}

/// `places.toml` cannot be used: a warning in the bar, the reason in its
/// tooltip and on a click.
fn places_error_button(error: &PlacesError) -> gtk::Button {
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

/// Icon and name; a click shows the drive in the panel of `side`.
fn drive_button(commander: &Rc<Commander>, side: usize, drive: &MountPoint, flat: bool) -> gtk::Button {
    let content = gtk::Box::builder().spacing(4).build();
    content.append(&gtk::Image::from_icon_name(drive_icon(drive.kind)));
    content.append(&gtk::Label::new(Some(&drive.display_name())));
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
    let (commander, path) = (Rc::downgrade(commander), drive.path.clone());
    button.connect_clicked(move |_| {
        if let Some(commander) = commander.upgrade() {
            show_in_panel(&commander, side, path.clone());
        }
    });
    button
}

fn show_in_panel(commander: &Rc<Commander>, side: usize, path: PathBuf) {
    commander.set_active(side);
    let panel = &commander.panels()[side];
    panel.change_dir(path);
    panel.focus();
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

fn header(commander: &Rc<Commander>, side: usize, drives: &[MountPoint]) -> Header {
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
        let button = drive_button(commander, side, drive, true);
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

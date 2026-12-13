//! One file panel: path header, file list and status line.
//!
//! The list only renders [`Panel`] state. Sorting, cursor movement on
//! navigation and selection all live in `dc-core`, column headers just
//! show the sort indicator and report clicks.

use std::cell::{Cell, Ref, RefCell};
use std::collections::{HashMap, VecDeque};
use std::ffi::{OsStr, OsString};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use dc_core::command::{Direction, RangeStep};
use dc_core::mask::MaskList;
use dc_core::quick_search::{Pattern, TYPING_TIMEOUT, TypeAhead};
use dc_core::path_input::{self, Destination};
use dc_core::source_bookmarks::SourceBookmarks;
use dc_core::{EntryUpdate, Panel, SortColumn, SortDirection, Sorting, TargetScope, format};
use dc_i18n::{N_, fill, gettext, ngettext, npgettext, plural_count};
use dc_vfs::watch::WatchEvent;
use dc_vfs::{EntryKind, Vfs};
use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use jiff::tz::TimeZone;

use crate::dialogs;
use crate::file_icon::{FileIcon, file_icon, link_emblem};
use crate::file_row::{FileRow, Glow, RowTexts, glow_columns};
use crate::settings::IconStyle;
use crate::panel_terminal::PanelTerminal;
use crate::pixels::Pixels;
use crate::quick_view::{Place, Subject};
use crate::path_edit::PathEdit;
use crate::rename_edit::RenameEdit;
use crate::watcher::{Batch, Watcher};

/// Sort key, column id, title (translated when the columns are built).
const COLUMNS: [(SortColumn, &str, &str); 5] = [
    (SortColumn::Name, "name", N_("Name")),
    (SortColumn::Extension, "ext", N_("Ext")),
    (SortColumn::Size, "size", N_("Size")),
    (SortColumn::Modified, "date", N_("Date")),
    (SortColumn::Attributes, "attr", N_("Attr")),
];

pub struct PanelView {
    panel: RefCell<Panel>,
    /// What is browsed: the local file system and archives in it.
    source: Arc<Vfs>,
    tz: TimeZone,
    store: gio::ListStore,
    selection: gtk::SingleSelection,
    /// Details: one row per item, all columns.
    column_view: gtk::ColumnView,
    /// List: names only, in columns side by side, scrolled horizontally.
    grid_view: gtk::GridView,
    /// Icons: icons or previews with names, in rows, scrolled vertically.
    icon_view: gtk::GridView,
    /// Sort headers above the list and icons views: the details columns
    /// without rows, so they look and work exactly as the details header.
    sort_headers: [gtk::ColumnView; 2],
    /// Previews of images in the icons view.
    thumbnails: RefCell<Thumbnails>,
    /// Shows one of the two views; both are views of the same rows.
    views: gtk::Stack,
    /// Renaming in place, laid over the views.
    rename: RenameEdit,
    mode: Cell<ViewMode>,
    /// Last seen height of a details row, the list view uses the same.
    details_row_height: Cell<i32>,
    /// The path above the list, and its editing (`cm_EditPath`, a double
    /// click on the path).
    path_edit: PathEdit,
    /// Counts the texts typed, so that a late answer about an older one
    /// does not label the button.
    path_hint: Cell<u64>,
    /// Told the text of the path entry on Enter; the entry stays open
    /// until [`PanelView::end_path_edit`].
    path_entered: RefCell<Option<PathEntered>>,
    status_label: gtk::Label,
    root: gtk::Box,
    /// Set while the view itself moves the cursor, so the selection
    /// callback does not write the same position back.
    syncing: Cell<bool>,
    type_ahead: RefCell<TypeAhead>,
    path_listeners: RefCell<Vec<PathListener>>,
    /// The source bookmarks, naming directories in the path line.
    bookmarks: RefCell<Option<Rc<SourceBookmarks>>>,
    /// Told when the item under the cursor may have changed (the quick view).
    cursor_listeners: RefCell<Vec<Box<dyn Fn()>>>,
    /// Scroll position of directories left for a subdirectory, restored
    /// when coming back up, so the list looks as it did before.
    scroll_memory: RefCell<HashMap<PathBuf, (ViewMode, f64)>>,
    size_jobs: RefCell<SizeJobs>,
    /// The panel's terminal (F9), made when first shown, then kept in the
    /// panel's directory until its shell exits.
    terminal: RefCell<Option<Rc<PanelTerminal>>>,
    /// The terminal is shown instead of the files.
    terminal_shown: Cell<bool>,
    /// Told when the keyboard focus comes into the panel, the terminal too.
    focus_enter: RefCell<Option<Rc<dyn Fn()>>>,
    /// Told the files dropped on a directory of the panel (see [`Dropped`]).
    dropped: RefCell<Option<Rc<Dropped>>>,
    /// Whether a drag of rows may start now: not while the panels slide
    /// (the click bringing this panel into view moves the mouse too).
    drag_allowed: RefCell<Option<Rc<dyn Fn() -> bool>>>,
    /// A double click on an item: Enter, through the commander (a checksum
    /// file goes to the quick view). Without it the item just opens.
    activated: RefCell<Option<Rc<dyn Fn()>>>,
    /// Told a right click (see [`ContextMenuWanted`]).
    context_menu: RefCell<Option<Rc<ContextMenuWanted>>>,
    /// The item a right click went to, set by its cell before the views
    /// take the click; `None` there: a click beside the items.
    right_clicked: Cell<Option<usize>>,
    /// A drag of this panel's items is on its way.
    dragging: Cell<bool>,
    /// Listed at least once: a new panel waits for the window to show
    /// (`list_unlisted`).
    listed: Cell<bool>,
    /// Tells the changes on disk of the directory shown.
    watcher: Rc<Watcher>,
    /// The directory watched for this panel: the one shown, unless it is
    /// in an archive, a search result, or cannot be watched.
    watched: RefCell<Option<PathBuf>>,
    /// Items lit up by a change on disk.
    glows: RefCell<Glows>,
    /// Icons in front of the names (see `file_icon.rs`).
    icon_style: Cell<IconStyle>,
    this: Weak<Self>,
}

/// Items of the shown directory lit up by a change on disk, by name: rows
/// are made anew by a reload, the light stays with the name. The look
/// (fading, pulsing) is a CSS animation, run by GTK; the program only
/// switches the states, checked every [`GLOW_TICK`] while any is lit.
#[derive(Debug, Default)]
struct Glows {
    dir: PathBuf,
    /// The glow, its columns ([`glow_columns`]) and until when.
    lit: HashMap<OsString, (Glow, u32, Instant)>,
    ticking: bool,
    /// Ticks so far: the beat of `.dc-pulse` on the panel, which all
    /// cells being written follow at once (an animation of each cell
    /// would let the size and the time of a row pulse apart).
    beat: u32,
}

/// How long a changed item stays lit: the fading of `.dc-changed`.
const CHANGED_GLOW: Duration = Duration::from_millis(1200);
/// A file not written to for this long is no longer being written, even
/// when it stays open (a log): it stops pulsing.
const WRITING_QUIET: Duration = Duration::from_millis(1500);
const GLOW_TICK: Duration = Duration::from_millis(250);
/// More names than this changed at once: the directory is listed again as
/// a whole, without lighting anything (a sea of lights says nothing).
const MANY_CHANGES: usize = 200;

/// Files dropped on the panel, the directory they go into, what the keys
/// held asked for, and where it fell in [`PanelView::menu_parent`] (for
/// the menu of [`DropMode::Ask`]).
pub type Dropped = dyn Fn(Vec<PathBuf>, PathBuf, DropMode, gdk::Rectangle);

/// A right click: on the item under the cursor (`true`, the cursor moved
/// there) or beside the items (`false`), at this place of
/// [`PanelView::menu_parent`].
pub type ContextMenuWanted = dyn Fn(bool, gdk::Rectangle);

/// Sizes of directories to calculate (Space), one after another in a
/// worker thread, so that the panel stays usable meanwhile. Leaving the
/// directory cancels them: the results would not be shown anyway.
#[derive(Debug, Default)]
struct SizeJobs {
    /// Directory whose items are calculated.
    dir: PathBuf,
    queue: VecDeque<OsString>,
    /// Being calculated now.
    current: Option<OsString>,
    /// Set to stop the calculation running for `dir`.
    cancel: Arc<AtomicBool>,
    /// A task works the queue off.
    running: bool,
}

type PathListener = Box<dyn Fn(&Path)>;
/// The text typed, and whether it came by the button (`true`) or Enter.
type PathEntered = Rc<dyn Fn(String, bool)>;

/// How a panel shows its items (`cm_BriefView`, `cm_ColumnsView` of the
/// original, there "brief" and "full"; icons will follow).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewMode {
    /// All columns, one row per item.
    Details,
    /// Names only, in columns side by side, scrolled horizontally.
    List,
    /// Icons or previews with the name below, scrolled vertically.
    Icons,
}

impl ViewMode {
    fn name(self) -> &'static str {
        match self {
            Self::Details => "details",
            Self::List => "list",
            Self::Icons => "icons",
        }
    }
}

/// Size of an icon or preview in the icons view (`gThumbSize` of the
/// original, 128×128).
const ICON_SIZE: i32 = 128;
/// Previews are made this much larger, sharp on scaled displays.
const THUMBNAIL_SCALE: i32 = 2;

/// Previews of images for the icons view, made one after another in a
/// worker thread for the items shown, kept for the current directory only.
#[derive(Debug, Default)]
struct Thumbnails {
    dir: PathBuf,
    ready: HashMap<OsString, gdk::Texture>,
    /// Asked for (queued, being made, or failed), not asked again.
    requested: std::collections::HashSet<OsString>,
    queue: VecDeque<OsString>,
    cancel: Arc<AtomicBool>,
    running: bool,
}

/// A preview of the image `path`: the desktop's own (`~/.cache/thumbnails`,
/// shared with other file managers) if there is a valid one, else the
/// image scaled down to `size`.
fn load_preview(path: &Path, size: i32) -> Option<Pixels> {
    let file = gio::File::for_path(path);
    let cached = file
        .query_info("thumbnail::path,thumbnail::is-valid", gio::FileQueryInfoFlags::NONE, None::<&gio::Cancellable>)
        .ok()
        .filter(|info| info.boolean("thumbnail::is-valid"))
        .and_then(|info| info.attribute_byte_string("thumbnail::path"));
    let pixbuf = match cached {
        Some(thumbnail) => gtk::gdk_pixbuf::Pixbuf::from_file(thumbnail.as_str()),
        None => gtk::gdk_pixbuf::Pixbuf::from_file_at_scale(path, size, size, true),
    }
    .ok()?;
    Pixels::new(&pixbuf)
}

/// Size of the icon in front of a name in the list and details views.
const NAME_ICON_SIZE: i32 = 16;

/// A cell of a name in the list and details views: the icon of the item
/// (with the emblem of a link over it), then `label`.
fn name_cell(label: &gtk::Label) -> gtk::Box {
    let icon = gtk::Image::builder().pixel_size(NAME_ICON_SIZE).build();
    let emblem = gtk::Image::builder()
        .pixel_size(NAME_ICON_SIZE / 2 + 2)
        .halign(gtk::Align::End)
        .valign(gtk::Align::End)
        .can_target(false)
        .build();
    emblem.add_css_class("dc-link-emblem");
    let overlay = gtk::Overlay::builder().child(&icon).valign(gtk::Align::Center).build();
    overlay.add_overlay(&emblem);
    let cell = gtk::Box::builder().spacing(6).build();
    cell.add_css_class("dc-name-cell");
    cell.append(&overlay);
    cell.append(label);
    cell
}

/// Shows `icon` in `image` with the emblem of a link in `emblem` when
/// `link`; directories painted in the accent (only a symbolic icon takes
/// a color, a colored one stays as drawn: `..` among colored icons is the
/// symbolic arrow of the theme).
fn show_icon(image: &gtk::Image, emblem: &gtk::Image, icon: &FileIcon, link: bool, style: IconStyle) {
    image.set_from_gicon(&icon.icon);
    if icon.folder != image.has_css_class("dc-folder-icon") {
        if icon.folder {
            image.add_css_class("dc-folder-icon");
        } else {
            image.remove_css_class("dc-folder-icon");
        }
    }
    emblem.set_visible(link);
    if link {
        emblem.set_from_gicon(&link_emblem(style));
    }
}

/// Space around a name in the list view, matches `.dc-list-view > child`
/// in the base style (1px top and bottom, 6px left and right).
const LIST_CELL_PADDING: i32 = 2;
const LIST_CELL_SIDE_PADDING: i32 = 12;

/// Width of a column of the list view in `rem`, enough for a name.
const LIST_COLUMN_REM: f64 = 20.0;

impl PanelView {
    /// `source` is shared by both panels: an archive open in both is
    /// listed once.
    pub fn new(path: PathBuf, source: Arc<Vfs>, watcher: Rc<Watcher>) -> Rc<Self> {
        let store = gio::ListStore::new::<FileRow>();
        let selection = gtk::SingleSelection::builder().model(&store).autoselect(true).build();
        let column_view = gtk::ColumnView::builder().model(&selection).reorderable(false).build();
        column_view.add_css_class("data-table");

        let path_edit = PathEdit::new();
        let status_label = gtk::Label::builder().xalign(0.0).ellipsize(gtk::pango::EllipsizeMode::End).build();
        status_label.add_css_class("dc-status");

        let details = gtk::ScrolledWindow::builder().child(&column_view).vexpand(true).build();

        // The list view: columns of names filled top to bottom, as many rows
        // as fit (set on resize), scrolled sideways.
        // Only the shown view has the items (`show_model`): a hidden one
        // would make a row for every item, unseen.
        let grid_view = gtk::GridView::builder().orientation(gtk::Orientation::Horizontal).build();
        grid_view.add_css_class("dc-list-view");
        let list = gtk::ScrolledWindow::builder()
            .child(&grid_view)
            .vexpand(true)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .build();
        let list_header = sort_header();
        let list_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        list_box.append(&list_header);
        list_box.append(&list);

        // The icons view: icons or previews with the name below, in rows,
        // scrolled vertically.
        let icon_view = gtk::GridView::builder().max_columns(64).build();
        icon_view.add_css_class("dc-icon-view");
        let icons = gtk::ScrolledWindow::builder()
            .child(&icon_view)
            .vexpand(true)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .build();
        let icons_header = sort_header();
        let icons_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        icons_box.append(&icons_header);
        icons_box.append(&icons);

        let views = gtk::Stack::builder().vexpand(true).build();
        views.add_named(&details, Some(ViewMode::Details.name()));
        views.add_named(&list_box, Some(ViewMode::List.name()));
        views.add_named(&icons_box, Some(ViewMode::Icons.name()));

        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.add_css_class("dc-panel");
        root.append(&path_edit.row);
        let rename = RenameEdit::new(&views);
        root.append(rename.widget());
        root.append(&status_label);

        let view = Rc::new_cyclic(|this| Self {
            panel: RefCell::new(Panel::new(path)),
            source,
            tz: TimeZone::system(),
            store,
            selection,
            column_view,
            grid_view,
            icon_view,
            sort_headers: [list_header, icons_header],
            thumbnails: RefCell::default(),
            views,
            rename,
            mode: Cell::new(ViewMode::Details),
            details_row_height: Cell::new(0),
            path_edit,
            path_hint: Cell::new(0),
            path_entered: RefCell::default(),
            status_label,
            root,
            syncing: Cell::new(false),
            type_ahead: RefCell::new(TypeAhead::default()),
            path_listeners: RefCell::default(),
            bookmarks: RefCell::default(),
            cursor_listeners: RefCell::default(),
            scroll_memory: RefCell::default(),
            size_jobs: RefCell::default(),
            terminal: RefCell::default(),
            terminal_shown: Cell::new(false),
            focus_enter: RefCell::default(),
            dropped: RefCell::default(),
            drag_allowed: RefCell::default(),
            activated: RefCell::default(),
            context_menu: RefCell::default(),
            right_clicked: Cell::new(None),
            dragging: Cell::new(false),
            listed: Cell::new(false),
            watcher,
            watched: RefCell::default(),
            glows: RefCell::default(),
            icon_style: Cell::new(IconStyle::Symbolic),
            this: this.clone(),
        });
        view.watcher.add_panel(Rc::downgrade(&view));
        view.setup_columns();
        view.setup_list_view(&list);
        view.setup_icon_view();
        view.connect_signals();
        view.connect_rename();
        view.connect_path_edit();
        view.connect_click_anywhere();
        view.connect_right_click();
        view
    }

    /// The first listing, of the directory the panel was made at, unless
    /// it listed another one already (the command line). Not when made: the
    /// hidden files are set after, which listed it all again, and a panel
    /// sent elsewhere by the command line would list home for nothing.
    pub fn list_unlisted(&self) {
        if self.listed.get() {
            return;
        }
        let path = self.panel.borrow().path().to_owned();
        let loaded = self.panel.borrow_mut().load(&*self.source, path, None);
        self.refresh();
        if let Err(err) = loaded {
            // Nothing to show, the panel stays empty with the error in the
            // status line (after `refresh`, which writes the counts there).
            self.status_label.set_text(&err.to_string());
        }
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.root
    }

    pub fn set_active(&self, active: bool) {
        if active {
            self.root.add_css_class("dc-active");
        } else {
            self.root.remove_css_class("dc-active");
        }
    }

    /// Moves keyboard focus to the row under the cursor, or to the terminal
    /// when it is shown.
    pub fn focus(&self) {
        if self.terminal_shown.get()
            && let Some(terminal) = self.terminal.borrow().as_ref()
        {
            terminal.grab_focus();
            return;
        }
        let cursor = position(self.panel.borrow().cursor());
        // The highlight follows the panel's cursor; after new rows it would
        // stay on the first one while the cursor is elsewhere.
        self.syncing.set(true);
        self.selection.set_selected(cursor);
        self.syncing.set(false);
        // FOCUS only picks the focused row inside the list, the widget itself
        // has to take keyboard focus too.
        self.scroll_to_row(cursor, gtk::ListScrollFlags::FOCUS);
        self.list_widget().grab_focus();
    }

    pub fn connect_focus_enter(&self, callback: impl Fn() + 'static) {
        let callback: Rc<dyn Fn()> = Rc::new(callback);
        let widgets = [
            self.column_view.upcast_ref::<gtk::Widget>(),
            self.grid_view.upcast_ref(),
            self.icon_view.upcast_ref(),
            self.path_edit.entry.upcast_ref(),
        ];
        for widget in widgets {
            notify_focus_enter(widget, &callback);
        }
        *self.focus_enter.borrow_mut() = Some(callback);
    }

    /// Whether the panel shows its terminal instead of the files.
    pub fn is_terminal_shown(&self) -> bool {
        self.terminal_shown.get()
    }

    /// `cm_TerminalView`, F9 after Icons: the terminal in the panel's place, started
    /// in the panel's directory the first time.
    pub fn show_terminal(&self) {
        if self.terminal_shown.get() {
            return;
        }
        self.cancel_rename();
        let terminal = Rc::clone(self.terminal.borrow_mut().get_or_insert_with(|| self.start_terminal()));
        self.terminal_shown.set(true);
        self.views.set_visible_child(terminal.widget());
        terminal.grab_focus();
        terminal.shown();
    }

    fn start_terminal(&self) -> Rc<PanelTerminal> {
        let weak = self.this.clone();
        let terminal = PanelTerminal::new(&self.local_dir(), move |dir| {
            if let Some(view) = weak.upgrade() {
                view.terminal_exited(dir);
            }
        });
        self.views.add_child(terminal.widget());
        if let Some(callback) = self.focus_enter.borrow().as_ref() {
            notify_focus_enter(terminal.widget().upcast_ref(), callback);
        }
        terminal
    }

    /// `exit` in the terminal: it is gone, the panel shows the files of
    /// the directory the shell was in last.
    fn terminal_exited(&self, dir: PathBuf) {
        let Some(terminal) = self.terminal.take() else { return };
        let shown = self.terminal_shown.replace(false);
        if shown {
            self.views.set_visible_child_name(self.mode.get().name());
        }
        self.views.remove(terminal.widget());
        if shown {
            if dir != self.local_dir() {
                self.change_dir(dir);
            }
            self.focus();
        }
    }

    /// Back from the terminal to the files, of the directory the shell is
    /// in now.
    fn leave_terminal(&self) {
        if !self.terminal_shown.replace(false) {
            return;
        }
        self.views.set_visible_child_name(self.mode.get().name());
        let dir = self.terminal.borrow().as_ref().map(|terminal| {
            terminal.hidden();
            terminal.current_dir()
        });
        if let Some(dir) = dir
            && dir != self.local_dir()
        {
            self.change_dir(dir);
        }
        self.focus();
    }

    /// Where a terminal of its own window starts (Shift+F9): where the
    /// panel's terminal is, when it is shown, else the panel's directory.
    pub fn terminal_dir(&self) -> PathBuf {
        match self.terminal.borrow().as_ref() {
            Some(terminal) if self.terminal_shown.get() => terminal.current_dir(),
            _ => self.path(),
        }
    }

    /// The directory on disk the panel is in: inside an archive, that of
    /// the archive.
    fn local_dir(&self) -> PathBuf {
        let path = self.path();
        match self.source.archive_of(&path) {
            Some(archive) => archive.parent().map_or(path, Path::to_owned),
            None => path,
        }
    }

    /// Insert.
    pub fn toggle_selection_and_move(&self, forward: bool) {
        self.panel.borrow_mut().toggle_selection_and_move(forward);
        self.after_marking();
    }

    /// Whether the name under the cursor is being renamed in place; the
    /// window then leaves the keys to the entry.
    pub fn is_renaming(&self) -> bool {
        self.rename.is_active()
    }

    /// Shift+F6, F2 (`cm_RenameOnly`): the name under the cursor becomes an
    /// entry right where it is shown. Again while editing: the next part
    /// of the name is selected.
    pub fn start_rename(&self) {
        if self.rename.is_active() {
            let has_extension = self.panel.borrow().current_item().is_some_and(|item| !item.extension().is_empty());
            self.rename.select_next_part(has_extension);
            return;
        }
        let name = {
            let panel = self.panel.borrow();
            let Some(item) = panel.current_item().filter(|item| !item.is_parent()) else { return };
            item.display_name().to_owned()
        };
        self.focus();
        // The row is laid out at the cursor only after the scroll.
        let this = self.this.clone();
        glib::idle_add_local_once(move || {
            if let Some(view) = this.upgrade()
                && let Some(area) = view.rename_area()
            {
                view.rename.show(&area, &name);
            }
        });
    }

    /// Where the name of the item under the cursor is drawn, in the
    /// coordinates of the overlay: name and extension columns of its
    /// details row, its cell in the list view, its label in the icons view.
    fn rename_area(&self) -> Option<gtk::graphene::Rect> {
        let selected = |parent: &gtk::Widget| {
            let mut child = parent.first_child();
            while let Some(widget) = child {
                if widget.state_flags().contains(gtk::StateFlags::SELECTED) {
                    return Some(widget);
                }
                child = widget.next_sibling();
            }
            None
        };
        let overlay = self.rename.widget();
        match self.mode.get() {
            ViewMode::Details => {
                // Children of a column view: its header, then the rows.
                let list = self.column_view.last_child()?;
                let row = selected(&list)?;
                let bounds = row.compute_bounds(overlay)?;
                let header = self.column_view.first_child()?;
                let name = header.first_child()?;
                let width = name.width() + name.next_sibling().map_or(0, |ext| ext.width());
                #[expect(clippy::cast_precision_loss, reason = "a width on screen")]
                let width = width as f32;
                // From the name on, past the icon: row, cell, name cell, label.
                let label = row.first_child()?.first_child()?.last_child()?.compute_bounds(overlay)?;
                let x = label.x().max(bounds.x());
                Some(gtk::graphene::Rect::new(x, bounds.y(), width - (x - bounds.x()), bounds.height()))
            }
            // The child's name cell: the icon, then the label.
            ViewMode::List => selected(self.grid_view.upcast_ref())?.first_child()?.last_child()?.compute_bounds(overlay),
            // The grid's child holds our cell box: icon, preview, label.
            ViewMode::Icons => selected(self.icon_view.upcast_ref())?.first_child()?.last_child()?.compute_bounds(overlay),
        }
    }

    /// Enter: renames to the text of the entry. `true` when the editing is
    /// over (renamed, or nothing changed); on an error it stays open.
    fn commit_rename(&self) -> bool {
        let (old, new) = (self.rename.original(), self.rename.text());
        if new == old {
            self.cancel_rename();
            return true;
        }
        let parent = self.window();
        if new.is_empty() || new.contains('/') || new == "." || new == ".." {
            let message = fill(&gettext("Invalid file name: {name}"), &[("name", &new)]);
            dialogs::show_error(parent.as_ref(), &message, "");
            return false;
        }
        let dir = self.path();
        let (from, to) = (dir.join(&old), dir.join(&new));
        // A different case only is the same file on some file systems.
        let same_file = std::fs::metadata(&from).ok().zip(std::fs::metadata(&to).ok()).is_some_and(|(a, b)| {
            use std::os::unix::fs::MetadataExt;
            (a.dev(), a.ino()) == (b.dev(), b.ino())
        });
        if std::fs::symlink_metadata(&to).is_ok() && !same_file {
            // rsMsgErrDirExists / a file is not overwritten from here.
            let message = fill(&gettext("{name} already exists."), &[("name", &new)]);
            dialogs::show_error(parent.as_ref(), &message, "");
            return false;
        }
        if let Err(err) = std::fs::rename(&from, &to) {
            let message =
                fill(&gettext("Cannot rename file {from} to {to}"), &[("from", &from.display()), ("to", &to.display())]);
            dialogs::show_error(parent.as_ref(), &message, &err.to_string());
            return false;
        }
        self.rename.hide();
        self.reload_focusing(OsStr::new(&new));
        self.focus();
        true
    }

    fn cancel_rename(&self) {
        if self.rename.is_active() {
            self.rename.hide();
            self.focus();
        }
    }

    /// Up/Down while renaming: renames, then edits the previous or next item.
    fn commit_rename_and_move(&self, forward: bool) {
        if !self.commit_rename() {
            return;
        }
        let cursor = self.panel.borrow().cursor();
        let target = if forward { cursor + 1 } else { cursor.saturating_sub(1) };
        self.panel.borrow_mut().set_cursor(target);
        self.show_cursor();
        self.start_rename();
    }

    fn connect_rename(self: &Rc<Self>) {
        let entry = self.rename.entry();
        let weak = Rc::downgrade(self);
        entry.connect_activate(move |_| {
            if let Some(view) = weak.upgrade() {
                view.commit_rename();
            }
        });
        let keys = gtk::EventControllerKey::new();
        let weak = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, state| {
            let Some(view) = weak.upgrade() else { return glib::Propagation::Proceed };
            let shift = state.contains(gdk::ModifierType::SHIFT_MASK);
            match key {
                gdk::Key::Escape => view.cancel_rename(),
                gdk::Key::Up => view.commit_rename_and_move(false),
                gdk::Key::Down => view.commit_rename_and_move(true),
                gdk::Key::F2 => view.start_rename(),
                gdk::Key::F6 if shift => view.start_rename(),
                _ => return glib::Propagation::Proceed,
            }
            glib::Propagation::Stop
        });
        entry.add_controller(keys);
        // Clicking elsewhere ends it without renaming (as the original by default).
        let focus = gtk::EventControllerFocus::new();
        let weak = Rc::downgrade(self);
        focus.connect_leave(move |_| {
            if let Some(view) = weak.upgrade() {
                // After the click that moved the focus, not during it.
                glib::idle_add_local_once(move || {
                    // The window's own focus, not whether the window is
                    // active: switching to another application keeps it.
                    let entry = view.rename.entry();
                    let focus = entry.root().and_then(|root| gtk::prelude::RootExt::focus(&root));
                    let inside = focus.is_some_and(|widget| widget.is_ancestor(entry) || &widget == entry.upcast_ref::<gtk::Widget>());
                    if view.rename.is_active() && !inside {
                        view.rename.hide();
                    }
                });
            }
        });
        entry.add_controller(focus);
    }

    /// Whether the path is being edited; the window then leaves the keys
    /// to the entry.
    pub fn is_editing_path(&self) -> bool {
        self.path_edit.is_active()
    }

    /// `cm_EditPath`, a double click on the path: the path becomes an
    /// entry in its place, all of it selected, so typing replaces it.
    pub fn start_path_edit(&self) {
        if self.terminal_shown.get() {
            return;
        }
        self.cancel_rename();
        self.path_edit.show(&self.path().display().to_string());
        self.update_path_hint();
        // Only once the entry is laid out: selected right after it is shown,
        // the end of the double click that showed it clears the selection.
        let entry = self.path_edit.entry.downgrade();
        glib::idle_add_local_once(move || {
            if let Some(entry) = entry.upgrade() {
                entry.grab_focus();
                entry.select_region(0, -1);
            }
        });
    }

    /// The path entry is gone, the path shown again; `focus` gives the
    /// keyboard back to the list.
    pub fn end_path_edit(&self, focus: bool) {
        if !self.is_editing_path() {
            return;
        }
        self.path_edit.hide();
        if focus {
            self.focus();
        }
    }

    /// The path `text` typed into the path entry stands for, `None` for
    /// no path (see [`path_input::expand`]).
    pub fn typed_path(&self, text: &str) -> Option<PathBuf> {
        path_input::expand(text, &self.path(), &glib::home_dir(), |name| std::env::var_os(name))
    }

    /// The button at the end of the path entry tells what Enter does with
    /// the text typed: go there, or create the directories missing (how
    /// many) and go there. Looked up in a worker thread: a slow or dead
    /// network disk must not hold up typing.
    fn update_path_hint(&self) {
        let generation = self.path_hint.get() + 1;
        self.path_hint.set(generation);
        let target = self.typed_path(&self.path_edit.entry.text());
        let Some(target) = target.filter(|target| !self.is_archive_path(target)) else {
            // Nothing typed, or an archive, which only the panel can look into.
            self.show_path_hint(&Destination::Directory, !self.path_edit.entry.text().trim().is_empty());
            return;
        };
        let weak = self.this.clone();
        glib::spawn_future_local(async move {
            let Ok(destination) = gio::spawn_blocking(move || path_input::destination(&target)).await else { return };
            if let Some(view) = weak.upgrade()
                && view.path_hint.get() == generation
            {
                view.show_path_hint(&destination, true);
            }
        });
    }

    fn show_path_hint(&self, destination: &Destination, enabled: bool) {
        let (markup, tooltip, enabled, locked) = match destination {
            Destination::Missing { missing, allowed: true, .. } => {
                let markup = fill(&gettext("Create ({count}) and go"), &[("count", &missing.len())]);
                let count = plural_count(missing.len());
                let tooltip = fill(
                    &ngettext("{count} directory will be created", "{count} directories will be created", count),
                    &[("count", &count)],
                );
                (glib::markup_escape_text(&markup).to_string(), Some(tooltip), enabled, false)
            }
            Destination::Missing { missing, existing, allowed: false } => {
                // TRANSLATORS: Pango markup, <s> is struck through; keep the tags.
                let markup = fill(&gettext("<s>Create</s> ({count}) and go"), &[("count", &missing.len())]);
                (markup, Some(no_permission_to_create(existing)), false, true)
            }
            Destination::Blocked(path) => {
                let tooltip = fill(&gettext("{path} is not a directory."), &[("path", &path.display())]);
                (glib::markup_escape_text(&gettext("Go")).to_string(), Some(tooltip), false, false)
            }
            Destination::Directory | Destination::File { .. } => {
                (glib::markup_escape_text(&gettext("Go")).to_string(), None, enabled, false)
            }
        };
        self.path_edit.set_go(&markup, locked);
        self.path_edit.go.set_tooltip_text(tooltip.as_deref());
        self.path_edit.go.set_sensitive(enabled);
    }

    /// `callback` gets the text of the path entry on Enter.
    pub fn connect_path_entered(&self, callback: impl Fn(String, bool) + 'static) {
        *self.path_entered.borrow_mut() = Some(Rc::new(callback));
    }

    /// Enter (`by_button` false) or the button at the end of the entry.
    fn enter_typed_path(&self, by_button: bool) {
        let callback = self.path_entered.borrow().clone();
        if let Some(callback) = callback {
            callback(self.path_edit.entry.text().to_string(), by_button);
        }
    }

    /// A click anywhere in the files makes the panel active, also on the
    /// empty space below the last row, which no row takes: the cursor stays
    /// where it was (a click on a row moves it there itself).
    fn connect_click_anywhere(self: &Rc<Self>) {
        let click = gtk::GestureClick::builder().button(0).build();
        let weak = Rc::downgrade(self);
        click.connect_pressed(move |_, _, _, _| {
            if let Some(view) = weak.upgrade()
                && !view.has_focus()
            {
                view.focus();
            }
        });
        self.views.add_controller(click);
    }

    /// A right click in the views: on an item its cell has noted which
    /// (see [`setup_cell_with`]), the cursor goes there, as in the original
    /// (`SetActiveFile`), marks stay as they are. A click on the header of
    /// the columns is left alone.
    fn connect_right_click(self: &Rc<Self>) {
        let click = gtk::GestureClick::builder().button(gdk::BUTTON_SECONDARY).build();
        let weak = Rc::downgrade(self);
        click.connect_pressed(move |gesture, _, x, y| {
            let Some(view) = weak.upgrade() else { return };
            let index = view.right_clicked.take();
            let mut picked = view.views.pick(x, y, gtk::PickFlags::DEFAULT);
            while let Some(widget) = picked {
                if widget.css_name() == "header" {
                    return;
                }
                picked = widget.parent();
            }
            gesture.set_state(gtk::EventSequenceState::Claimed);
            view.focus();
            if let Some(index) = index {
                view.panel.borrow_mut().set_cursor(index);
                view.show_cursor();
                view.update_status();
            }
            #[expect(clippy::cast_possible_truncation, reason = "a position on screen")]
            let point = gtk::graphene::Point::new(x as f32, y as f32);
            let point = view.views.compute_point(&view.menu_parent(), &point).unwrap_or(point);
            #[expect(clippy::cast_possible_truncation, reason = "a position on screen")]
            let at = gdk::Rectangle::new(point.x() as i32, point.y() as i32, 1, 1);
            let callback = view.context_menu.borrow().clone();
            if let Some(callback) = callback {
                callback(index.is_some(), at);
            }
        });
        self.views.add_controller(click);
    }

    /// `callback` shows the context menu (see [`ContextMenuWanted`]).
    pub fn connect_context_menu(&self, callback: impl Fn(bool, gdk::Rectangle) + 'static) {
        *self.context_menu.borrow_mut() = Some(Rc::new(callback));
    }

    /// What a menu of the panel hangs from: the layer over its views.
    pub fn menu_parent(&self) -> gtk::Widget {
        self.rename.widget().clone().upcast()
    }

    /// Where the name under the cursor is, in [`PanelView::menu_parent`]:
    /// for the context menu opened from the keyboard.
    pub fn cursor_area(&self) -> Option<gdk::Rectangle> {
        let area = self.rename_area()?;
        #[expect(clippy::cast_possible_truncation, reason = "a position on screen")]
        Some(gdk::Rectangle::new(area.x() as i32, area.y() as i32, area.width() as i32, area.height() as i32))
    }

    fn connect_path_edit(self: &Rc<Self>) {
        let click = gtk::GestureClick::new();
        let weak = Rc::downgrade(self);
        // A click makes the panel active (the list takes the keyboard), as
        // in the original; a double click edits the path.
        click.connect_pressed(move |_, presses, _, _| {
            let Some(view) = weak.upgrade() else { return };
            match presses {
                1 => view.focus(),
                2 => view.start_path_edit(),
                _ => {}
            }
        });
        self.path_edit.label.add_controller(click);

        let weak = Rc::downgrade(self);
        self.path_edit.entry.connect_activate(move |_| {
            if let Some(view) = weak.upgrade() {
                view.enter_typed_path(false);
            }
        });
        // The button does what Enter does, the cross what Esc does.
        let weak = Rc::downgrade(self);
        self.path_edit.go.connect_clicked(move |_| {
            if let Some(view) = weak.upgrade() {
                view.enter_typed_path(true);
            }
        });
        let weak = Rc::downgrade(self);
        self.path_edit.cancel.connect_clicked(move |_| {
            if let Some(view) = weak.upgrade() {
                view.end_path_edit(true);
            }
        });
        let weak = Rc::downgrade(self);
        self.path_edit.entry.connect_changed(move |_| {
            if let Some(view) = weak.upgrade()
                && view.is_editing_path()
            {
                view.update_path_hint();
            }
        });
        let keys = gtk::EventControllerKey::new();
        let weak = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, _| {
            if key == gdk::Key::Escape
                && let Some(view) = weak.upgrade()
            {
                view.end_path_edit(true);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        self.path_edit.entry.add_controller(keys);
        // Clicking elsewhere in the window ends it without going anywhere,
        // as renaming; a dialog over the window (an error, the question
        // whether to create directories) does not.
        let focus = gtk::EventControllerFocus::new();
        let weak = Rc::downgrade(self);
        focus.connect_leave(move |_| {
            let weak = weak.clone();
            glib::idle_add_local_once(move || {
                let Some(view) = weak.upgrade() else { return };
                let entry = &view.path_edit.entry;
                let focus = entry.root().and_then(|root| gtk::prelude::RootExt::focus(&root));
                let inside = focus.is_some_and(|widget| widget.is_ancestor(entry) || &widget == entry.upcast_ref::<gtk::Widget>());
                if !inside {
                    view.end_path_edit(false);
                }
            });
        });
        self.path_edit.entry.add_controller(focus);
    }

    pub fn end_held_mark(&self) {
        self.panel.borrow_mut().end_held_mark();
    }

    /// Shift+arrows. The step follows the layout: in details up and down by
    /// an item (left and right nothing), in the list view left and right by
    /// a column, in the icons view up and down by a row.
    pub fn mark_and_move(&self, direction: Direction) {
        let across = |count: usize| isize::try_from(count).unwrap_or(1);
        let step = match (self.mode.get(), direction) {
            (ViewMode::Details, Direction::Left | Direction::Right) => return,
            (ViewMode::Details | ViewMode::List, Direction::Up) | (ViewMode::Icons, Direction::Left) => -1,
            (ViewMode::Details | ViewMode::List, Direction::Down) | (ViewMode::Icons, Direction::Right) => 1,
            (ViewMode::List, Direction::Left) => -across(self.list_rows()),
            (ViewMode::List, Direction::Right) => across(self.list_rows()),
            (ViewMode::Icons, Direction::Up) => -across(self.icon_columns()),
            (ViewMode::Icons, Direction::Down) => across(self.icon_columns()),
        };
        self.panel.borrow_mut().mark_and_move(step);
        self.after_marking();
    }

    /// Space: toggles the mark; a directory being marked gets its size
    /// calculated in the background (once per listing).
    pub fn toggle_selection(&self) {
        let directory = self
            .panel
            .borrow()
            .current_item()
            .filter(|item| !item.is_parent() && item.is_directory_like() && item.calculated_size().is_none())
            .map(|item| item.entry().name.clone());
        self.panel.borrow_mut().toggle_selection_at_cursor();
        self.after_marking();
        let marked = self.panel.borrow().current_item().is_some_and(dc_core::FileItem::is_selected);
        // Inside an archive the sizes of its directories are not calculated
        // (yet), nor in a listing of items found (of many directories).
        if let Some(name) = directory
            && marked
            && !self.in_archive()
            && !self.is_found()
        {
            self.calculate_size(name);
        }
    }

    /// Ctrl+L, `cm_CalculateSpace`: the sizes of the marked directories, or
    /// of the one under the cursor, the same way as Space but without
    /// marking; on `..` with nothing marked, of every directory listed.
    pub fn calculate_space(&self) {
        if self.in_archive() || self.is_found() {
            return;
        }
        let names: Vec<OsString> = {
            let panel = self.panel.borrow();
            let on_parent = panel.current_item().is_some_and(dc_core::FileItem::is_parent);
            let nothing_marked = !panel.items().iter().any(dc_core::FileItem::is_selected);
            let items: Vec<&dc_core::FileItem> =
                if on_parent && nothing_marked { panel.items().iter().collect() } else { panel.targets() };
            items
                .into_iter()
                .filter(|item| !item.is_parent() && item.is_directory_like() && item.calculated_size().is_none())
                .map(|item| item.entry().name.clone())
                .collect()
        };
        for name in names {
            self.calculate_size(name);
        }
    }

    /// Queues the size of directory `name` of the current directory.
    fn calculate_size(&self, name: OsString) {
        let dir = self.path();
        let mut jobs = self.size_jobs.borrow_mut();
        if jobs.dir != dir {
            Self::cancel_size_jobs(&mut jobs, dir);
        }
        if jobs.current.as_ref() == Some(&name) || jobs.queue.contains(&name) {
            return;
        }
        jobs.queue.push_back(name);
        if jobs.running {
            return;
        }
        jobs.running = true;
        drop(jobs);

        let weak = self.this.clone();
        glib::spawn_future_local(async move {
            loop {
                let Some(view) = weak.upgrade() else { return };
                let job = {
                    let mut jobs = view.size_jobs.borrow_mut();
                    jobs.current = jobs.queue.pop_front();
                    if jobs.current.is_none() {
                        jobs.running = false;
                    }
                    jobs.current.clone().map(|name| (jobs.dir.clone(), name, Arc::clone(&jobs.cancel)))
                };
                // Not kept while waiting, the panel may go away meanwhile.
                drop(view);
                let Some((dir, name, cancel)) = job else { return };

                let (path, stop) = (dir.join(&name), Arc::clone(&cancel));
                let size = gio::spawn_blocking(move || dc_vfs::tree_size(&path, &stop)).await.ok().flatten();

                let Some(view) = weak.upgrade() else { return };
                view.size_jobs.borrow_mut().current = None;
                if let Some(size) = size
                    && !cancel.load(Ordering::Relaxed)
                    && view.path() == dir
                {
                    view.show_calculated_size(&name, size);
                }
            }
        });
    }

    /// Stops calculating sizes and forgets the queue, the panel shows `dir` now.
    fn cancel_size_jobs(jobs: &mut SizeJobs, dir: PathBuf) {
        jobs.cancel.store(true, Ordering::Relaxed);
        jobs.cancel = Arc::new(AtomicBool::new(false));
        jobs.queue.clear();
        jobs.dir = dir;
    }

    fn show_calculated_size(&self, name: &OsStr, size: u64) {
        let index = self.panel.borrow_mut().set_calculated_size(name, size);
        if let Some(index) = index
            && let Some(row) = self.store.item(position(index)).and_downcast::<FileRow>()
        {
            row.set_size_text(format::size(size));
        }
        self.update_status();
    }

    /// Shift+PgUp/PgDn/Home/End by default.
    pub fn select_range(&self, step: RangeStep) {
        let page = self.rows_per_page();
        let mut panel = self.panel.borrow_mut();
        let (cursor, last) = (panel.cursor(), panel.items().len().saturating_sub(1));
        match step {
            RangeStep::PageUp => panel.select_range_to(cursor.saturating_sub(page), false),
            RangeStep::PageDown => panel.select_range_to(cursor + page, false),
            RangeStep::First => panel.select_range_to(0, true),
            RangeStep::Last => panel.select_range_to(last, true),
        }
        drop(panel);
        self.after_marking();
    }

    fn clicked_with_modifiers(&self, index: usize, modifiers: gdk::ModifierType) {
        let mut panel = self.panel.borrow_mut();
        if modifiers.contains(gdk::ModifierType::SHIFT_MASK) {
            panel.select_range_to(index, true);
        } else {
            panel.toggle_clicked(index);
        }
        drop(panel);
        self.after_marking();
        self.focus();
    }

    fn after_marking(&self) {
        self.sync_marks();
        self.update_status();
        self.show_cursor();
    }

    /// A printable character typed into the panel. Returns `false` when the
    /// character is not taken by quick search and keeps its own meaning:
    /// space, `+`, `-` and `*` do not start a search, as in the original.
    pub fn type_char(&self, ch: char) -> bool {
        let now = Instant::now();
        let mut type_ahead = self.type_ahead.borrow_mut();
        if !type_ahead.is_active(now) && matches!(ch, ' ' | '+' | '-' | '*') {
            return false;
        }
        let text = type_ahead.push(ch, now).to_owned();
        drop(type_ahead);
        self.run_quick_search(&text);
        true
    }

    /// Backspace: shortens a running quick search. Returns `false` when no
    /// search is running.
    pub fn quick_search_backspace(&self) -> bool {
        let text = self.type_ahead.borrow_mut().pop(Instant::now()).map(str::to_owned);
        match text {
            Some(text) => {
                self.run_quick_search(&text);
                true
            }
            None => false,
        }
    }

    /// Whether characters typed now continue a running quick search.
    pub fn is_quick_searching(&self) -> bool {
        self.type_ahead.borrow().is_active(Instant::now())
    }

    /// Any other key ends the quick search, the next letter starts a new one.
    pub fn end_quick_search(&self) {
        let was_active = self.type_ahead.borrow().is_active(Instant::now());
        self.type_ahead.borrow_mut().reset();
        if was_active {
            self.update_status();
        }
    }

    fn run_quick_search(&self, text: &str) {
        if !text.is_empty() && self.panel.borrow_mut().quick_search(&Pattern::new(text)) {
            self.show_cursor();
        }
        self.update_status();

        // Put the normal status line back once the typing pause expires.
        let this = self.this.clone();
        glib::timeout_add_local_once(TYPING_TIMEOUT + Duration::from_millis(50), move || {
            if let Some(view) = this.upgrade() {
                view.update_status();
            }
        });
    }

    pub fn go_up(&self) {
        let left = self.leaving();
        let result = self.panel.borrow_mut().go_up(&*self.source);
        match result {
            Ok(true) => self.arrived(left),
            Ok(false) => {}
            Err(err) => self.show_error(&err),
        }
    }

    /// Shows `path`, e.g. from a drive button or the `/` and `~` buttons.
    pub fn change_dir(&self, path: PathBuf) {
        self.change_dir_focusing(path, None);
    }

    /// Whether `path` is in an archive, or is one.
    pub fn is_archive_path(&self, path: &Path) -> bool {
        self.source.archive_of(path).is_some()
    }

    /// Shows `path` with the cursor on `focus`, when it is there. `false`
    /// when it cannot be listed (the error is shown, the panel stays).
    pub fn change_dir_focusing(&self, path: PathBuf, focus: Option<&OsStr>) -> bool {
        match self.try_change_dir(path, focus) {
            Ok(()) => true,
            Err(err) => {
                self.show_error(&err);
                false
            }
        }
    }

    /// Shows `path` with the cursor on `focus`; the error, when it cannot
    /// be listed, is for the caller to show (the panel stays).
    pub fn try_change_dir(&self, path: PathBuf, focus: Option<&OsStr>) -> dc_vfs::Result<()> {
        let left = self.leaving();
        let result = self.panel.borrow_mut().load(&*self.source, path, focus);
        if result.is_ok() {
            self.arrived(left);
        }
        result
    }

    /// The scrolling of the current view: vertical in details, horizontal
    /// in the list view.
    fn scroll_adjustment(&self) -> Option<gtk::Adjustment> {
        match self.mode.get() {
            ViewMode::Details => self.column_view.vadjustment(),
            ViewMode::List => self.grid_view.hadjustment(),
            ViewMode::Icons => self.icon_view.vadjustment(),
        }
    }

    /// The directory being left and how far its view is scrolled.
    fn leaving(&self) -> (PathBuf, ViewMode, f64) {
        let scrolled = self.scroll_adjustment().map_or(0.0, |adjustment| adjustment.value());
        (self.path(), self.mode.get(), scrolled)
    }

    /// After moving to another directory: going down remembers how the
    /// directory left was scrolled, going up shows it scrolled the same
    /// way again, with the cursor on the directory we came from at the
    /// same place on screen. Only within one view mode.
    fn arrived(&self, (left, mode, scrolled): (PathBuf, ViewMode, f64)) {
        let now = self.path();
        // Sizes and previews being made are of the directory left. Before
        // the new rows are shown: showing them asks for their previews.
        Self::cancel_size_jobs(&mut self.size_jobs.borrow_mut(), now.clone());
        Self::forget_thumbnails(&mut self.thumbnails.borrow_mut(), now.clone());
        self.refresh();
        if now.parent() == Some(left.as_path()) {
            self.scroll_memory.borrow_mut().insert(left, (mode, scrolled));
        } else if left.parent() == Some(now.as_path())
            && let Some(&(remembered_mode, remembered)) = self.scroll_memory.borrow().get(&now)
            && remembered_mode == self.mode.get()
        {
            // After the list is laid out with the new rows.
            let this = self.this.clone();
            glib::idle_add_local_once(move || {
                if let Some(this) = this.upgrade() {
                    this.restore_scroll(remembered);
                }
            });
        }
    }

    /// Scrolls back to `value`, as the directory was scrolled when left.
    /// No estimate of where the cursor is: an estimate one row off refused
    /// views with the cursor on the bottom row.
    fn restore_scroll(&self, value: f64) {
        let Some(adjustment) = self.scroll_adjustment() else { return };
        if self.store.n_items() == 0 || adjustment.upper() <= 0.0 {
            return;
        }
        adjustment.set_value(value.clamp(0.0, (adjustment.upper() - adjustment.page_size()).max(0.0)));
        // Should the directory have changed meanwhile, the cursor is
        // brought into view by the least scrolling; otherwise this keeps
        // the restored view as it is.
        self.scroll_to_row(position(self.panel.borrow().cursor()), gtk::ListScrollFlags::NONE);
    }

    pub fn path(&self) -> PathBuf {
        self.panel.borrow().path().to_owned()
    }

    /// `cm_MarkMarkAll` (true) / `cm_MarkUnmarkAll` (false).
    pub fn mark_all(&self, selected: bool) {
        self.panel.borrow_mut().mark_all(selected);
        self.after_marking();
    }

    /// Num+ / Num-: marks or unmarks the items matching `masks`.
    pub fn mark_group(&self, masks: &MaskList, selected: bool) {
        self.panel.borrow_mut().mark_group(masks, selected);
        self.after_marking();
    }

    pub fn invert_marks(&self) {
        self.panel.borrow_mut().invert_marks();
        self.after_marking();
    }

    /// Enter or double click: opens the directory or file under the cursor.
    pub fn open_current(&self) {
        let left = self.leaving();
        let result = self.panel.borrow_mut().activate(&*self.source);
        match result {
            Ok(Some(dc_core::Activation::Navigated)) => self.arrived(left),
            Ok(Some(dc_core::Activation::OpenFile(path))) => {
                if self.in_archive() {
                    dialogs::show_error(self.window().as_ref(), &not_in_archives(), "");
                } else {
                    self.open_file(&path);
                }
            }
            Ok(Some(dc_core::Activation::EnterArchive(path))) => self.enter_archive(path, left),
            Ok(None) => {}
            Err(err) => self.show_error(&err),
        }
    }

    /// Lists the archive `path` in a worker thread (a big one takes a
    /// while), then shows its inside. Leaving the directory meanwhile
    /// drops it.
    fn enter_archive(&self, path: PathBuf, left: (PathBuf, ViewMode, f64)) {
        // An archive inside an archive is not entered.
        if self.in_archive() {
            let message = gettext("To browse an archive inside an archive, copy it out first.");
            dialogs::show_error(self.window().as_ref(), &message, "");
            return;
        }
        self.status_label.set_text(&gettext("Reading the archive…"));
        let (source, file, from) = (Arc::clone(&self.source), path.clone(), self.path());
        let weak = self.this.clone();
        glib::spawn_future_local(async move {
            let opened = gio::spawn_blocking(move || source.open_archive(&file)).await;
            let Some(view) = weak.upgrade() else { return };
            if view.path() != from {
                return;
            }
            match opened {
                Ok(Ok(())) => {
                    let loaded = view.panel.borrow_mut().load(&*view.source, path, None);
                    match loaded {
                        Ok(()) => view.arrived(left),
                        Err(err) => {
                            view.update_status();
                            view.show_error(&err);
                        }
                    }
                }
                Ok(Err(err)) => {
                    view.update_status();
                    view.show_error(&err);
                }
                Err(_) => view.update_status(),
            }
        });
    }

    fn setup_columns(&self) {
        for (sort_column, id, title) in COLUMNS {
            let factory = gtk::SignalListItemFactory::new();
            let numeric = matches!(sort_column, SortColumn::Size);
            let this = self.this.clone();
            factory.connect_setup(move |_, object| {
                let list_item = list_item(object);
                let label = gtk::Label::builder().xalign(if numeric { 1.0 } else { 0.0 }).build();
                if matches!(sort_column, SortColumn::Name) {
                    // Without a minimum the name gives way to the fixed columns in a narrow window.
                    label.set_ellipsize(gtk::pango::EllipsizeMode::End);
                    label.set_width_chars(18);
                }
                // Follows the row: a directory's size appears once calculated,
                // a file changed on disk shows its new size, time, permissions.
                let property = match sort_column {
                    SortColumn::Size => Some("size-text"),
                    SortColumn::Modified => Some("modified-text"),
                    SortColumn::Attributes => Some("attributes-text"),
                    SortColumn::Name | SortColumn::Extension => None,
                };
                if let Some(property) = property {
                    list_item
                        .property_expression("item")
                        .chain_property::<FileRow>(property)
                        .bind(&label, "label", Some(list_item));
                }
                if matches!(sort_column, SortColumn::Name) {
                    setup_cell_with(&this, list_item, name_cell(&label).upcast_ref(), glow_columns::NAME);
                } else {
                    let columns = match sort_column {
                        SortColumn::Extension => glow_columns::EXTENSION,
                        SortColumn::Size => glow_columns::SIZE,
                        SortColumn::Modified => glow_columns::MODIFIED,
                        SortColumn::Attributes => glow_columns::ATTRIBUTES,
                        SortColumn::Name => glow_columns::NAME,
                    };
                    setup_cell(&this, list_item, &label, columns);
                }
            });
            let this = self.this.clone();
            factory.connect_bind(move |_, object| {
                let list_item = list_item(object);
                let row = list_item.item().and_downcast::<FileRow>().expect("rows are FileRow");
                let child = list_item.child().expect("child is set up");
                let texts = row.texts();
                let label = match sort_column {
                    SortColumn::Name => {
                        if let Some(view) = this.upgrade() {
                            view.show_name_icon(&child, texts);
                        }
                        child.last_child().and_downcast::<gtk::Label>().expect("a name cell ends with its label")
                    }
                    _ => child.downcast::<gtk::Label>().expect("child is set up as Label"),
                };
                match sort_column {
                    SortColumn::Name => label.set_text(&texts.name),
                    SortColumn::Extension => label.set_text(&texts.extension),
                    // Bound to the row's properties in setup.
                    SortColumn::Size | SortColumn::Modified | SortColumn::Attributes => {}
                }
                // Directory names in bold. Pango attributes, not a CSS class:
                // the classes of the label follow the mark (see setup).
                let bold = sort_column == SortColumn::Name && texts.bold;
                label.set_attributes(bold.then(bold_attributes).as_ref());
            });

            // The sorter only makes the header clickable and shows the arrow,
            // the model itself is sorted by dc-core.
            let column = gtk::ColumnViewColumn::builder()
                .id(id)
                .title(gettext(title))
                .factory(&factory)
                .sorter(&gtk::CustomSorter::new(|_, _| gtk::Ordering::Equal))
                .resizable(true)
                .expand(matches!(sort_column, SortColumn::Name))
                .build();
            self.column_view.append_column(&column);

            // The same column in the headers of the list and icons views, without cells.
            for header in &self.sort_headers {
                let header_column = gtk::ColumnViewColumn::builder()
                    .id(id)
                    .title(gettext(title))
                    .factory(&gtk::SignalListItemFactory::new())
                    .sorter(&gtk::CustomSorter::new(|_, _| gtk::Ordering::Equal))
                    .expand(matches!(sort_column, SortColumn::Name))
                    .build();
                header.append_column(&header_column);
            }
        }

        let first = self.column_view.columns().item(0).and_downcast::<gtk::ColumnViewColumn>();
        self.column_view.sort_by_column(first.as_ref(), gtk::SortType::Ascending);
    }

    /// The list view: full names, bold directories, marks as in details.
    /// Its rows follow the height of the panel.
    fn setup_list_view(&self, scrolled: &gtk::ScrolledWindow) {
        let factory = gtk::SignalListItemFactory::new();
        let this = self.this.clone();
        let column_width = self.list_column_width();
        factory.connect_setup(move |_, object| {
            // The grid makes every column as wide as the minimum width of
            // its cells, so that is set; longer names are ellipsized.
            let label = gtk::Label::builder()
                .xalign(0.0)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .max_width_chars(1)
                .hexpand(true)
                .build();
            let cell = name_cell(&label);
            cell.set_width_request(column_width);
            setup_cell_with(&this, list_item(object), cell.upcast_ref(), glow_columns::ALL);
        });
        let this = self.this.clone();
        factory.connect_bind(move |_, object| {
            let list_item = list_item(object);
            let row = list_item.item().and_downcast::<FileRow>().expect("rows are FileRow");
            let cell = list_item.child().expect("child is set up");
            let texts = row.texts();
            if let Some(view) = this.upgrade() {
                view.show_name_icon(&cell, texts);
            }
            let label = cell.last_child().and_downcast::<gtk::Label>().expect("a name cell ends with its label");
            label.set_text(&texts.full_name);
            label.set_attributes(texts.bold.then(bold_attributes).as_ref());
        });
        self.grid_view.set_factory(Some(&factory));

        let weak = self.this.clone();
        self.grid_view.connect_activate(move |_, _| {
            if let Some(view) = weak.upgrade() {
                view.activate();
            }
        });

        // As many rows as fit: the grid's "columns" are rows when it is
        // horizontal, both limits the same makes it exact.
        let weak = self.this.clone();
        scrolled.vadjustment().connect_page_size_notify(move |adjustment| {
            if let Some(view) = weak.upgrade() {
                let row_height = view.list_row_height();
                #[expect(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "a small positive row count, truncation intended"
                )]
                let rows = (adjustment.page_size() / f64::from(row_height)).floor().max(1.0) as u32;
                if rows != view.grid_view.max_columns() {
                    // Not now: this runs while the grid is laid out, a change
                    // made here would show only after the next relayout
                    // (e.g. scrolling), with the old rows stretched meanwhile.
                    let weak = view.this.clone();
                    glib::idle_add_local_once(move || {
                        if let Some(view) = weak.upgrade() {
                            view.grid_view.set_max_columns(rows.max(view.grid_view.min_columns()));
                            view.grid_view.set_min_columns(rows);
                            view.grid_view.set_max_columns(rows);
                        }
                    });
                }
            }
        });
    }

    /// The icons view: a type icon or a preview, the name below in up to
    /// two lines; previews are asked for as items come into view.
    fn setup_icon_view(&self) {
        let factory = gtk::SignalListItemFactory::new();
        let this = self.this.clone();
        factory.connect_setup(move |_, object| {
            let list_item = list_item(object);
            let icon = gtk::Image::builder().pixel_size(ICON_SIZE).build();
            let emblem = gtk::Image::builder()
                .pixel_size(ICON_SIZE / 4)
                .halign(gtk::Align::End)
                .valign(gtk::Align::End)
                .can_target(false)
                .build();
            emblem.add_css_class("dc-link-emblem");
            let icon_box = gtk::Overlay::builder().child(&icon).build();
            icon_box.add_overlay(&emblem);
            let preview = gtk::Picture::builder()
                .content_fit(gtk::ContentFit::Contain)
                .width_request(ICON_SIZE)
                .height_request(ICON_SIZE)
                .build();
            let label = gtk::Label::builder()
                .wrap(true)
                .wrap_mode(gtk::pango::WrapMode::WordChar)
                .lines(2)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .justify(gtk::Justification::Center)
                .max_width_chars(1)
                .width_request(ICON_SIZE)
                .build();
            let cell = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(4).build();
            cell.append(&icon_box);
            cell.append(&preview);
            cell.append(&label);

            // The preview, once made, replaces the type icon.
            let thumbnail = list_item.property_expression("item").chain_property::<FileRow>("thumbnail");
            thumbnail.bind(&preview, "paintable", Some(list_item));
            thumbnail
                .chain_closure::<bool>(glib::closure!(|_: Option<glib::Object>, t: Option<gdk::Texture>| t.is_some()))
                .bind(&preview, "visible", Some(list_item));
            list_item
                .property_expression("item")
                .chain_property::<FileRow>("thumbnail")
                .chain_closure::<bool>(glib::closure!(|_: Option<glib::Object>, t: Option<gdk::Texture>| t.is_none()))
                .bind(&icon_box, "visible", Some(list_item));
            setup_cell_with(&this, list_item, cell.upcast_ref(), glow_columns::ALL);
        });
        let this = self.this.clone();
        factory.connect_bind(move |_, object| {
            let list_item = list_item(object);
            let row = list_item.item().and_downcast::<FileRow>().expect("rows are FileRow");
            let cell = list_item.child().expect("child is set up");
            let texts = row.texts();
            if let Some(label) = cell.last_child().and_downcast::<gtk::Label>() {
                label.set_text(&texts.full_name);
                label.set_attributes(texts.bold.then(bold_attributes).as_ref());
            }
            let Some(view) = this.upgrade() else { return };
            // Always the colored ones: symbolic icons are drawn for 16 px,
            // this large their strokes look clumsy.
            let style = IconStyle::Colored;
            let icon = view.icon_of(texts, style);
            if let Some(icon_box) = cell.first_child().and_downcast::<gtk::Overlay>()
                && let Some(image) = icon_box.child().and_downcast::<gtk::Image>()
                && let Some(emblem) = icon_box.last_child().and_downcast::<gtk::Image>()
            {
                show_icon(&image, &emblem, &icon, texts.link, style);
            }
            if icon.image && row.thumbnail().is_none() {
                view.request_thumbnail(texts.file_name.clone());
            }
        });
        self.icon_view.set_factory(Some(&factory));

        let weak = self.this.clone();
        self.icon_view.connect_activate(move |_, _| {
            if let Some(view) = weak.upgrade() {
                view.activate();
            }
        });
    }

    /// Icons per row of the icons view, as laid out.
    fn icon_columns(&self) -> usize {
        let cell = self.icon_view.first_child().map_or(0, |cell| cell.width());
        if cell <= 0 {
            return 1;
        }
        usize::try_from(self.icon_view.width() / cell).unwrap_or(1).max(1)
    }

    /// Queues a preview of the image `name` of the current directory.
    fn request_thumbnail(&self, name: OsString) {
        // Items found by a search are of many directories; icons only.
        if self.is_found() {
            return;
        }
        let dir = self.path();
        let mut thumbnails = self.thumbnails.borrow_mut();
        if thumbnails.dir != dir {
            Self::forget_thumbnails(&mut thumbnails, dir);
        }
        if !thumbnails.requested.insert(name.clone()) {
            return;
        }
        thumbnails.queue.push_back(name);
        if thumbnails.running {
            return;
        }
        thumbnails.running = true;
        drop(thumbnails);

        let weak = self.this.clone();
        glib::spawn_future_local(async move {
            loop {
                let Some(view) = weak.upgrade() else { return };
                let job = {
                    let mut thumbnails = view.thumbnails.borrow_mut();
                    let next = thumbnails.queue.pop_front();
                    if next.is_none() {
                        thumbnails.running = false;
                    }
                    next.map(|name| (thumbnails.dir.clone(), name, Arc::clone(&thumbnails.cancel)))
                };
                drop(view);
                let Some((dir, name, cancel)) = job else { return };

                let path = dir.join(&name);
                let stop = Arc::clone(&cancel);
                let pixels = gio::spawn_blocking(move || {
                    if stop.load(Ordering::Relaxed) { None } else { load_preview(&path, ICON_SIZE * THUMBNAIL_SCALE) }
                })
                .await
                .ok()
                .flatten();

                let Some(view) = weak.upgrade() else { return };
                if let Some(pixels) = pixels
                    && !cancel.load(Ordering::Relaxed)
                    && view.path() == dir
                {
                    let texture = pixels.texture();
                    let index = view.panel.borrow().position_of(&name);
                    if let Some(row) = index.and_then(|index| view.store.item(position(index))).and_downcast::<FileRow>() {
                        row.set_thumbnail(Some(&texture));
                    }
                    view.thumbnails.borrow_mut().ready.insert(name, texture);
                }
            }
        });
    }

    /// Previews are of the directory shown: a new one starts empty, what
    /// is being made for the old one stops.
    fn forget_thumbnails(thumbnails: &mut Thumbnails, dir: PathBuf) {
        thumbnails.cancel.store(true, Ordering::Relaxed);
        thumbnails.cancel = Arc::new(AtomicBool::new(false));
        thumbnails.queue.clear();
        thumbnails.requested.clear();
        thumbnails.ready.clear();
        thumbnails.dir = dir;
    }

    /// Width of a name in the list view: `LIST_COLUMN_REM` times the font
    /// size (as CSS `rem`), less the horizontal padding of the cell.
    /// The icon of the item `texts` of the shown directory.
    fn icon_of(&self, texts: &RowTexts, style: IconStyle) -> FileIcon {
        let local = !self.is_found() && !self.in_archive();
        file_icon(texts, &self.path(), local, style)
    }

    /// The icon in a name cell made by [`name_cell`], hidden without icons.
    fn show_name_icon(&self, cell: &gtk::Widget, texts: &RowTexts) {
        let Some(icon_box) = cell.first_child().and_downcast::<gtk::Overlay>() else { return };
        let style = self.icon_style.get();
        icon_box.set_visible(style != IconStyle::None);
        if style == IconStyle::None {
            return;
        }
        if let Some(image) = icon_box.child().and_downcast::<gtk::Image>()
            && let Some(emblem) = icon_box.last_child().and_downcast::<gtk::Image>()
        {
            show_icon(&image, &emblem, &self.icon_of(texts, style), texts.link, style);
        }
    }

    /// What the next commands work on (the context menu sets it for one).
    pub fn set_target_scope(&self, scope: TargetScope) {
        self.panel.borrow_mut().set_scope(scope);
    }

    /// Icons in front of the names, or none: the rows shown are made anew.
    pub fn set_icon_style(&self, style: IconStyle) {
        if self.icon_style.replace(style) != style {
            let count = self.store.n_items();
            self.store.items_changed(0, count, count);
        }
    }

    fn list_column_width(&self) -> i32 {
        let font = self.grid_view.pango_context().font_description();
        let size = font.as_ref().map_or(0.0, |font| f64::from(font.size()) / f64::from(gtk::pango::SCALE));
        // Points to pixels at the 96 dpi GTK works in, unless given in pixels.
        let pixels = if font.as_ref().is_some_and(gtk::pango::FontDescription::is_size_absolute) { size } else { size * 96.0 / 72.0 };
        let pixels = if pixels > 0.0 { pixels } else { 16.0 };
        #[expect(clippy::cast_possible_truncation, reason = "a width of a few hundred pixels")]
        let width = (pixels * LIST_COLUMN_REM).round() as i32;
        width - LIST_CELL_SIDE_PADDING
    }

    /// Height of one name in the list view: that of a details row, so both
    /// views space their rows alike (the grid stretches its rows to it).
    /// Before any details row was laid out, a line of text and the padding.
    fn list_row_height(&self) -> i32 {
        let details_row = self
            .column_view
            .last_child()
            .and_then(|list| list.first_child())
            .map(|row| row.height())
            .filter(|height| *height > 0);
        if let Some(height) = details_row {
            self.details_row_height.set(height);
        }
        match self.details_row_height.get() {
            0 => {
                let (_, text_height) = self.grid_view.create_pango_layout(Some("Ág")).pixel_size();
                (text_height + LIST_CELL_PADDING).max(1)
            }
            height => height,
        }
    }

    /// Rows per column of the list view.
    fn list_rows(&self) -> usize {
        usize::try_from(self.grid_view.max_columns()).unwrap_or(1).max(1)
    }

    /// F9: the next view, in turn List, Details, Icons, the terminal and
    /// List again.
    pub fn cycle_view(&self) {
        if self.terminal_shown.get() {
            self.set_view_mode(ViewMode::List);
            return;
        }
        match self.mode.get() {
            ViewMode::List => self.set_view_mode(ViewMode::Details),
            ViewMode::Details => self.set_view_mode(ViewMode::Icons),
            ViewMode::Icons => self.show_terminal(),
        }
    }

    /// `cm_BriefView` / `cm_ColumnsView`: the same items, cursor, marks and
    /// sorting in another view. From the terminal, back to the files.
    pub fn set_view_mode(&self, mode: ViewMode) {
        if self.terminal_shown.get() {
            self.mode.set(mode);
            self.show_model();
            self.leave_terminal();
            return;
        }
        if mode == self.mode.get() {
            return;
        }
        let had_focus = self.has_focus();
        self.mode.set(mode);
        self.show_model();
        self.views.set_visible_child_name(mode.name());
        if had_focus {
            self.focus();
        } else {
            self.show_cursor();
        }
    }

    /// The items in the current view only. Each view makes widgets for the
    /// items it has, a hidden one without the size it would show them in
    /// makes them for all: thousands in a big directory, slowing the start
    /// and every listing.
    fn show_model(&self) {
        let mode = self.mode.get();
        let model = |shown: ViewMode| (mode == shown).then_some(&self.selection);
        self.column_view.set_model(model(ViewMode::Details));
        self.grid_view.set_model(model(ViewMode::List));
        self.icon_view.set_model(model(ViewMode::Icons));
    }

    /// The widget of the current view.
    fn list_widget(&self) -> gtk::Widget {
        match self.mode.get() {
            ViewMode::Details => self.column_view.clone().upcast(),
            ViewMode::List => self.grid_view.clone().upcast(),
            ViewMode::Icons => self.icon_view.clone().upcast(),
        }
    }

    /// Whether the keyboard focus is in this panel's list, or its terminal
    /// when shown.
    pub fn has_focus(&self) -> bool {
        if self.terminal_shown.get() {
            return self.terminal.borrow().as_ref().is_some_and(|terminal| terminal.has_focus());
        }
        let widget = self.list_widget();
        widget.has_focus() || widget.focus_child().is_some()
    }

    fn scroll_to_row(&self, index: u32, flags: gtk::ListScrollFlags) {
        // Not listed yet (the start), or nothing to show.
        if index >= self.store.n_items() {
            return;
        }
        match self.mode.get() {
            ViewMode::Details => self.column_view.scroll_to(index, None, flags, None),
            ViewMode::List => self.grid_view.scroll_to(index, flags, None),
            ViewMode::Icons => self.icon_view.scroll_to(index, flags, None),
        }
    }

    /// `cm_SortByName` and the like, as a click on the header: the same
    /// column again reverses, a new one starts descending for size and date
    /// (largest, newest first) as `DoSortByFunctions` of the original.
    pub fn sort_by(&self, column: SortColumn) {
        let current = self.panel.borrow().sorting();
        let direction = if current.column == column {
            current.direction.reversed()
        } else if matches!(column, SortColumn::Size | SortColumn::Modified) {
            SortDirection::Descending
        } else {
            SortDirection::Ascending
        };
        self.set_sorting(Sorting { column, direction });
    }

    /// `cm_ReverseOrder`.
    pub fn reverse_order(&self) {
        let current = self.panel.borrow().sorting();
        self.set_sorting(Sorting { direction: current.direction.reversed(), ..current });
    }

    fn set_sorting(&self, sorting: Sorting) {
        self.panel.borrow_mut().set_sorting(sorting);
        // Rows, status and the arrows of all headers.
        self.refresh();
    }

    /// Shows `sorting` in a header (its arrow), unless it shows it already.
    /// Changing it tells the panel through the sorter, which then sees no
    /// change and stops.
    fn show_sorting_in(header: &gtk::ColumnView, sorting: Sorting) {
        let shown = header.sorter().and_downcast::<gtk::ColumnViewSorter>().and_then(|sorter| sorting_from_header(&sorter));
        if shown == Some(sorting) {
            return;
        }
        let id = COLUMNS.iter().find(|(column, ..)| *column == sorting.column).map(|(_, id, _)| *id);
        let columns = header.columns();
        let column = (0..columns.n_items())
            .filter_map(|index| columns.item(index).and_downcast::<gtk::ColumnViewColumn>())
            .find(|candidate| candidate.id().as_deref() == id);
        let order = match sorting.direction {
            SortDirection::Ascending => gtk::SortType::Ascending,
            SortDirection::Descending => gtk::SortType::Descending,
        };
        header.sort_by_column(column.as_ref(), order);
    }

    /// All headers show the panel's sorting.
    fn update_list_headers(&self) {
        let sorting = self.panel.borrow().sorting();
        Self::show_sorting_in(&self.column_view, sorting);
        for header in &self.sort_headers {
            Self::show_sorting_in(header, sorting);
        }
    }

    fn connect_signals(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.column_view.connect_activate(move |_, _| {
            if let Some(view) = weak.upgrade() {
                view.activate();
            }
        });

        let weak = Rc::downgrade(self);
        self.selection.connect_selected_notify(move |selection| {
            if let Some(view) = weak.upgrade()
                && !view.syncing.get()
                && let Ok(index) = usize::try_from(selection.selected())
            {
                view.panel.borrow_mut().set_cursor(index);
            }
        });

        // After the handler above: the panel's cursor is where the list's is.
        // New rows (another directory, a reload) count too.
        let weak = Rc::downgrade(self);
        self.selection.connect_selected_item_notify(move |_| {
            if let Some(view) = weak.upgrade() {
                for callback in view.cursor_listeners.borrow().iter() {
                    callback();
                }
            }
        });

        // A click on any header sorts the panel; the others then show it
        // too (`update_list_headers`), without sorting again.
        for header in std::iter::once(&self.column_view).chain(&self.sort_headers) {
            let Some(sorter) = header.sorter().and_downcast::<gtk::ColumnViewSorter>() else { continue };
            let weak = Rc::downgrade(self);
            sorter.connect_changed(move |sorter, _| {
                if let Some(view) = weak.upgrade()
                    && let Some(sorting) = sorting_from_header(sorter)
                    && sorting != view.panel.borrow().sorting()
                {
                    view.panel.borrow_mut().set_sorting(sorting);
                    view.refresh();
                }
            });
        }
    }

    /// Rebuilds all rows from the panel state.
    fn refresh(&self) {
        self.listed.set(true);
        // New rows replace the focused one; the focus would fall to some
        // other widget (a column header) and the arrows would move there.
        let had_focus = self.has_focus();
        let panel = self.panel.borrow();
        // Previews made already stay with their rows (sorting, marks).
        let thumbnails = self.thumbnails.borrow();
        let same_dir = thumbnails.dir == panel.path();
        // Lights stay with their names in the same directory.
        let mut glows = self.glows.borrow_mut();
        if glows.dir != panel.path() {
            panel.path().clone_into(&mut glows.dir);
            glows.lit.clear();
        }
        let rows: Vec<FileRow> = panel
            .items()
            .iter()
            .map(|item| {
                let row = FileRow::new(item, &self.tz);
                if same_dir && let Some(texture) = thumbnails.ready.get(&item.entry().name) {
                    row.set_thumbnail(Some(texture));
                }
                if let Some(&(glow, columns, _)) = glows.lit.get(&item.entry().name) {
                    row.set_glow(glow, columns);
                }
                row
            })
            .collect();
        drop(thumbnails);
        drop(glows);

        self.syncing.set(true);
        self.store.splice(0, self.store.n_items(), &rows);
        self.syncing.set(false);

        let path = panel.path().to_owned();
        let watchable = !panel.is_found() && self.source.archive_of(&path).is_none();
        drop(panel);
        self.watch(watchable.then(|| path.clone()));
        self.show_path_line();
        self.update_status();
        self.update_list_headers();
        if had_focus {
            self.focus();
        } else {
            self.show_cursor();
        }
        for callback in self.path_listeners.borrow().iter() {
            callback(&path);
        }
        // The terminal behind the files goes along.
        let terminal = self.terminal.borrow().clone();
        if let Some(terminal) = terminal {
            terminal.follow(&self.local_dir());
        }
    }

    /// The source bookmarks: a directory they name shows by those names in
    /// the path line (`Soubory PC1 > Disky > Disk D/EU`), the real path in
    /// its tooltip.
    pub fn set_bookmarks(&self, bookmarks: Option<Rc<SourceBookmarks>>) {
        *self.bookmarks.borrow_mut() = bookmarks;
        self.show_path_line();
    }

    fn show_path_line(&self) {
        let panel = self.panel.borrow();
        let path = panel.path();
        let named = (!panel.is_found())
            .then(|| self.bookmarks.borrow().as_ref()?.named_path(path, &glib::home_dir(), |name| std::env::var_os(name)))
            .flatten();
        let label = &self.path_edit.label;
        if panel.is_found() {
            label.set_text(&fill(&gettext("Search result: {path}"), &[("path", &path.display())]));
            label.set_tooltip_text(None);
        } else if let Some(named) = named {
            label.set_text(&named);
            label.set_tooltip_text(Some(&path.display().to_string()));
        } else {
            label.set_text(&path.display().to_string());
            label.set_tooltip_text(None);
        }
    }

    /// `callback` runs after every listing (new directory or reload), with
    /// the shown path; also right away with the current one.
    pub fn connect_path_changed(&self, callback: impl Fn(&Path) + 'static) {
        callback(self.panel.borrow().path());
        self.path_listeners.borrow_mut().push(Box::new(callback));
    }

    /// Drag and drop as the original (`TFileViewWithMainCtrl`): a drag
    /// starting on a marked item carries all marked ones, on an unmarked
    /// one only that item. Nothing in archives (not on disk) and not `..`.
    fn drag_paths(&self, index: usize) -> Vec<PathBuf> {
        if self.in_archive() {
            return Vec::new();
        }
        let panel = self.panel.borrow();
        let Some(item) = panel.items().get(index).filter(|item| !item.is_parent()) else { return Vec::new() };
        if item.is_selected() {
            panel.items().iter().filter(|item| item.is_selected()).map(|item| panel.item_path(item)).collect()
        } else {
            vec![panel.item_path(item)]
        }
    }

    /// What a drag from the item at `index` carries, when it is more than
    /// that item (it is marked, with others): the counts to show under the
    /// pointer, the name alone would say one.
    fn drag_text(&self, index: usize) -> Option<String> {
        let panel = self.panel.borrow();
        if !panel.items().get(index).is_some_and(dc_core::FileItem::is_selected) {
            return None;
        }
        let (dirs, files): (Vec<_>, Vec<_>) =
            panel.items().iter().filter(|item| item.is_selected()).partition(|item| item.is_directory_like());
        (dirs.len() + files.len() > 1).then(|| count_text(files.len(), dirs.len()))
    }

    /// Where a drop on the item at `index` goes: into a directory (or a
    /// link to one), `..` into the parent. `None` for anything else, which
    /// the panel's directory takes (see `panel_column`).
    fn drop_dir(&self, index: usize) -> Option<PathBuf> {
        if self.in_archive() || self.is_found() {
            return None;
        }
        let panel = self.panel.borrow();
        let item = panel.items().get(index)?;
        if item.is_parent() {
            panel.path().parent().map(Path::to_owned)
        } else {
            item.is_directory_like().then(|| panel.item_path(item))
        }
    }

    /// `callback` takes a double click on an item, as Enter.
    pub fn connect_activated(&self, callback: impl Fn() + 'static) {
        *self.activated.borrow_mut() = Some(Rc::new(callback));
    }

    fn activate(&self) {
        let activated = self.activated.borrow().clone();
        match activated {
            Some(activated) => activated(),
            None => self.open_current(),
        }
    }

    /// `allowed` says whether a drag of rows may start now.
    pub fn set_drag_allowed(&self, allowed: impl Fn() -> bool + 'static) {
        *self.drag_allowed.borrow_mut() = Some(Rc::new(allowed));
    }

    fn may_drag(&self) -> bool {
        self.drag_allowed.borrow().as_ref().is_none_or(|allowed| allowed())
    }

    /// `callback` takes the files dropped on a directory of the panel.
    pub fn connect_dropped(&self, callback: impl Fn(Vec<PathBuf>, PathBuf, DropMode, gdk::Rectangle) + 'static) {
        *self.dropped.borrow_mut() = Some(Rc::new(callback));
    }

    fn files_dropped(&self, files: Vec<PathBuf>, dir: PathBuf, mode: DropMode, at: gdk::Rectangle) {
        let dropped = self.dropped.borrow().clone();
        if let Some(dropped) = dropped {
            dropped(files, dir, mode, at);
        }
    }

    /// Whether a drag of this panel's items is on its way (to unmark them
    /// once dropped, as the original).
    pub fn is_dragging(&self) -> bool {
        self.dragging.get()
    }

    /// `callback` runs when the item under the cursor may have changed,
    /// often several times for one change: it should only schedule work.
    pub fn connect_cursor_changed(&self, callback: impl Fn() + 'static) {
        self.cursor_listeners.borrow_mut().push(Box::new(callback));
    }

    /// What the quick view shows for the item under the cursor: `..` is
    /// the directory above.
    /// Where the panel is for the quick view to follow: its directory and
    /// the item under the cursor (`None` on `..`); `None` in an archive or
    /// a list of items found, which are no directory on disk.
    pub fn quick_view_place(&self) -> Option<Place> {
        if self.in_archive() || self.is_found() {
            return None;
        }
        let panel = self.panel.borrow();
        let cursor = panel.current_item().filter(|item| !item.is_parent()).map(|item| panel.item_path(item));
        Some(Place { dir: panel.path().to_owned(), cursor })
    }

    pub fn quick_view_subject(&self) -> Option<Subject> {
        let panel = self.panel.borrow();
        let item = panel.current_item()?;
        if item.is_parent() {
            // Out of the items found, `..` goes to the directory they are under.
            let up = if panel.is_found() { panel.path() } else { panel.path().parent()? };
            return Some(Subject::Directory(up.to_owned()));
        }
        let path = panel.item_path(item);
        let dir = item.dir().unwrap_or(panel.path());
        Some(if self.source.archive_of(dir).is_some() {
            Subject::InArchive(path)
        } else if item.entry().kind == EntryKind::Directory || matches!(item.entry().kind, EntryKind::Symlink { to_directory: true }) {
            Subject::Directory(path)
        } else {
            Subject::File(path)
        })
    }

    /// Copies marks from the panel to the rows. Only changed rows get the
    /// property set, bound cells restyle on its notification.
    fn sync_marks(&self) {
        let panel = self.panel.borrow();
        for (index, item) in panel.items().iter().enumerate() {
            if let Some(row) = self.store.item(position(index)).and_downcast::<FileRow>()
                && row.marked() != item.is_selected()
            {
                row.set_marked(item.is_selected());
            }
        }
    }

    /// How far PgUp/PgDn jump: the number of fully visible rows.
    fn rows_per_page(&self) -> usize {
        // The list view moves by a column less one, as the original.
        if self.mode.get() == ViewMode::List {
            return self.list_rows().saturating_sub(1).max(1);
        }
        // The icons view by the rows fully visible.
        if self.mode.get() == ViewMode::Icons {
            let cell = self.icon_view.first_child().map_or(0, |cell| cell.height());
            let visible = if cell > 0 { self.icon_view.height() / cell } else { 1 };
            return self.icon_columns() * usize::try_from(visible).unwrap_or(1).max(1);
        }
        let rows = self.store.n_items();
        let Some(adjustment) = self.column_view.vadjustment() else { return 1 };
        if rows == 0 || adjustment.upper() <= 0.0 {
            return 1;
        }
        // The header scrolls with the rows, count it as one more row.
        let row_height = adjustment.upper() / f64::from(rows + 1);
        let visible = (adjustment.page_size() / row_height).floor() - 1.0;
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a small positive row count, at least 1, truncation intended"
        )]
        let visible = visible.max(1.0) as usize;
        visible
    }

    fn update_status(&self) {
        let type_ahead = self.type_ahead.borrow();
        if type_ahead.is_active(Instant::now()) {
            // rsSearchStatus of the original.
            self.status_label.set_text(&fill(&gettext("(SEARCH: {text})"), &[("text", &type_ahead.text())]));
        } else {
            self.status_label.set_text(&format::selection_info(&self.panel.borrow().selection_info()));
        }
    }

    /// Puts the list selection on the panel cursor and scrolls to it. Keyboard
    /// focus moves along only when the panel already has it.
    fn show_cursor(&self) {
        let cursor = position(self.panel.borrow().cursor());
        self.syncing.set(true);
        self.selection.set_selected(cursor);
        self.syncing.set(false);

        let flags = if self.has_focus() { gtk::ListScrollFlags::FOCUS } else { gtk::ListScrollFlags::NONE };
        self.scroll_to_row(cursor, flags);
    }

    /// Whether the item under the cursor is a checksum file by its name
    /// (`dc_core::checksum`), on disk: Enter shows it checked.
    pub fn current_is_checksum_file(&self) -> bool {
        if self.in_archive() {
            return false;
        }
        let panel = self.panel.borrow();
        panel.current_item().is_some_and(|item| {
            !item.is_parent() && !item.is_directory_like() && dc_core::checksum::is_checksum_file_name(&item.entry().name.to_string_lossy())
        })
    }

    /// The item under the cursor, for F4 and Shift+F4; not `..`.
    pub fn current_path(&self) -> Option<PathBuf> {
        let panel = self.panel.borrow();
        let item = panel.current_item().filter(|item| !item.is_parent())?;
        Some(panel.item_path(item))
    }

    /// In the application for its type, as the desktop decides (Enter, F4).
    pub fn open_file(&self, path: &Path) {
        self.launch(path, false);
    }

    /// Shift+F4: the desktop's dialog of applications that can open it
    /// (the portal's application chooser).
    pub fn open_file_with(&self, path: &Path) {
        self.launch(path, true);
    }

    fn launch(&self, path: &Path, ask: bool) {
        let launcher = gtk::FileLauncher::new(Some(&gio::File::for_path(path)));
        launcher.set_always_ask(ask);
        let window = self.window();
        let parent = window.clone();
        let message = fill(&gettext("Cannot open {path}"), &[("path", &path.display())]);
        launcher.launch(window.as_ref(), None::<&gio::Cancellable>, move |result| {
            match result {
                Ok(()) => {}
                // Closed the choice of applications without one.
                Err(err) if err.matches(gtk::DialogError::Dismissed) || err.matches(gio::IOErrorEnum::Cancelled) => {}
                Err(err) => dialogs::show_error(parent.as_ref(), &message, &err.to_string()),
            }
        });
    }

    pub fn show_error(&self, err: &dc_vfs::Error) {
        dialogs::show_error(self.window().as_ref(), &err.to_string(), &err.reason());
    }

    /// The window the panel is in, parent for its dialogs.
    pub fn window(&self) -> Option<gtk::Window> {
        self.root.root().and_downcast::<gtk::Window>()
    }

    /// Read access to the panel state, e.g. for the items a command works on.
    pub fn panel(&self) -> Ref<'_, Panel> {
        self.panel.borrow()
    }

    /// Whether the panel shows the inside of an archive.
    /// Whether the panel shows items found by a search ("Feed to panel").
    pub fn is_found(&self) -> bool {
        self.panel.borrow().is_found()
    }

    /// "Feed to panel": the items at `paths` found by a search, shown
    /// under `base`, where `..` goes back to.
    pub fn show_found(&self, paths: Vec<PathBuf>, base: PathBuf) {
        let left = self.leaving();
        self.panel.borrow_mut().show_found(&*self.source, base, paths);
        self.arrived(left);
    }

    pub fn in_archive(&self) -> bool {
        self.archive_file().is_some()
    }

    /// The archive file the panel shows the inside of.
    pub fn archive_file(&self) -> Option<PathBuf> {
        self.source.archive_of(&self.path())
    }

    /// Bytes of the files at or under `path` inside the archive.
    pub fn archive_bytes(&self, path: &Path) -> u64 {
        self.source.archive_bytes(path)
    }

    /// After a change on disk: lists the directory again, or leaves it for
    /// the nearest existing parent when it is gone.
    pub fn reload_or_leave(&self) {
        let result = self.panel.borrow_mut().reload_or_leave(&*self.source);
        match result {
            Ok(()) => self.refresh(),
            Err(err) => self.show_error(&err),
        }
    }

    /// Hidden items (names starting with a dot) listed or not, the
    /// directory listed again with the cursor kept.
    pub fn set_show_hidden(&self, show: bool) {
        if self.panel.borrow().shows_hidden() == show {
            return;
        }
        self.panel.borrow_mut().set_show_hidden(show);
        if self.listed.get() {
            self.reload_or_leave();
        }
    }

    /// Lists the directory again with the cursor on `name`.
    pub fn reload_focusing(&self, name: &OsStr) {
        let result = self.panel.borrow_mut().reload_focusing(&*self.source, Some(name));
        match result {
            Ok(()) => self.refresh(),
            Err(err) => self.show_error(&err),
        }
    }

    /// Watches `dir` for this panel instead of what it watched before;
    /// `None` watches nothing.
    fn watch(&self, dir: Option<PathBuf>) {
        if *self.watched.borrow() == dir {
            return;
        }
        if let Some(old) = self.watched.take() {
            self.watcher.unwatch(&old);
        }
        *self.watched.borrow_mut() = dir.filter(|dir| self.watcher.watch(dir));
    }

    /// Shows what changed on disk in the watched directory (see
    /// `watcher.rs`); `events` are of all watched directories. The rows
    /// of the names touched are listed again, one by one, the rest stays.
    pub fn apply_changes(&self, events: &[WatchEvent]) {
        let Some(dir) = self.watched.borrow().clone() else { return };
        let Batch { names, glows, renames, relist } = Batch::of(events, &dir);
        if relist || names.len() > MANY_CHANGES {
            // Gone: off to the nearest parent, watched instead.
            self.reload_or_leave();
            return;
        }
        if names.is_empty() {
            return;
        }

        let had_focus = self.has_focus();
        let tz = &self.tz;
        // The panel first, the rows after: a row put into the list is
        // shown right away, and its cells read the panel (the icon).
        let mut panel = self.panel.borrow_mut();
        let cursor_name = panel.current_item().map(|item| item.entry().name.clone());
        let mut cursor_updated = false;
        let mut changes = Vec::new();
        for &name in &names {
            match panel.update_entry(&*self.source, name) {
                EntryUpdate::Unchanged => {}
                EntryUpdate::Inserted(index) => {
                    changes.push(RowChange::Insert(index, FileRow::new(&panel.items()[index], tz), name));
                }
                EntryUpdate::Updated(index) => {
                    changes.push(RowChange::Update(index, Box::new(panel.items()[index].clone()), name));
                    cursor_updated |= index == panel.cursor();
                }
                EntryUpdate::Removed(index) => changes.push(RowChange::Remove(index)),
                EntryUpdate::Moved { from, to } => {
                    changes.push(RowChange::Move(from, to, FileRow::new(&panel.items()[to], tz), name));
                }
            }
        }
        // Renamed by someone else: the cursor goes along, as in the original.
        for (from, to) in renames {
            if cursor_name.as_deref() == Some(from)
                && let Some(index) = panel.position_of(to)
            {
                panel.set_cursor(index);
            }
        }
        let cursor = position(panel.cursor());
        let cursor_writing =
            panel.current_item().is_some_and(|item| glows.get(item.entry().name.as_os_str()) == Some(&Glow::Writing));
        drop(panel);

        let mut stale_thumbnails = Vec::new();
        self.syncing.set(true);
        // The columns that changed, by name, for their light.
        let mut changed_columns: HashMap<&OsStr, u32> = HashMap::new();
        for change in changes {
            match change {
                RowChange::Insert(index, row, name) => {
                    self.store.insert(position(index), &row);
                    *changed_columns.entry(name).or_default() |= glow_columns::NEW;
                }
                RowChange::Update(index, item, name) => {
                    if let Some(row) = self.store.item(position(index)).and_downcast::<FileRow>() {
                        *changed_columns.entry(name).or_default() |= row.update(&item, tz);
                        if row.thumbnail().is_some() && glows.get(name) != Some(&Glow::Writing) {
                            stale_thumbnails.push((row, name.to_owned()));
                        }
                    }
                }
                RowChange::Remove(index) => self.store.remove(position(index)),
                RowChange::Move(from, to, row, name) => {
                    if let Some(old) = self.store.item(position(from)).and_downcast::<FileRow>() {
                        *changed_columns.entry(name).or_default() |= row.differences(&old);
                    }
                    self.store.remove(position(from));
                    self.store.insert(position(to), &row);
                }
            }
        }
        // The list moved its highlight along with the rows, or off a gone one.
        if self.selection.selected() != cursor {
            self.selection.set_selected(cursor);
        }
        self.syncing.set(false);

        // A preview of an image that changed is made again.
        for (row, name) in stale_thumbnails {
            row.set_thumbnail(None::<gdk::Texture>);
            let mut thumbnails = self.thumbnails.borrow_mut();
            thumbnails.ready.remove(&name);
            thumbnails.requested.remove(&name);
            drop(thumbnails);
            if self.mode.get() == ViewMode::Icons {
                self.request_thumbnail(name);
            }
        }
        for (name, glow) in glows {
            let mut columns = changed_columns.get(name).copied().unwrap_or_default();
            // Writing shows where it goes on, size and time together (one
            // of them alone after a write would only be the one that
            // happened to change); a change not seen in any column (a
            // write of the same size within the second) too.
            if glow == Glow::Writing || columns == 0 || columns & glow_columns::WRITTEN != 0 {
                columns |= glow_columns::WRITTEN;
            }
            self.light(name, glow, columns);
        }
        if had_focus && !self.has_focus() {
            self.focus();
        }
        self.update_status();
        // The quick view shows the file again, once it is written.
        if cursor_updated && !cursor_writing {
            for callback in self.cursor_listeners.borrow().iter() {
                callback();
            }
        }
    }

    /// Lights the row of `name` up: [`Glow::Changed`] fades, [`Glow::Writing`]
    /// pulses until no more writing comes for [`WRITING_QUIET`].
    /// Only `columns` ([`glow_columns`]) of it in the details view.
    fn light(&self, name: &OsStr, glow: Glow, columns: u32) {
        let Some(index) = self.panel.borrow().position_of(name) else { return };
        let until = Instant::now() + if glow == Glow::Writing { WRITING_QUIET } else { CHANGED_GLOW };
        self.glows.borrow_mut().lit.insert(name.to_owned(), (glow, columns, until));
        if let Some(row) = self.store.item(position(index)).and_downcast::<FileRow>() {
            row.set_glow(glow, columns);
        }
        self.tick_glows();
    }

    /// Puts out what has shone long enough (writing over: one more fading),
    /// and checks again while anything is lit.
    fn tick_glows(&self) {
        let mut glows = self.glows.borrow_mut();
        if glows.ticking {
            return;
        }
        glows.ticking = true;
        drop(glows);
        let this = self.this.clone();
        glib::timeout_add_local(GLOW_TICK, move || {
            let Some(view) = this.upgrade() else { return glib::ControlFlow::Break };
            let now = Instant::now();
            let mut changes = Vec::new();
            let mut glows = view.glows.borrow_mut();
            glows.lit.retain(|name, (glow, columns, until)| {
                if *until > now {
                    return true;
                }
                let next = if *glow == Glow::Writing { Glow::Changed } else { Glow::None };
                changes.push((name.clone(), next, *columns));
                *glow = next;
                *until = now + CHANGED_GLOW;
                next != Glow::None
            });
            glows.ticking = !glows.lit.is_empty();
            let ticking = glows.ticking;
            // Lit for two ticks, dark for two.
            glows.beat = glows.beat.wrapping_add(1);
            let pulse = ticking && glows.beat % 4 < 2;
            drop(glows);
            if pulse {
                view.root.add_css_class("dc-pulse");
            } else {
                view.root.remove_css_class("dc-pulse");
            }
            for (name, glow, columns) in changes {
                let index = view.panel.borrow().position_of(&name);
                if let Some(row) = index.and_then(|index| view.store.item(position(index))).and_downcast::<FileRow>() {
                    row.set_glow(glow, columns);
                }
            }
            if ticking { glib::ControlFlow::Continue } else { glib::ControlFlow::Break }
        });
    }
}

/// What every cell showing a row does, in both views: Ctrl+click and
/// Shift+click mark files (the cell handles them before the row does,
/// which would otherwise just move the cursor), and the cell follows
/// `marked`, `changed` and `writing` of whatever row it currently shows, so
/// a changed mark or a change on disk restyles it without rebinding.
/// `columns`: what the cell shows ([`glow_columns`]), it lights up when
/// a glow lights any of them.
fn setup_cell(view: &Weak<PanelView>, list_item: &gtk::ListItem, label: &gtk::Label, columns: u32) {
    setup_cell_with(view, list_item, label.upcast_ref(), columns);
}

/// As [`setup_cell`] for a cell whose `child` holds a label and more.
fn setup_cell_with(view: &Weak<PanelView>, list_item: &gtk::ListItem, child: &gtk::Widget, columns: u32) {
    add_drag_and_drop(view, list_item, child);

    // A right click: which item, for the views, which show the menu
    // (`connect_right_click`); the click goes on to them.
    let right = gtk::GestureClick::builder().button(gdk::BUTTON_SECONDARY).build();
    let (weak, item) = (view.clone(), list_item.downgrade());
    right.connect_pressed(move |_, _, _, _| {
        if let (Some(view), Some(item)) = (weak.upgrade(), item.upgrade()) {
            view.right_clicked.set(usize::try_from(item.position()).ok());
        }
    });
    child.add_controller(right);

    let click = gtk::GestureClick::new();
    let (view, item) = (view.clone(), list_item.downgrade());
    click.connect_pressed(move |gesture, _, _, _| {
        let modifiers = gesture.current_event_state();
        if !modifiers.intersects(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK) {
            return;
        }
        gesture.set_state(gtk::EventSequenceState::Claimed);
        if let (Some(view), Some(item)) = (view.upgrade(), item.upgrade())
            && let Ok(index) = usize::try_from(item.position())
        {
            view.clicked_with_modifiers(index, modifiers);
        }
    });
    child.add_controller(click);

    // On the whole cell (in the icons view the icon too), the label
    // inherits the color of a mark.
    let item = list_item.property_expression("item");
    let marked = item.chain_property::<FileRow>("marked");
    let changed = item.chain_property::<FileRow>("changed");
    let writing = item.chain_property::<FileRow>("writing");
    let lit = item.chain_property::<FileRow>("glow-columns");
    gtk::ClosureExpression::new::<Vec<String>>(
        [marked.upcast(), changed.upcast(), writing.upcast(), lit.upcast()],
        glib::closure!(move |_: Option<glib::Object>, marked: bool, changed: bool, writing: bool, lit: u32| {
            let mut classes = Vec::new();
            if marked {
                classes.push("dc-marked".to_owned());
            }
            if lit & columns != 0 {
                if writing {
                    classes.push("dc-writing".to_owned());
                } else if changed {
                    classes.push("dc-changed".to_owned());
                }
            }
            classes
        }),
    )
    .bind(child, "css-classes", Some(list_item));

    list_item.set_child(Some(child));
}

/// "5 files", "2 folders", both together as one sum ("7 files/folders"):
/// what a drag of several items carries.
fn count_text(files: usize, dirs: usize) -> String {
    let (text, count) = match (files, dirs) {
        (_, 0) => (ngettext("{count} file", "{count} files", plural_count(files)), files),
        (0, _) => (ngettext("{count} folder", "{count} folders", plural_count(dirs)), dirs),
        _ => {
            let count = files + dirs;
            (npgettext("dragged items", "{count} file/folder", "{count} files/folders", plural_count(count)), count)
        }
    };
    fill(&text, &[("count", &count)])
}

/// A cell's part of drag and drop: dragging its item (all marked ones
/// when it is marked) and taking drops when its item is a directory.
fn add_drag_and_drop(view: &Weak<PanelView>, list_item: &gtk::ListItem, child: &gtk::Widget) {
    let index_of = |item: &glib::WeakRef<gtk::ListItem>| item.upgrade().and_then(|item| usize::try_from(item.position()).ok());

    let drag = gtk::DragSource::builder().actions(gdk::DragAction::COPY | gdk::DragAction::MOVE).build();
    let (source_view, item) = (view.clone(), list_item.downgrade());
    drag.connect_prepare(move |_, _, _| {
        let view = source_view.upgrade()?;
        if !view.may_drag() {
            return None;
        }
        let paths = view.drag_paths(index_of(&item)?);
        if paths.is_empty() {
            return None;
        }
        let files: Vec<gio::File> = paths.iter().map(gio::File::for_path).collect();
        Some(gdk::ContentProvider::for_value(&gdk::FileList::from_array(&files).to_value()))
    });
    let (begin_view, cell, item) = (view.clone(), child.downgrade(), list_item.downgrade());
    drag.connect_drag_begin(move |source, drag| {
        let view = begin_view.upgrade();
        if let Some(view) = &view {
            view.dragging.set(true);
        }
        // Several items: their counts under the pointer, one: its cell.
        if let Some(text) = view.zip(index_of(&item)).and_then(|(view, index)| view.drag_text(index)) {
            let label = gtk::Label::new(Some(&text));
            label.add_css_class("dc-drag-count");
            gtk::DragIcon::for_drag(drag).set_child(Some(&label));
        } else if let Some(cell) = cell.upgrade() {
            source.set_icon(Some(&gtk::WidgetPaintable::new(Some(&cell))), 0, 0);
        }
    });
    let end_view = view.clone();
    drag.connect_drag_end(move |_, _, _| {
        if let Some(view) = end_view.upgrade() {
            view.dragging.set(false);
        }
    });
    child.add_controller(drag);

    let target = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY | gdk::DragAction::MOVE);
    let (target_view, item) = (view.clone(), list_item.downgrade());
    let dir_of: Rc<dyn Fn() -> Option<(Rc<PanelView>, PathBuf)>> = Rc::new(move || {
        let view = target_view.upgrade()?;
        let dir = view.drop_dir(index_of(&item)?)?;
        Some((view, dir))
    });
    let accept_dir = Rc::clone(&dir_of);
    target.connect_accept(move |_, drop| accept_dir().is_some_and(|(_, dir)| !pointless_drop(drop, &dir)));
    let cell = child.downgrade();
    target.connect_enter(move |target, _, _| {
        if let Some(cell) = cell.upgrade() {
            cell.add_css_class("dc-drop-target");
        }
        drop_action(target)
    });
    target.connect_motion(|target, _, _| drop_action(target));
    let cell = child.downgrade();
    target.connect_leave(move |_| {
        if let Some(cell) = cell.upgrade() {
            cell.remove_css_class("dc-drop-target");
        }
    });
    target.connect_drop(move |target, value, x, y| {
        let (Some((view, dir)), Ok(files)) = (dir_of(), value.get::<gdk::FileList>()) else { return false };
        let paths: Vec<PathBuf> = files.files().iter().filter_map(gio::prelude::FileExt::path).collect();
        if paths.is_empty() {
            return false;
        }
        let at = menu_point(&view, target.widget(), x, y);
        view.files_dropped(paths, dir, drop_mode(target), at);
        true
    });
    child.add_controller(target);
}

/// A change of the rows by [`PanelView::apply_changes`], made once the
/// panel is no longer borrowed.
enum RowChange<'a> {
    /// A new item: its row.
    Insert(usize, FileRow, &'a OsStr),
    Update(usize, Box<dc_core::FileItem>, &'a OsStr),
    Remove(usize),
    /// Changed so that it sorts elsewhere: from, to, its new row.
    Move(usize, usize, FileRow, &'a OsStr),
}

/// What a drop asks for, by the keys held when it falls.
///
/// The keys are seen only in drags of this program: in a drag of another
/// one (Dolphin, Files) the keyboard stays with it. A desktop may turn
/// Shift into moving as the action of the drop itself (Hyprland does
/// not). Anything less sure asks.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DropMode {
    /// Shift: moving (the dialog of F6).
    Move,
    /// Anything else: a menu asks whether to copy or move.
    Ask,
}

/// The mode of the drop going on over `target`, see [`DropMode`].
pub fn drop_mode(target: &gtk::DropTarget) -> DropMode {
    let shift = target.current_event_state().contains(gdk::ModifierType::SHIFT_MASK);
    // Never offered as the preferred action (see `drop_action`): moving
    // here is the desktop's choice. Only in a drag of another application:
    // in our own the keys are seen, and GTK gives MOVE without any.
    let desktop_moves =
        target.current_drop().is_some_and(|drop| drop.drag().is_none() && drop.actions() == gdk::DragAction::MOVE);
    if shift || desktop_moves { DropMode::Move } else { DropMode::Ask }
}

/// The action the cursor shows over `target`: moving with Shift.
pub fn drop_action(target: &gtk::DropTarget) -> gdk::DragAction {
    if drop_mode(target) == DropMode::Move { gdk::DragAction::MOVE } else { gdk::DragAction::COPY }
}

/// A point of `widget` in [`PanelView::menu_parent`] of `view`, for a
/// menu there.
pub fn menu_point(view: &PanelView, widget: Option<gtk::Widget>, x: f64, y: f64) -> gdk::Rectangle {
    #[expect(clippy::cast_possible_truncation, reason = "a position on screen")]
    let point = gtk::graphene::Point::new(x as f32, y as f32);
    let point = widget.and_then(|widget| widget.compute_point(&view.menu_parent(), &point)).unwrap_or(point);
    #[expect(clippy::cast_possible_truncation, reason = "a position on screen")]
    gdk::Rectangle::new(point.x() as i32, point.y() as i32, 1, 1)
}

/// A drop of our own drag that would do nothing: a directory onto itself,
/// or items into the directory they are in already. Drags of other
/// applications are always taken.
pub fn pointless_drop(drop: &gdk::Drop, dir: &Path) -> bool {
    let Some(files) = drop
        .drag()
        .and_then(|drag| drag.content().value(gdk::FileList::static_type()).ok())
        .and_then(|value| value.get::<gdk::FileList>().ok())
    else {
        return false;
    };
    let paths: Vec<PathBuf> = files.files().iter().filter_map(gio::prelude::FileExt::path).collect();
    paths.iter().any(|path| path == dir) || paths.iter().all(|path| path.parent() == Some(dir))
}

/// Runs `callback` when the keyboard focus comes into `widget`.
fn notify_focus_enter(widget: &gtk::Widget, callback: &Rc<dyn Fn()>) {
    let focus = gtk::EventControllerFocus::new();
    let callback = Rc::clone(callback);
    focus.connect_enter(move |_| callback());
    widget.add_controller(focus);
}

/// Directories cannot be created in `dir` (no permission, a disk mounted
/// read-only): the hint at the path entry and in the question.
pub fn no_permission_to_create(dir: &Path) -> String {
    fill(&gettext("You may not create directories in {path}."), &[("path", &dir.display())])
}

/// Told when something is asked of a file inside an archive that only
/// works on disk for now (opening, editing, copying, ...).
pub fn not_in_archives() -> String {
    gettext("Archives can only be browsed so far.")
}

/// Sort headers for the list and icons views: a details table without
/// rows; its columns are added with those of the details view.
fn sort_header() -> gtk::ColumnView {
    let header = gtk::ColumnView::builder()
        .model(&gtk::NoSelection::new(Some(gio::ListStore::new::<FileRow>())))
        .reorderable(false)
        .focusable(false)
        .build();
    header.add_css_class("data-table");
    header
}

fn bold_attributes() -> gtk::pango::AttrList {
    let attributes = gtk::pango::AttrList::new();
    attributes.insert(gtk::pango::AttrInt::new_weight(gtk::pango::Weight::Bold));
    attributes
}

fn list_item(object: &glib::Object) -> &gtk::ListItem {
    object.downcast_ref::<gtk::ListItem>().expect("column factories get ListItems")
}

fn position(index: usize) -> u32 {
    u32::try_from(index).unwrap_or(u32::MAX)
}

fn sorting_from_header(sorter: &gtk::ColumnViewSorter) -> Option<Sorting> {
    let id = sorter.primary_sort_column()?.id()?;
    let (column, _, _) = COLUMNS.iter().find(|(_, column_id, _)| *column_id == id.as_str())?;
    let direction = match sorter.primary_sort_order() {
        gtk::SortType::Descending => SortDirection::Descending,
        _ => SortDirection::Ascending,
    };
    Some(Sorting { column: *column, direction })
}

#[cfg(test)]
mod tests {
    use super::count_text;

    #[test]
    fn a_drag_tells_files_and_folders() {
        assert_eq!(count_text(5, 0), "5 files");
        assert_eq!(count_text(0, 2), "2 folders");
        assert_eq!(count_text(5, 2), "7 files/folders");
        assert_eq!(count_text(1, 1), "2 files/folders");
    }
}

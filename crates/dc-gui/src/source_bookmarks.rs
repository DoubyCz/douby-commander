//! The source bookmarks of the bars above the panels
//! (`dc_core::source_bookmarks`), read from
//! `~/.config/doubycmd/source-bookmarks.toml` (converted from the older
//! `places.toml` once) and read again whenever the file changes: the bars
//! show an edit right after saving it.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use dc_core::source_bookmarks::{BookmarksError, SourceBookmarks};
use gtk::gio;
use gtk::glib;
use gtk::prelude::*;

/// Editors save in several steps (new file, rename): one reading after
/// they are done.
const RELOAD_DELAY: Duration = Duration::from_millis(300);

type Listener = Box<dyn Fn(&Result<SourceBookmarks, BookmarksError>)>;

/// The bookmarks for the whole application, with those who show them.
pub struct BookmarksFile {
    file: PathBuf,
    current: RefCell<Rc<Result<SourceBookmarks, BookmarksError>>>,
    listeners: RefCell<Vec<Listener>>,
    reload_pending: RefCell<bool>,
    monitor: RefCell<Option<gio::FileMonitor>>,
}

impl std::fmt::Debug for BookmarksFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BookmarksFile").field("file", &self.file).finish_non_exhaustive()
    }
}

impl BookmarksFile {
    pub fn new() -> Rc<Self> {
        let dir = glib::user_config_dir().join("doubycmd");
        let file = dir.join("source-bookmarks.toml");
        let bookmarks = Rc::new(Self {
            current: RefCell::new(Rc::new(SourceBookmarks::load_or_convert(&file, &dir.join("places.toml")))),
            file,
            listeners: RefCell::new(Vec::new()),
            reload_pending: RefCell::new(false),
            monitor: RefCell::new(None),
        });
        // A missing file (and directory) is watched too: GIO waits for it.
        let monitor =
            gio::File::for_path(&bookmarks.file).monitor_file(gio::FileMonitorFlags::WATCH_MOVES, None::<&gio::Cancellable>).ok();
        if let Some(monitor) = &monitor {
            let weak = Rc::downgrade(&bookmarks);
            monitor.connect_changed(move |_, _, _, _| {
                if let Some(bookmarks) = weak.upgrade() {
                    bookmarks.schedule_reload();
                }
            });
        }
        *bookmarks.monitor.borrow_mut() = monitor;
        bookmarks
    }

    /// `callback` runs with the bookmarks now and after every change of the file.
    pub fn connect_changed(&self, callback: impl Fn(&Result<SourceBookmarks, BookmarksError>) + 'static) {
        let current = Rc::clone(&self.current.borrow());
        callback(&current);
        self.listeners.borrow_mut().push(Box::new(callback));
    }

    fn schedule_reload(self: &Rc<Self>) {
        if self.reload_pending.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        glib::timeout_add_local_once(RELOAD_DELAY, move || {
            if let Some(bookmarks) = weak.upgrade() {
                bookmarks.reload_pending.replace(false);
                bookmarks.reload();
            }
        });
    }

    fn reload(&self) {
        let loaded = SourceBookmarks::load(&self.file);
        let unchanged = match (&**self.current.borrow(), &loaded) {
            (Ok(old), Ok(new)) => old == new,
            _ => false,
        };
        if unchanged {
            return;
        }
        let current = Rc::new(loaded);
        *self.current.borrow_mut() = Rc::clone(&current);
        for listener in self.listeners.borrow().iter() {
            listener(&current);
        }
    }
}

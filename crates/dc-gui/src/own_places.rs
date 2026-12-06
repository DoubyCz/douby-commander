//! The user's own places of the drive bar (`dc_core::places`), read from
//! `~/.config/doubycmd/places.toml` and read again whenever the file
//! changes: the bars show an edit right after saving it.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use dc_core::places::{Places, PlacesError};
use gtk::gio;
use gtk::glib;
use gtk::prelude::*;

/// Editors save in several steps (new file, rename): one reading after
/// they are done.
const RELOAD_DELAY: Duration = Duration::from_millis(300);

type Listener = Box<dyn Fn(&Result<Places, PlacesError>)>;

/// The places for the whole application, with those who show them.
pub struct OwnPlaces {
    file: PathBuf,
    current: RefCell<Rc<Result<Places, PlacesError>>>,
    listeners: RefCell<Vec<Listener>>,
    reload_pending: RefCell<bool>,
    monitor: RefCell<Option<gio::FileMonitor>>,
}

impl std::fmt::Debug for OwnPlaces {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OwnPlaces").field("file", &self.file).finish_non_exhaustive()
    }
}

impl OwnPlaces {
    pub fn new() -> Rc<Self> {
        let file = glib::user_config_dir().join("doubycmd").join("places.toml");
        let places = Rc::new(Self {
            current: RefCell::new(Rc::new(Places::load(&file))),
            file,
            listeners: RefCell::new(Vec::new()),
            reload_pending: RefCell::new(false),
            monitor: RefCell::new(None),
        });
        // A missing file (and directory) is watched too: GIO waits for it.
        let monitor =
            gio::File::for_path(&places.file).monitor_file(gio::FileMonitorFlags::WATCH_MOVES, None::<&gio::Cancellable>).ok();
        if let Some(monitor) = &monitor {
            let weak = Rc::downgrade(&places);
            monitor.connect_changed(move |_, _, _, _| {
                if let Some(places) = weak.upgrade() {
                    places.schedule_reload();
                }
            });
        }
        *places.monitor.borrow_mut() = monitor;
        places
    }

    /// `callback` runs with the places now and after every change of the file.
    pub fn connect_changed(&self, callback: impl Fn(&Result<Places, PlacesError>) + 'static) {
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
            if let Some(places) = weak.upgrade() {
                places.reload_pending.replace(false);
                places.reload();
            }
        });
    }

    fn reload(&self) {
        let loaded = Places::load(&self.file);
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

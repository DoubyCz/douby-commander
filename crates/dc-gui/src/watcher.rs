//! Changes on disk shown live in the panels: new items appear, gone ones
//! leave, changed ones are listed again and light up, files being written
//! pulse until the writing is over (`gHighlightUpdatedFiles` and the file
//! system watcher of the original).
//!
//! One inotify instance ([`DirWatcher`]) for both panels, its descriptor
//! waited on by the GTK main loop itself: no thread, no polling, the
//! program sleeps until the kernel has something. After each read the
//! descriptor rests for [`REST`]: what happens meanwhile waits in the
//! kernel, which merges repeated identical events. A file written by a
//! copy in thousands of `write` calls wakes the program at most a few times
//! a second, with one "modified" each time, and its row is listed once
//! per wakeup (the original lists it again for every event).

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::os::fd::{AsFd, AsRawFd};
use std::path::Path;
use std::rc::{Rc, Weak};
use std::time::Duration;

use dc_vfs::watch::{Change, DirWatcher, WatchEvent};
use gtk::glib;

use crate::file_row::Glow;
use crate::panel_view::PanelView;

/// How long the descriptor rests after a read. The first change shows at
/// once, later ones at most this much later.
const REST: Duration = Duration::from_millis(200);

pub struct Watcher {
    /// `None` when the kernel refused an instance: no live changes then.
    dirs: Option<RefCell<DirWatcher>>,
    panels: RefCell<Vec<Weak<PanelView>>>,
}

impl Watcher {
    pub fn new() -> Rc<Self> {
        let watcher = Rc::new(Self { dirs: DirWatcher::new().ok().map(RefCell::new), panels: RefCell::default() });
        watcher.listen();
        watcher
    }

    /// `panel` gets all that changed; it picks what is of its directory.
    pub fn add_panel(&self, panel: Weak<PanelView>) {
        self.panels.borrow_mut().push(panel);
    }

    /// Watches `dir` (once more, when it is watched already). `false` when
    /// it cannot be watched; it is shown without live changes then.
    pub fn watch(&self, dir: &Path) -> bool {
        self.dirs.as_ref().is_some_and(|dirs| dirs.borrow_mut().watch(dir).is_ok())
    }

    /// Ends one [`Watcher::watch`] of `dir`.
    pub fn unwatch(&self, dir: &Path) {
        if let Some(dirs) = &self.dirs {
            dirs.borrow_mut().unwatch(dir);
        }
    }

    /// Waits for the descriptor to become readable, in the main loop.
    fn listen(self: &Rc<Self>) {
        let Some(dirs) = &self.dirs else { return };
        let fd = dirs.borrow().as_fd().as_raw_fd();
        let weak = Rc::downgrade(self);
        glib_unix::unix_fd_add_local(fd, glib::IOCondition::IN, move |_, _| {
            let Some(this) = weak.upgrade() else { return glib::ControlFlow::Break };
            this.dispatch();
            let weak = weak.clone();
            glib::timeout_add_local_once(REST, move || {
                if let Some(this) = weak.upgrade() {
                    this.listen();
                }
            });
            glib::ControlFlow::Break
        });
    }

    fn dispatch(&self) {
        let Some(dirs) = &self.dirs else { return };
        let events: Vec<WatchEvent> = dirs.borrow_mut().read();
        if events.is_empty() {
            return;
        }
        // A panel may watch another directory once it has seen the events
        // (it left a deleted one): it watches through `self`, not borrowed now.
        let panels: Vec<Rc<PanelView>> = self.panels.borrow().iter().filter_map(Weak::upgrade).collect();
        for panel in panels {
            panel.apply_changes(&events);
        }
    }
}

/// What a read brought for one directory.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Batch<'a> {
    /// The names touched, in the order they came, each once: to list again.
    pub names: Vec<&'a OsStr>,
    /// How each name ends lit: the last of its changes decides.
    pub glows: HashMap<&'a OsStr, Glow>,
    /// Renamed from, to: the cursor goes along.
    pub renames: Vec<(&'a OsStr, &'a OsStr)>,
    /// The whole directory has to be listed again (or left, when gone).
    pub relist: bool,
}

impl<'a> Batch<'a> {
    /// The part of `events` about `dir`.
    pub fn of(events: &'a [WatchEvent], dir: &Path) -> Self {
        let mut batch = Self::default();
        for event in events {
            match event {
                WatchEvent::Overflow => batch.relist = true,
                WatchEvent::DirGone { dir: gone } => batch.relist |= gone == dir,
                WatchEvent::Entry { dir: changed, name, change } if changed == dir => {
                    let name = batch.touch(name);
                    match change {
                        Change::Disappeared => {
                            batch.glows.remove(name);
                        }
                        Change::Written => {
                            batch.glows.insert(name, Glow::Writing);
                        }
                        Change::WriteClosed => {
                            batch.glows.insert(name, Glow::Changed);
                        }
                        // Not the end of writing: permissions of a file being written.
                        Change::Appeared | Change::Attributes => {
                            batch.glows.entry(name).or_insert(Glow::Changed);
                        }
                    }
                }
                WatchEvent::Renamed { dir: changed, from, to } if changed == dir => {
                    let (from, to) = (batch.touch(from), batch.touch(to));
                    batch.glows.remove(from);
                    batch.glows.insert(to, Glow::Changed);
                    batch.renames.push((from, to));
                }
                WatchEvent::Entry { .. } | WatchEvent::Renamed { .. } => {}
            }
        }
        batch
    }

    fn touch(&mut self, name: &'a OsString) -> &'a OsStr {
        let name = name.as_os_str();
        if !self.names.contains(&name) {
            self.names.push(name);
        }
        name
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn entry(dir: &str, name: &str, change: Change) -> WatchEvent {
        WatchEvent::Entry { dir: PathBuf::from(dir), name: name.into(), change }
    }

    #[test]
    fn picks_its_directory_and_ends_each_name_lit_by_its_last_change() {
        let events = [
            entry("/a", "copy.iso", Change::Appeared),
            entry("/a", "copy.iso", Change::Written),
            entry("/b", "other", Change::Appeared),
            entry("/a", "log", Change::Written),
            entry("/a", "log", Change::Attributes),
            entry("/a", "done", Change::Written),
            entry("/a", "done", Change::WriteClosed),
            entry("/a", "gone", Change::Appeared),
            entry("/a", "gone", Change::Disappeared),
            WatchEvent::Renamed { dir: PathBuf::from("/a"), from: "old".into(), to: "new".into() },
        ];
        let batch = Batch::of(&events, Path::new("/a"));
        let names: Vec<&str> = batch.names.iter().map(|name| name.to_str().unwrap()).collect();
        assert_eq!(names, ["copy.iso", "log", "done", "gone", "old", "new"]);
        let glow = |name: &str| batch.glows.get(OsStr::new(name)).copied();
        assert_eq!(glow("copy.iso"), Some(Glow::Writing));
        assert_eq!(glow("log"), Some(Glow::Writing));
        assert_eq!(glow("done"), Some(Glow::Changed));
        assert_eq!(glow("gone"), None);
        assert_eq!(glow("new"), Some(Glow::Changed));
        assert_eq!(batch.renames, [(OsStr::new("old"), OsStr::new("new"))]);
        assert!(!batch.relist);
    }

    #[test]
    fn relists_when_events_are_lost_or_the_directory_is_gone() {
        assert!(Batch::of(&[WatchEvent::Overflow], Path::new("/a")).relist);
        let gone = [WatchEvent::DirGone { dir: PathBuf::from("/a") }];
        assert!(Batch::of(&gone, Path::new("/a")).relist);
        assert!(!Batch::of(&gone, Path::new("/b")).relist);
    }
}

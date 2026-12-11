//! Watching shown directories for changes.
//!
//! inotify: the kernel queues what happens in a watched directory and
//! makes one file descriptor readable, the program sleeps until then.
//! Nothing is polled. One instance serves the whole program (both panels),
//! a directory shown in both is watched once.
//!
//! The original Double Commander uses inotify too, but reads it in its own
//! thread and hands every single event over to the main thread, where each
//! one is listed again by itself. Here the descriptor is meant to be read
//! in the main loop, in batches: the reader may wait a moment after a read
//! (see `watcher.rs` of the GUI), meanwhile the kernel merges repeated
//! identical events (a file written by thousands of `write` calls stays one
//! queued "modified"), and a batch is cut down to the names it touched.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io;
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use rustix::fs::inotify::{self, CreateFlags, ReadFlags, WatchFlags};

/// What happened to an item of a watched directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// Created, or moved in from elsewhere.
    Appeared,
    /// Deleted, or moved away.
    Disappeared,
    /// Written to (`IN_MODIFY`): it is being written now.
    Written,
    /// Closed after being open for writing (`IN_CLOSE_WRITE`): the writing
    /// is over.
    WriteClosed,
    /// Permissions, owner, times or links changed.
    Attributes,
}

/// One thing that happened, as [`DirWatcher::read`] tells it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchEvent {
    /// `name` in the watched `dir` changed.
    Entry { dir: PathBuf, name: OsString, change: Change },
    /// Renamed within `dir`: both halves of the move came in one read.
    Renamed { dir: PathBuf, from: OsString, to: OsString },
    /// The watched directory itself is gone: deleted, moved away, or its
    /// file system unmounted. It is not watched any more.
    DirGone { dir: PathBuf },
    /// The kernel queue overflowed, events were lost: list everything again.
    Overflow,
}

/// What every watch asks for. `EXCL_UNLINK`: nothing about files that are
/// deleted but still open. `ONLYDIR`: a path that became a file is refused.
const MASK: WatchFlags = WatchFlags::CREATE
    .union(WatchFlags::DELETE)
    .union(WatchFlags::MOVED_FROM)
    .union(WatchFlags::MOVED_TO)
    .union(WatchFlags::MODIFY)
    .union(WatchFlags::ATTRIB)
    .union(WatchFlags::CLOSE_WRITE)
    .union(WatchFlags::DELETE_SELF)
    .union(WatchFlags::MOVE_SELF)
    .union(WatchFlags::EXCL_UNLINK)
    .union(WatchFlags::ONLYDIR);

/// Room for many events per `read`: an event is 16 bytes and its name.
const BUFFER: usize = 64 * 1024;

/// A watched directory: the kernel's watch is of its inode, so one watch
/// may be reached by more paths (a link, a bind mount); each is counted.
#[derive(Debug, Default)]
struct Watch {
    paths: Vec<(PathBuf, usize)>,
}

/// One inotify instance and the directories it watches.
#[derive(Debug)]
pub struct DirWatcher {
    fd: OwnedFd,
    watches: HashMap<i32, Watch>,
    buffer: Vec<MaybeUninit<u8>>,
}

impl DirWatcher {
    /// # Errors
    /// When the kernel refuses another inotify instance (`max_user_instances`).
    pub fn new() -> io::Result<Self> {
        let fd = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK)?;
        Ok(Self { fd, watches: HashMap::new(), buffer: vec![MaybeUninit::uninit(); BUFFER] })
    }

    /// Watches `dir`, once more when it is watched already: every
    /// [`DirWatcher::watch`] needs its [`DirWatcher::unwatch`].
    ///
    /// # Errors
    /// When it cannot be watched: not a directory, no permission to read
    /// it, or the user's limit of watches reached.
    pub fn watch(&mut self, dir: &Path) -> io::Result<()> {
        let wd = inotify::add_watch(&self.fd, dir, MASK)?;
        let watch = self.watches.entry(wd).or_default();
        match watch.paths.iter_mut().find(|(path, _)| path == dir) {
            Some((_, users)) => *users += 1,
            None => watch.paths.push((dir.to_owned(), 1)),
        }
        Ok(())
    }

    /// Stops one [`DirWatcher::watch`] of `dir`; the kernel's watch goes
    /// with the last one.
    pub fn unwatch(&mut self, dir: &Path) {
        let Some((&wd, watch)) =
            self.watches.iter_mut().find(|(_, watch)| watch.paths.iter().any(|(path, _)| path == dir))
        else {
            return;
        };
        if let Some(index) = watch.paths.iter().position(|(path, _)| path == dir) {
            watch.paths[index].1 -= 1;
            if watch.paths[index].1 == 0 {
                watch.paths.remove(index);
            }
        }
        if watch.paths.is_empty() {
            self.watches.remove(&wd);
            // Gone already when the directory was deleted meanwhile.
            let _ = inotify::remove_watch(&self.fd, wd);
        }
    }

    /// Whether `dir` is watched.
    #[must_use]
    pub fn is_watched(&self, dir: &Path) -> bool {
        self.watches.values().any(|watch| watch.paths.iter().any(|(path, _)| path == dir))
    }

    /// All that is queued, without waiting: empty when nothing is.
    pub fn read(&mut self) -> Vec<WatchEvent> {
        let mut events = Vec::new();
        // A move within a directory: the index of the "moved from" event
        // by its cookie, turned into a rename when "moved to" follows.
        let mut moves: HashMap<u32, usize> = HashMap::new();
        let mut gone: Vec<i32> = Vec::new();
        let mut reader = inotify::Reader::new(&self.fd, &mut self.buffer);
        loop {
            let event = match reader.next() {
                Ok(event) => event,
                Err(rustix::io::Errno::INTR) => continue,
                // AGAIN: all read. Anything else cannot happen with a
                // valid descriptor; nothing more to read either way.
                Err(_) => break,
            };
            let flags = event.events();
            if flags.contains(ReadFlags::QUEUE_OVERFLOW) {
                events.push(WatchEvent::Overflow);
                continue;
            }
            let wd = event.wd();
            let Some(watch) = self.watches.get(&wd) else { continue };
            if flags.intersects(ReadFlags::DELETE_SELF | ReadFlags::MOVE_SELF | ReadFlags::UNMOUNT | ReadFlags::IGNORED) {
                // IGNORED follows the others: the kernel dropped the watch.
                if flags.contains(ReadFlags::IGNORED) {
                    gone.push(wd);
                }
                for (dir, _) in &watch.paths {
                    let event = WatchEvent::DirGone { dir: dir.clone() };
                    if !events.contains(&event) {
                        events.push(event);
                    }
                }
                continue;
            }
            let Some(name) = event.file_name() else { continue };
            let name = OsString::from(std::ffi::OsStr::from_bytes(name.to_bytes()));
            let change = if flags.contains(ReadFlags::MOVED_TO) {
                if let Some(from) = moves.remove(&event.cookie())
                    && let Some(WatchEvent::Entry { dir, name: from_name, .. }) = events.get(from).cloned()
                    && watch.paths.iter().any(|(path, _)| *path == dir)
                {
                    events[from] = WatchEvent::Renamed { dir, from: from_name, to: name };
                    continue;
                }
                Change::Appeared
            } else if flags.contains(ReadFlags::CREATE) {
                Change::Appeared
            } else if flags.intersects(ReadFlags::DELETE | ReadFlags::MOVED_FROM) {
                Change::Disappeared
            } else if flags.contains(ReadFlags::MODIFY) {
                Change::Written
            } else if flags.contains(ReadFlags::CLOSE_WRITE) {
                Change::WriteClosed
            } else if flags.contains(ReadFlags::ATTRIB) {
                Change::Attributes
            } else {
                continue;
            };
            if flags.contains(ReadFlags::MOVED_FROM) && watch.paths.len() == 1 {
                moves.insert(event.cookie(), events.len());
            }
            for (dir, _) in &watch.paths {
                events.push(WatchEvent::Entry { dir: dir.clone(), name: name.clone(), change });
            }
        }
        for wd in gone {
            self.watches.remove(&wd);
        }
        events
    }
}

impl AsFd for DirWatcher {
    /// Readable when events are queued: for the main loop to wait on.
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Write;

    use super::*;

    fn entry(dir: &Path, name: &str, change: Change) -> WatchEvent {
        WatchEvent::Entry { dir: dir.to_owned(), name: name.into(), change }
    }

    #[test]
    fn tells_created_written_and_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let mut watcher = DirWatcher::new().unwrap();
        watcher.watch(dir).unwrap();
        assert_eq!(watcher.read(), []);

        let mut file = fs::File::create(dir.join("a.txt")).unwrap();
        file.write_all(b"one").unwrap();
        file.write_all(b"two").unwrap();
        drop(file);
        fs::remove_file(dir.join("a.txt")).unwrap();
        // The kernel merged the two writes, nothing was read in between.
        assert_eq!(
            watcher.read(),
            [
                entry(dir, "a.txt", Change::Appeared),
                entry(dir, "a.txt", Change::Written),
                entry(dir, "a.txt", Change::WriteClosed),
                entry(dir, "a.txt", Change::Disappeared),
            ]
        );
    }

    #[test]
    fn pairs_a_rename_and_tells_moves_out_and_in() {
        let tmp = tempfile::tempdir().unwrap();
        let (dir, other) = (tmp.path().join("dir"), tmp.path().join("other"));
        fs::create_dir(&dir).unwrap();
        fs::create_dir(&other).unwrap();
        fs::write(dir.join("old"), b"").unwrap();
        fs::write(other.join("in"), b"").unwrap();
        let mut watcher = DirWatcher::new().unwrap();
        watcher.watch(&dir).unwrap();

        fs::rename(dir.join("old"), dir.join("new")).unwrap();
        fs::rename(dir.join("new"), other.join("out")).unwrap();
        fs::rename(other.join("in"), dir.join("in")).unwrap();
        assert_eq!(
            watcher.read(),
            [
                WatchEvent::Renamed { dir: dir.clone(), from: "old".into(), to: "new".into() },
                entry(&dir, "new", Change::Disappeared),
                entry(&dir, "in", Change::Appeared),
            ]
        );
    }

    #[test]
    fn tells_attributes() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        fs::write(dir.join("f"), b"").unwrap();
        let mut watcher = DirWatcher::new().unwrap();
        watcher.watch(dir).unwrap();
        let mut permissions = fs::metadata(dir.join("f")).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(dir.join("f"), permissions).unwrap();
        assert_eq!(watcher.read(), [entry(dir, "f", Change::Attributes)]);
    }

    #[test]
    fn tells_the_directory_gone_and_forgets_it() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("dir");
        fs::create_dir(&dir).unwrap();
        let mut watcher = DirWatcher::new().unwrap();
        watcher.watch(&dir).unwrap();
        fs::remove_dir(&dir).unwrap();
        assert_eq!(watcher.read(), [WatchEvent::DirGone { dir: dir.clone() }]);
        assert!(!watcher.is_watched(&dir));
    }

    #[test]
    fn counts_watches_of_one_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let mut watcher = DirWatcher::new().unwrap();
        watcher.watch(dir).unwrap();
        watcher.watch(dir).unwrap();
        watcher.unwatch(dir);
        assert!(watcher.is_watched(dir));
        fs::write(dir.join("f"), b"").unwrap();
        // One watch of the inode: each event once (created, closed).
        assert_eq!(watcher.read().len(), 2);
        watcher.unwatch(dir);
        assert!(!watcher.is_watched(dir));
        fs::write(dir.join("g"), b"").unwrap();
        assert_eq!(watcher.read(), []);
    }

    #[test]
    fn refuses_a_file() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("f"), b"").unwrap();
        let mut watcher = DirWatcher::new().unwrap();
        assert!(watcher.watch(&tmp.path().join("f")).is_err());
    }
}

//! A checksum file in the quick view (`dc_core::checksum`): instead of its
//! text (lines of hexadecimal digits say nothing to the eye), the check of
//! the files it names, at once. Checked: a badge; not matching or
//! unreadable: a big warning.
//!
//! The check reads the files in a worker thread. Another file shown stops
//! it on the spot (no use finishing what nobody sees any more).
//!
//! The page follows how many files it names: one has its verdict in the
//! middle with the hash (the expected one and the one found when they
//! differ), a few have a row each, of many only the ones that do not match
//! are listed and the others counted.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use dc_core::checksum::{self, Entry, Outcome};
use dc_i18n::{fill, gettext, ngettext, plural_count};
use gtk::glib;
use gtk::prelude::*;

/// How often the progress of a check is shown.
const PROGRESS_TICK: Duration = Duration::from_millis(100);

/// Up to this many files each has its row. More: only the ones that do
/// not match get one, the others are counted ("the other 25 files
/// match"). One file has none, the verdict is about it.
const ROW_EACH_UP_TO: usize = 8;

/// The texts of the verdict are never narrower than this many characters,
/// a hash than this many: narrow enough for the page to fit in the
/// narrowest panel (wider, the panels would slide for it). What does not
/// fit is shortened with an ellipsis.
const MIN_CHARS: i32 = 12;
const HASH_MIN_CHARS: i32 = 16;

const CHECKED: &str = "dc-checksum-checked";
const FAILED: &str = "dc-checksum-failed";

/// The marks of the page, as icons of the desktop's own icon theme
/// (Adwaita, Breeze, Mint-Y, the Omarchy one): freedesktop names, each
/// with the names other themes have it under, the first one found wins.
#[derive(Clone, Copy)]
enum Mark {
    Busy,
    Checked,
    Warning,
    Missing,
    Info,
}

impl Mark {
    fn icon(self) -> gtk::gio::ThemedIcon {
        let names: &[&str] = match self {
            Self::Busy => &["content-loading-symbolic", "process-working-symbolic", "view-refresh-symbolic"],
            Self::Checked => &["object-select-symbolic", "emblem-ok-symbolic", "emblem-default-symbolic", "dialog-ok", "emblem-default"],
            Self::Warning => &["dialog-warning-symbolic", "dialog-warning", "emblem-important-symbolic"],
            Self::Missing => &["action-unavailable-symbolic", "dialog-question-symbolic", "emblem-unreadable"],
            Self::Info => &["dialog-information-symbolic", "dialog-information"],
        };
        gtk::gio::ThemedIcon::from_names(names)
    }
}

/// A file named in the checksum file, as far as known.
struct Named {
    entry: Entry,
    /// `None`: not there.
    size: Option<u64>,
    outcome: Option<Outcome>,
    /// `None`: not listed.
    row: Option<FileRow>,
}

impl Named {
    fn failed(&self) -> bool {
        matches!(self.outcome, Some(Outcome::Differs(_) | Outcome::Unreadable(_)))
    }
}

struct FileRow {
    root: gtk::Box,
    icon: gtk::Image,
    state: gtk::Label,
}

pub struct ChecksumView {
    root: gtk::Box,
    /// The verdict: icon, headline, what the file is.
    banner: gtk::Box,
    icon: gtk::Image,
    title: gtk::Label,
    detail: gtk::Label,
    /// One file: its hash, and the one found when they differ.
    hashes: gtk::Grid,
    progress: gtk::ProgressBar,
    list: gtk::Box,
    list_scroll: gtk::ScrolledWindow,
    /// Below the files that do not match, of many: how many others do.
    summary: gtk::Label,
    files: RefCell<Vec<Named>>,
    dir: RefCell<PathBuf>,
    /// Stops the check of what was shown before.
    cancel: RefCell<Arc<AtomicBool>>,
    /// Raised by every new file shown: results for older ones are dropped.
    generation: Cell<u64>,
    this: Weak<Self>,
}

impl ChecksumView {
    pub fn new() -> Rc<Self> {
        let icon = gtk::Image::new();
        icon.add_css_class("dc-checksum-icon");
        // Wrapped onto a few lines, the rest shortened in the middle (a
        // long file name keeps its start and its end): neither a long word
        // nor a narrow panel makes the page wider or higher than it is.
        let wrapped = |lines| {
            gtk::Label::builder()
                .wrap(true)
                .wrap_mode(gtk::pango::WrapMode::WordChar)
                .lines(lines)
                .ellipsize(gtk::pango::EllipsizeMode::Middle)
                .width_chars(MIN_CHARS)
                .justify(gtk::Justification::Center)
                .build()
        };
        let title = wrapped(3);
        title.add_css_class("dc-checksum-title");
        let detail = wrapped(2);
        let banner = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(6).build();
        banner.add_css_class("dc-checksum-banner");
        banner.append(&icon);
        banner.append(&title);
        banner.append(&detail);
        let hashes = gtk::Grid::builder().column_spacing(12).row_spacing(4).halign(gtk::Align::Center).visible(false).build();
        hashes.add_css_class("dc-checksum-hashes");
        let progress = gtk::ProgressBar::builder().visible(false).show_text(true).build();
        let list = gtk::Box::new(gtk::Orientation::Vertical, 4);
        // As high as its rows, scrolled when the page has less: the count
        // of the others right below them.
        let list_scroll = gtk::ScrolledWindow::builder()
            .child(&list)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .visible(false)
            .build();
        let summary = gtk::Label::builder().xalign(0.0).ellipsize(gtk::pango::EllipsizeMode::End).visible(false).build();
        summary.add_css_class("dc-checksum-summary");
        let root = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(12).build();
        root.add_css_class("dc-checksum");
        root.append(&banner);
        root.append(&hashes);
        root.append(&progress);
        root.append(&list_scroll);
        root.append(&summary);

        Rc::new_cyclic(|this| Self {
            root,
            banner,
            icon,
            title,
            detail,
            hashes,
            progress,
            list,
            list_scroll,
            summary,
            files: RefCell::default(),
            dir: RefCell::default(),
            cancel: RefCell::default(),
            generation: Cell::new(0),
            this: this.clone(),
        })
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.root
    }

    /// Nothing shown, a check on its way stopped.
    pub fn clear(&self) {
        self.generation.set(self.generation.get() + 1);
        self.cancel.borrow().store(true, Ordering::Relaxed);
        self.files.borrow_mut().clear();
        while let Some(child) = self.list.first_child() {
            self.list.remove(&child);
        }
        while let Some(child) = self.hashes.first_child() {
            self.hashes.remove(&child);
        }
        for widget in [self.hashes.upcast_ref::<gtk::Widget>(), self.list_scroll.upcast_ref(), self.summary.upcast_ref(), self.progress.upcast_ref()] {
            widget.set_visible(false);
        }
    }

    /// Finds out whether `path` is a checksum file, in a worker thread (a
    /// disk on the network may be slow); `decided` is told its size when
    /// it is, `None` when not, unless another file came meanwhile. A
    /// checksum file is then checked here.
    pub fn show(&self, path: &Path, decided: impl FnOnce(Option<u64>) + 'static) {
        self.clear();
        let generation = self.generation.get();
        let weak = self.this.clone();
        let path = path.to_owned();
        glib::spawn_future_local(async move {
            let read = path.clone();
            let found = gtk::gio::spawn_blocking(move || read_checksum_file(&read)).await.ok().flatten();
            let Some(view) = weak.upgrade() else { return };
            if view.generation.get() != generation {
                return;
            }
            let size = found.as_ref().map(|found| found.size);
            if let Some(found) = found {
                view.present(&path, found.entries, found.sizes);
            }
            decided(size);
        });
    }

    fn present(&self, path: &Path, entries: Vec<Entry>, sizes: Vec<Option<u64>>) {
        *self.dir.borrow_mut() = path.parent().map(Path::to_owned).unwrap_or_default();
        let single = entries.len() == 1;
        // One file: its verdict in the middle; more: at the top, the files below.
        self.root.set_valign(if single { gtk::Align::Center } else { gtk::Align::Fill });
        self.banner.set_halign(if single { gtk::Align::Center } else { gtk::Align::Fill });
        let row_each = (2..=ROW_EACH_UP_TO).contains(&entries.len());
        let files: Vec<Named> = entries
            .into_iter()
            .zip(sizes)
            .map(|(entry, size)| {
                let outcome = size.is_none().then_some(Outcome::Missing);
                let row = row_each.then(|| self.add_row(&entry, outcome.as_ref()));
                Named { entry, size, outcome, row }
            })
            .collect();
        let any_present = files.iter().any(|named| named.size.is_some());
        *self.files.borrow_mut() = files;
        if any_present {
            self.check();
        } else {
            self.show_verdict();
        }
    }

    fn add_row(&self, entry: &Entry, outcome: Option<&Outcome>) -> FileRow {
        let row = file_row(entry);
        show_outcome(&row, entry, outcome);
        self.list.append(&row.root);
        self.list_scroll.set_visible(true);
        row
    }

    /// Checks the files that are there in a worker thread, the progress in
    /// the bar, each result in its row as it comes.
    fn check(&self) {
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel.replace(Arc::clone(&cancel)).store(true, Ordering::Relaxed);
        let todo: Vec<(usize, Entry)> = self
            .files
            .borrow()
            .iter()
            .enumerate()
            .filter(|(_, named)| named.size.is_some())
            .map(|(index, named)| (index, named.entry.clone()))
            .collect();
        let count = todo.len();
        let total: u64 = self.files.borrow().iter().filter_map(|named| named.size).sum();
        let read = Arc::new(AtomicU64::new(0));
        let (sender, results) = mpsc::channel();
        let dir = self.dir.borrow().clone();
        let worker_read = Arc::clone(&read);
        std::thread::spawn(move || {
            let mut before = 0;
            for (index, entry) in todo {
                let outcome = checksum::verify(&dir, &entry, &cancel, |done| worker_read.store(before + done, Ordering::Relaxed));
                // Stopped: another file is shown, nobody waits for this one.
                let Some(outcome) = outcome else { return };
                before = worker_read.load(Ordering::Relaxed);
                if sender.send((index, outcome)).is_err() {
                    return;
                }
            }
        });

        self.set_state(None);
        self.icon.set_from_gicon(&Mark::Busy.icon());
        self.title.set_text(&gettext("Checking the checksum..."));
        self.show_detail();
        self.progress.set_fraction(0.0);
        self.progress.set_text(None);
        self.progress.set_visible(true);
        let generation = self.generation.get();
        let weak = self.this.clone();
        let mut done = 0_usize;
        glib::timeout_add_local(PROGRESS_TICK, move || {
            let Some(view) = weak.upgrade() else { return glib::ControlFlow::Break };
            if view.generation.get() != generation {
                return glib::ControlFlow::Break;
            }
            loop {
                match results.try_recv() {
                    Ok((index, outcome)) => {
                        done += 1;
                        view.record(index, outcome);
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        view.progress.set_visible(false);
                        view.show_verdict();
                        return glib::ControlFlow::Break;
                    }
                }
            }
            #[expect(clippy::cast_precision_loss, reason = "a fraction for the bar")]
            view.progress.set_fraction(if total == 0 { 1.0 } else { read.load(Ordering::Relaxed) as f64 / total as f64 });
            if count > 1 {
                view.progress.set_text(Some(&fill(&gettext("{done} of {count}"), &[("done", &done), ("count", &count)])));
            }
            glib::ControlFlow::Continue
        });
    }

    /// The result for the file at `index`: in its row, or a new row when
    /// it does not match and the files are too many for a row each.
    fn record(&self, index: usize, outcome: Outcome) {
        let mut files = self.files.borrow_mut();
        let many = files.len() > ROW_EACH_UP_TO;
        let Some(named) = files.get_mut(index) else { return };
        named.outcome = Some(outcome);
        match &named.row {
            Some(row) => show_outcome(row, &named.entry, named.outcome.as_ref()),
            None if many && named.failed() => named.row = Some(self.add_row(&named.entry, named.outcome.as_ref())),
            None => {}
        }
    }

    /// What the checksum file is: its hash, of which files, how many of
    /// them are not here.
    fn show_detail(&self) {
        let files = self.files.borrow();
        let algorithm = files.first().map_or("", |named| named.entry.algorithm.name());
        let count = files.len();
        let what = if let [one] = files.as_slice() {
            fill(&gettext("{algorithm} checksum of {file}"), &[("algorithm", &algorithm), ("file", &one.entry.file.display())])
        } else {
            fill(
                &ngettext("{algorithm} checksums of {count} file", "{algorithm} checksums of {count} files", plural_count(count)),
                &[("algorithm", &algorithm), ("count", &count)],
            )
        };
        let missing = files.iter().filter(|named| named.size.is_none()).count();
        let not_here = (missing > 0 && count > 1).then(|| {
            fill(&ngettext("{count} of them is not here", "{count} of them are not here", plural_count(missing)), &[("count", &missing)])
        });
        self.detail.set_text(&[Some(what), not_here].into_iter().flatten().collect::<Vec<_>>().join(" · "));
    }

    /// The verdict once the check is over.
    fn show_verdict(&self) {
        self.show_detail();
        let files = self.files.borrow();
        let failed: Vec<&Named> = files.iter().filter(|named| named.failed()).collect();
        let matching = files.iter().filter(|named| named.outcome == Some(Outcome::Matches)).count();
        if let [one] = files.as_slice() {
            self.show_hashes(one);
        }
        if !failed.is_empty() {
            self.set_state(Some(FAILED));
            self.icon.set_from_gicon(&Mark::Warning.icon());
            // No file name in the headline: shortened in a narrow panel, it
            // would take the verdict with it. The name is below it (one
            // file) or in the list.
            let title = match (files.as_slice(), failed.as_slice()) {
                ([_], [one]) => match &one.outcome {
                    Some(Outcome::Unreadable(_)) => gettext("The file cannot be read!"),
                    _ => gettext("The file does NOT match its checksum!"),
                },
                _ => fill(
                    &ngettext("{count} file does NOT match its checksum!", "{count} files do NOT match their checksums!", plural_count(failed.len())),
                    &[("count", &failed.len())],
                ),
            };
            self.title.set_text(&title);
            // Of many, the ones that match are only counted.
            if files.len() > ROW_EACH_UP_TO && matching > 0 {
                self.summary.set_text(&fill(
                    &ngettext("The other {count} file matches", "The other {count} files match", plural_count(matching)),
                    &[("count", &matching)],
                ));
                self.summary.set_visible(true);
            }
        } else if matching > 0 {
            self.set_state(Some(CHECKED));
            self.icon.set_from_gicon(&Mark::Checked.icon());
            let title = if files.len() == 1 {
                gettext("Checked: the file matches its checksum")
            } else {
                fill(&ngettext("Checked: {count} file matches", "Checked: all {count} files match", plural_count(matching)), &[("count", &matching)])
            };
            self.title.set_text(&title);
        } else {
            // None of them here: nothing to check, nothing wrong either.
            self.set_state(None);
            self.icon.set_from_gicon(&Mark::Info.icon());
            self.title.set_text(&ngettext(
                "The file it is the checksum of is not here",
                "None of the files it has checksums of is here",
                plural_count(files.len()),
            ));
        }
    }

    /// One file: the hash written, and the one found when it differs.
    fn show_hashes(&self, named: &Named) {
        let mut rows = vec![(gettext("Checksum"), named.entry.expected.clone())];
        match &named.outcome {
            Some(Outcome::Differs(actual)) => {
                rows[0].0 = gettext("Expected");
                rows.push((gettext("Found"), actual.clone()));
            }
            Some(Outcome::Unreadable(reason)) => rows.push((gettext("Reason"), reason.clone())),
            _ => {}
        }
        for (row, (caption, hash)) in (0..).zip(rows) {
            let caption = gtk::Label::builder().label(caption).xalign(1.0).build();
            caption.add_css_class("dim-label");
            // Two lines at most (a SHA-512 in a narrow panel), the rest
            // shortened in the middle; whole in the tooltip.
            let hash = gtk::Label::builder()
                .label(&hash)
                .tooltip_text(&hash)
                .xalign(0.0)
                .selectable(true)
                .wrap(true)
                .wrap_mode(gtk::pango::WrapMode::Char)
                .lines(2)
                .ellipsize(gtk::pango::EllipsizeMode::Middle)
                .width_chars(HASH_MIN_CHARS)
                .build();
            hash.add_css_class("monospace");
            self.hashes.attach(&caption, 0, row, 1, 1);
            self.hashes.attach(&hash, 1, row, 1, 1);
        }
        self.hashes.set_visible(true);
    }

    /// Checked, failed or neither (`None`): the look of the verdict.
    fn set_state(&self, state: Option<&str>) {
        for class in [CHECKED, FAILED] {
            self.banner.remove_css_class(class);
        }
        if let Some(class) = state {
            self.banner.add_css_class(class);
        }
    }
}

/// A checksum file as read.
struct ChecksumFile {
    /// Of the checksum file itself.
    size: u64,
    entries: Vec<Entry>,
    /// Of the files named, `None`: not there.
    sizes: Vec<Option<u64>>,
}

/// The checksum file at `path`; `None` when it is no checksum file (one
/// too big for it is not even read).
fn read_checksum_file(path: &Path) -> Option<ChecksumFile> {
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > checksum::MAX_FILE_SIZE {
        return None;
    }
    let text = std::fs::read_to_string(path).ok()?;
    let entries = checksum::parse(path, &text)?;
    let dir = path.parent()?;
    let sizes = entries
        .iter()
        .map(|entry| std::fs::metadata(checksum::file_of(dir, entry)).ok().filter(std::fs::Metadata::is_file).map(|metadata| metadata.len()))
        .collect();
    Some(ChecksumFile { size: metadata.len(), entries, sizes })
}

fn file_row(entry: &Entry) -> FileRow {
    let icon = gtk::Image::new();
    let name = gtk::Label::builder()
        .label(entry.file.display().to_string())
        .xalign(0.0)
        .hexpand(true)
        .ellipsize(gtk::pango::EllipsizeMode::Middle)
        .build();
    // A reason why it cannot be read may be long: shortened, whole in the tooltip.
    let state = gtk::Label::builder().xalign(1.0).ellipsize(gtk::pango::EllipsizeMode::End).build();
    let root = gtk::Box::builder().spacing(8).build();
    root.add_css_class("dc-checksum-row");
    root.append(&icon);
    root.append(&name);
    root.append(&state);
    FileRow { root, icon, state }
}

fn show_outcome(row: &FileRow, entry: &Entry, outcome: Option<&Outcome>) {
    let (icon, text) = match outcome {
        None => (Mark::Busy, String::new()),
        Some(Outcome::Matches) => (Mark::Checked, gettext("matches")),
        Some(Outcome::Differs(_)) => (Mark::Warning, gettext("does NOT match")),
        Some(Outcome::Missing) => (Mark::Missing, gettext("not here")),
        Some(Outcome::Unreadable(reason)) => (Mark::Warning, reason.clone()),
    };
    row.icon.set_from_gicon(&icon.icon());
    row.state.set_text(&text);
    // The hashes, for whoever wants to compare.
    let tooltip = match outcome {
        Some(Outcome::Differs(actual)) => fill(
            &gettext("Expected: {expected}\nFound: {actual}"),
            &[("expected", &entry.expected), ("actual", actual)],
        ),
        Some(Outcome::Unreadable(reason)) => format!("{reason}\n{}", entry.expected),
        _ => entry.expected.clone(),
    };
    row.root.set_tooltip_text(Some(&tooltip));
    row.root.remove_css_class("dc-checksum-bad");
    if matches!(outcome, Some(Outcome::Differs(_) | Outcome::Unreadable(_))) {
        row.root.add_css_class("dc-checksum-bad");
    }
}

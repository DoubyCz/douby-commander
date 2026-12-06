//! Opening a place from the drive bar in a panel: a drive, an own place of
//! `places.toml` or one of its links.
//!
//! Such a place may be a network mount of a computer that is off: the
//! first access then waits in the kernel (an automount, a soft CIFS mount)
//! for many seconds and cannot be interrupted. So it is tried in a thread
//! of its own first, with a loader over the panel saying more the longer it
//! takes; after [`GIVE_UP`] the user is told it is not available (in their
//! own words of `places.toml` when given) and the thread is left to finish
//! in the background, its answer thrown away. The panel lists the directory
//! only once it answered without an error: a failed answer is not tried
//! again in the main thread (a dying network mount answers the next access
//! as slowly). Failures show on the same card over the panel, not in a
//! dialog in the middle of the window: they belong to the panel.

use std::cell::{Cell, RefCell};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use dc_core::places::Target;
use dc_i18n::{fill, gettext};
use gtk::prelude::*;
use gtk::{gio, glib};

use crate::commander::Commander;

/// The loader shows only after this: a quick answer must not flash it.
const SHOW_LOADER: Duration = Duration::from_millis(300);
/// "It is taking longer than usual…".
const SLOW: Duration = Duration::from_secs(3);
/// "Still trying, the location seems to be inactive…".
const INACTIVE: Duration = Duration::from_secs(5);
/// Not available, the panel stays where it was.
const GIVE_UP: Duration = Duration::from_secs(10);
const TICK: Duration = Duration::from_millis(100);

/// Where an own place or link leads, and the user's words for when it
/// cannot be opened.
#[derive(Debug, Clone)]
pub struct Link {
    pub target: Target,
    pub unavailable: Option<Rc<str>>,
}

/// Opens places in the panel of one side, with a card over its files: the
/// loader while waiting, the failure after.
#[derive(Debug)]
pub struct Opener {
    commander: Weak<Commander>,
    side: usize,
    card: gtk::Box,
    spinner: gtk::Spinner,
    warning: gtk::Image,
    message: gtk::Label,
    detail: gtk::Label,
    close: gtk::Button,
    retry: gtk::Button,
    /// The link opened last, for trying it again.
    last: RefCell<Option<Link>>,
    /// The latest opening; an older one still waiting gives way to it.
    generation: Cell<u64>,
    /// The panel's directory when a failure was shown: going elsewhere
    /// takes the failure away.
    failed_in: RefCell<Option<PathBuf>>,
}

impl Opener {
    /// The opener of the panel of `side`, its loader laid over `files`;
    /// the returned overlay goes in the place of `files`.
    pub fn new(commander: &Rc<Commander>, side: usize, files: &impl IsA<gtk::Widget>) -> (Rc<Self>, gtk::Overlay) {
        let spinner = gtk::Spinner::new();
        let warning = gtk::Image::builder().icon_name("dialog-warning-symbolic").pixel_size(32).build();
        warning.add_css_class("dc-card-warning");
        let label = || gtk::Label::builder().wrap(true).justify(gtk::Justification::Center).max_width_chars(44).build();
        let (message, detail) = (label(), label());
        message.add_css_class("dc-card-message");
        detail.add_css_class("dim-label");
        let button = |label: String| gtk::Button::builder().label(label).use_underline(true).focusable(false).build();
        let retry = button(dc_i18n::pgettext("button", "_Try Again"));
        retry.add_css_class("suggested-action");
        let close = button(dc_i18n::pgettext("button", "_Close"));
        let buttons = gtk::Box::builder().spacing(8).halign(gtk::Align::Center).build();
        buttons.append(&retry);
        buttons.append(&close);
        let card = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .margin_start(12)
            .margin_end(12)
            .visible(false)
            .build();
        card.add_css_class("dc-card");
        for widget in [spinner.upcast_ref::<gtk::Widget>(), warning.upcast_ref(), message.upcast_ref(), detail.upcast_ref(), buttons.upcast_ref()] {
            card.append(widget);
        }
        let overlay = gtk::Overlay::builder().child(files).build();
        overlay.add_overlay(&card);
        let opener = Rc::new(Self {
            commander: Rc::downgrade(commander),
            side,
            card,
            spinner,
            warning,
            message,
            detail,
            close,
            retry,
            last: RefCell::new(None),
            generation: Cell::new(0),
            failed_in: RefCell::new(None),
        });
        let weak = Rc::downgrade(&opener);
        opener.close.connect_clicked(move |_| {
            if let Some(opener) = weak.upgrade() {
                opener.hide_card();
            }
        });
        let weak = Rc::downgrade(&opener);
        opener.retry.connect_clicked(move |_| {
            let Some(opener) = weak.upgrade() else { return };
            let last = opener.last.borrow().clone();
            if let Some(link) = last {
                opener.open_link(&link);
            }
        });
        (opener, overlay)
    }

    /// Shows a drive (`unavailable` none) or where an own link leads; a URI
    /// is mounted first (GIO and gvfs, asking for a password in a window
    /// when needed) and shown through the local path gvfs gives it.
    pub fn open_link(self: &Rc<Self>, link: &Link) {
        self.last.replace(Some(link.clone()));
        let unavailable = link.unavailable.clone();
        let uri = match &link.target {
            Target::Local(path) => return self.open_dir(path.clone(), unavailable),
            Target::Uri(uri) => uri.clone(),
        };
        let Some(commander) = self.commander.upgrade() else { return };
        self.hide_card();
        let window = commander.panels()[self.side].window();
        let file = gio::File::for_uri(&uri);
        let operation = gtk::MountOperation::new(window.as_ref());
        let message = fill(&gettext("Cannot open {place}"), &[("place", &uri)]);
        let no_path = gettext("The system gives it no local path; it needs gvfs and its gvfsd-fuse.");
        let (opener, mounted) = (Rc::downgrade(self), file.clone());
        file.mount_enclosing_volume(gio::MountMountFlags::NONE, Some(&operation), None::<&gio::Cancellable>, move |result| {
            let detail = match result {
                Err(error) if !error.matches(gio::IOErrorEnum::AlreadyMounted) => error.message().to_owned(),
                _ => match (opener.upgrade(), mounted.path()) {
                    (Some(opener), Some(path)) => return opener.open_dir(path, unavailable),
                    (None, _) => return,
                    (Some(_), None) => no_path,
                },
            };
            if let Some(opener) = opener.upgrade() {
                match unavailable {
                    Some(words) => opener.show_failure(&words, &format!("{message}\n{detail}")),
                    None => opener.show_failure(&message, &detail),
                }
            }
        });
    }

    /// Shows `path` once it answers (see the module); when it cannot be
    /// listed, the user's words (if any) above the error.
    fn open_dir(self: &Rc<Self>, path: PathBuf, unavailable: Option<Rc<str>>) {
        let Some(commander) = self.commander.upgrade() else { return };
        commander.set_active(self.side);
        commander.panels()[self.side].focus();
        let generation = self.generation.get() + 1;
        self.generation.set(generation);
        self.hide_card();

        let (sender, answer) = mpsc::channel();
        let probe = path.clone();
        let spawned = std::thread::Builder::new().name("dc-open".into()).spawn(move || {
            // Opening the directory is what mounts it (or waits for it).
            let _ = sender.send(fs::read_dir(&probe).map(drop));
        });
        if spawned.is_err() {
            self.list(&path, unavailable.as_deref());
            return;
        }
        let path_shown = path.display().to_string();
        let (opener, started) = (Rc::downgrade(self), Instant::now());
        glib::timeout_add_local(TICK, move || {
            let Some(opener) = opener.upgrade() else { return glib::ControlFlow::Break };
            if opener.generation.get() != generation {
                // A newer opening took over the loader.
                return glib::ControlFlow::Break;
            }
            match answer.try_recv() {
                Err(mpsc::TryRecvError::Empty) => {}
                Ok(Ok(())) | Err(mpsc::TryRecvError::Disconnected) => {
                    opener.hide_card();
                    opener.list(&path, unavailable.as_deref());
                    return glib::ControlFlow::Break;
                }
                Ok(Err(error)) => {
                    let message = fill(&gettext("Cannot open {place}"), &[("place", &path_shown)]);
                    match unavailable.as_deref() {
                        Some(words) => opener.show_failure(words, &format!("{message}\n{error}")),
                        None => opener.show_failure(&message, &error.to_string()),
                    }
                    return glib::ControlFlow::Break;
                }
            }
            let waited = started.elapsed();
            if waited >= GIVE_UP {
                let detail = fill(&gettext("{path} did not answer in time."), &[("path", &path_shown)]);
                let message =
                    unavailable.as_deref().map_or_else(|| gettext("The location is not available at the moment."), str::to_owned);
                opener.show_failure(&message, &detail);
                return glib::ControlFlow::Break;
            }
            opener.show_loader(&path, waited);
            glib::ControlFlow::Continue
        });
    }

    /// Lists `path` in the panel, which answered (or failed) by now.
    fn list(&self, path: &Path, unavailable: Option<&str>) {
        let Some(commander) = self.commander.upgrade() else { return };
        let panel = &commander.panels()[self.side];
        if let Err(err) = panel.try_change_dir(path.to_owned(), None) {
            match unavailable {
                Some(words) => self.show_failure(words, &format!("{err}\n{}", err.reason())),
                None => self.show_failure(&err.to_string(), &err.reason()),
            }
        }
        panel.focus();
    }

    /// The failure on the card over the panel, until closed, the next
    /// opening or the panel going elsewhere.
    fn show_failure(&self, message: &str, detail: &str) {
        self.spinner.stop();
        self.spinner.set_visible(false);
        self.warning.set_visible(true);
        self.message.set_text(message);
        self.detail.set_text(detail);
        self.detail.set_visible(!detail.is_empty());
        self.close.set_visible(true);
        self.retry.set_visible(self.last.borrow().is_some());
        self.card.set_visible(true);
        let shown = self.commander.upgrade().map(|commander| commander.panels()[self.side].path());
        *self.failed_in.borrow_mut() = shown;
    }

    /// The panel shows `path` now: a failure shown in another directory goes.
    pub fn panel_moved(&self, path: &Path) {
        let failed_in = self.failed_in.borrow().clone();
        if failed_in.is_some_and(|dir| dir != path) {
            self.hide_card();
        }
    }

    /// The loader for an opening waiting `waited` so far, saying more the
    /// longer it takes.
    fn show_loader(&self, path: &Path, waited: Duration) {
        if waited < SHOW_LOADER {
            return;
        }
        let text = if waited >= INACTIVE {
            gettext("Still trying, the location seems to be inactive…")
        } else if waited >= SLOW {
            gettext("It is taking longer than usual…")
        } else {
            fill(&gettext("Opening {path}…"), &[("path", &path.display())])
        };
        if self.message.text() != text {
            self.message.set_text(&text);
        }
        if !self.card.is_visible() {
            self.warning.set_visible(false);
            self.detail.set_visible(false);
            self.close.set_visible(false);
            self.retry.set_visible(false);
            self.spinner.set_visible(true);
            self.spinner.start();
            self.card.set_visible(true);
        }
    }

    fn hide_card(&self) {
        self.spinner.stop();
        self.card.set_visible(false);
        self.failed_in.replace(None);
    }
}

//! Opening a source from the bar above a panel in it: a drive or a source
//! bookmark (`source-bookmarks.toml`) at any depth.
//!
//! Such a place may be a network mount of a computer that is off: the
//! first access then waits in the kernel (an automount, a soft CIFS mount)
//! for many seconds and cannot be interrupted. So it is tried in a thread
//! of its own first, with a loader over the panel saying more the longer it
//! takes. A source may well take its time (a disk spinning up, a mount made
//! by the first access), so there is no time limit: the user sees something
//! goes on and may cancel (Jirka 24. 12. 2026), the thread then left to
//! finish in the background, its answer thrown away. An error of the system
//! says it is not available (in the user's own words of the bookmark when
//! given), with Try Again. The panel lists the directory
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

use dc_core::addons::Feature;
use dc_core::startup;
use dc_core::source_bookmarks::{Target, Vault};
use dc_vfs::gocryptfs::UnlockError;
use dc_i18n::{fill, gettext};
use gtk::prelude::*;
use gtk::{gio, glib};

use crate::commander::Commander;
use crate::dialogs;

/// The loader shows only after this: a quick answer must not flash it.
const SHOW_LOADER: Duration = Duration::from_millis(300);
/// "It is taking longer than usual…".
const SLOW: Duration = Duration::from_secs(3);
/// "Still trying, the location seems to be inactive…".
const INACTIVE: Duration = Duration::from_secs(5);
/// An encrypted folder: unlocking has time limits of its own (the network
/// below it, the program), this only in case a thread hangs past them.
const GIVE_UP_UNLOCKING: Duration = Duration::from_secs(45);
const TICK: Duration = Duration::from_millis(100);
/// At start: a saved directory answering within this is shown at once,
/// without home and the loader first.
const QUICK_ANSWER: Duration = Duration::from_millis(200);

/// Where a source bookmark (or a drive) leads, and the user's words for
/// when it cannot be opened.
#[derive(Debug, Clone)]
pub struct Link {
    pub target: Target,
    pub unavailable: Option<Rc<str>>,
    /// The bookmark's name, for asking about it (a password).
    pub name: Option<Rc<str>>,
}

/// Opens sources in the panel of one side, with a card over its files: the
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
    /// Gives up the opening waited for.
    cancel: gtk::Button,
    /// Cancelling goes home: restoring at start (see [`Self::restore`]).
    cancel_home: Cell<bool>,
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
        let cancel = button(dc_i18n::pgettext("button", "_Cancel"));
        cancel.set_visible(false);
        let buttons = gtk::Box::builder().spacing(8).halign(gtk::Align::Center).build();
        buttons.append(&retry);
        buttons.append(&close);
        buttons.append(&cancel);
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
            cancel,
            cancel_home: Cell::new(false),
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
        opener.cancel.connect_clicked(move |_| {
            let Some(opener) = weak.upgrade() else { return };
            // The waiting opening gives way, its thread finishes unheard.
            // The panel stays where it was; restoring at start goes home
            // (it is there already then).
            opener.generation.set(opener.generation.get() + 1);
            opener.hide_card();
            if opener.cancel_home.get()
                && let Some(commander) = opener.commander.upgrade()
            {
                let panel = &commander.panels()[opener.side];
                let home = glib::home_dir();
                if panel.path() != home {
                    panel.change_dir(home);
                }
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
            Target::Gocryptfs(vault) => return self.unlock(vault.clone(), link.name.clone(), unavailable, None),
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

    /// Unlocks an encrypted folder in a thread, the loader over the panel,
    /// then shows it; asks for the password when there is no keyfile (again
    /// after a wrong one).
    fn unlock(self: &Rc<Self>, vault: Vault, name: Option<Rc<str>>, unavailable: Option<Rc<str>>, password: Option<String>) {
        let Some(commander) = self.commander.upgrade() else { return };
        commander.set_active(self.side);
        commander.panels()[self.side].focus();
        let generation = self.generation.get() + 1;
        self.generation.set(generation);
        self.hide_card();

        let (sender, answer) = mpsc::channel();
        let worker = vault.clone();
        let spawned = std::thread::Builder::new().name("dc-unlock".into()).spawn(move || {
            let _ = sender.send(worker.unlock(password.as_deref()));
        });
        let shown = vault.mountpoint.display().to_string();
        if let Err(error) = spawned {
            self.show_failure(&fill(&gettext("Cannot open {place}"), &[("place", &shown)]), &error.to_string());
            return;
        }
        let first = fill(&gettext("Unlocking {path}…"), &[("path", &shown)]);
        let (opener, started) = (Rc::downgrade(self), Instant::now());
        glib::timeout_add_local(TICK, move || {
            let Some(opener) = opener.upgrade() else { return glib::ControlFlow::Break };
            if opener.generation.get() != generation {
                return glib::ControlFlow::Break;
            }
            match answer.try_recv() {
                Err(mpsc::TryRecvError::Empty) => {}
                Ok(Ok(path)) => {
                    opener.open_dir(path, unavailable.clone());
                    return glib::ControlFlow::Break;
                }
                Ok(Err(error)) => {
                    opener.unlock_failed(&vault, name.clone(), unavailable.clone(), error);
                    return glib::ControlFlow::Break;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    opener.unlock_failed(&vault, name.clone(), unavailable.clone(), UnlockError::Failed(String::new()));
                    return glib::ControlFlow::Break;
                }
            }
            let waited = started.elapsed();
            if waited >= GIVE_UP_UNLOCKING {
                let detail = fill(&gettext("{path} did not answer in time."), &[("path", &shown)]);
                opener.unlock_failed(&vault, name.clone(), unavailable.clone(), UnlockError::Unavailable(detail));
                return glib::ControlFlow::Break;
            }
            opener.show_loader(&first, waited);
            glib::ControlFlow::Continue
        });
    }

    /// Why `vault` did not unlock, said on the card; a missing or wrong
    /// password asks (again), a missing program is offered on the strip.
    fn unlock_failed(self: &Rc<Self>, vault: &Vault, name: Option<Rc<str>>, unavailable: Option<Rc<str>>, error: UnlockError) {
        let shown = vault.mountpoint.display().to_string();
        let cannot = fill(&gettext("Cannot open {place}"), &[("place", &shown)]);
        let fail = |detail: &str| match unavailable.as_deref() {
            Some(words) => self.show_failure(words, &format!("{cannot}\n{detail}")),
            None => self.show_failure(&cannot, detail),
        };
        match error {
            UnlockError::NeedsPassword => self.ask_password(vault, name, unavailable, None),
            UnlockError::WrongPassword => match &vault.keyfile {
                Some(keyfile) => {
                    fail(&fill(&gettext("The password in {path} is wrong."), &[("path", &keyfile.display())]));
                }
                None => self.ask_password(vault, name, unavailable, Some(&gettext("Wrong password, try again."))),
            },
            UnlockError::Missing(_) => {
                if let Some(commander) = self.commander.upgrade() {
                    let feature = Feature::EncryptedFolders;
                    commander.strip().request(&feature.title(), &feature.add_ons());
                }
                self.show_failure(
                    &gettext("gocryptfs is not installed."),
                    &gettext("Install it from the strip at the bottom of the window."),
                );
            }
            UnlockError::Unavailable(detail) => {
                let message =
                    unavailable.as_deref().map_or_else(|| gettext("The location is not available at the moment."), str::to_owned);
                self.show_failure(&message, &detail);
            }
            UnlockError::Failed(detail) => fail(&detail),
        }
    }

    /// The password window for `vault`; cancelling leaves the panel as it was.
    fn ask_password(self: &Rc<Self>, vault: &Vault, name: Option<Rc<str>>, unavailable: Option<Rc<str>>, error: Option<&str>) {
        self.hide_card();
        let Some(commander) = self.commander.upgrade() else { return };
        let window = commander.panels()[self.side].window();
        let folder = name.as_deref().map_or_else(|| vault.cipher_dir.display().to_string(), str::to_owned);
        let message = fill(&gettext("Password of the encrypted folder {name}:"), &[("name", &folder)]);
        let (opener, vault) = (Rc::downgrade(self), vault.clone());
        dialogs::ask_password(window.as_ref(), &gettext("Encrypted folder"), &message, error, move |password| {
            if let (Some(opener), Some(password)) = (opener.upgrade(), password) {
                opener.unlock(vault, name, unavailable, Some(password));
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
        let first = fill(&gettext("Opening {path}…"), &[("path", &path_shown)]);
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
            opener.show_loader(&first, started.elapsed());
            glib::ControlFlow::Continue
        });
    }

    /// The saved directory `path` of the panel (or one of the command
    /// line), at start. A source may take its time: a disk spinning up, a
    /// mount made by the first access (`mount`, an automount or network
    /// share, is opened first, once), a computer waking up. So a thread
    /// touches everything showing `path` needs; an answer within
    /// [`QUICK_ANSWER`] shows it at once, else the window shows meanwhile
    /// with the panel at home and a loader over it, with no time limit:
    /// the user sees something goes on and may cancel (the panel stays
    /// at home). Once it answers, `ready` shows `path` as usual (fast
    /// then); an error of the system shows with `unavailable`, the user's
    /// words, and Try Again. Moved elsewhere meanwhile, the panel stays
    /// where the user went.
    pub fn restore(self: &Rc<Self>, path: &Path, mount: Option<PathBuf>, unavailable: Option<Rc<str>>, ready: impl FnOnce() + 'static) {
        let Some(commander) = self.commander.upgrade() else { return };
        let generation = self.generation.get() + 1;
        self.generation.set(generation);
        self.hide_card();
        self.last.replace(Some(Link { target: Target::Local(path.to_owned()), unavailable: unavailable.clone(), name: None }));

        let (sender, answer) = mpsc::channel();
        let probe = path.to_owned();
        let spawned = std::thread::Builder::new().name("dc-restore".into()).spawn(move || {
            // One try at the mount: opening its root is what mounts it (or
            // waits for it), nothing below is touched when that fails.
            // Then what showing `path` touches, here and not in the main
            // thread: a share may answer at its root (FUSE keeps it) and
            // hang deeper.
            let mounted = mount.map_or(Ok(()), |mount| fs::read_dir(mount).map(drop));
            let reached = mounted.map(|()| {
                let (dir, _) = startup::place(&probe);
                let _ = fs::read_dir(dir).map(Iterator::count);
            });
            let _ = sender.send(reached);
        });
        if spawned.is_err() {
            ready();
            return;
        }
        let path_shown = path.display().to_string();
        let failed = move |opener: &Self, detail: String| {
            let message = unavailable.as_deref().map_or_else(|| gettext("The location is not available at the moment."), str::to_owned);
            let cannot = fill(&gettext("Cannot open {place}"), &[("place", &path_shown)]);
            opener.show_failure(&message, &format!("{cannot}\n{detail}"));
        };
        // A disk at hand answers at once: shown so, the window not waiting
        // for more than a moment.
        match answer.recv_timeout(QUICK_ANSWER) {
            Ok(Ok(())) | Err(mpsc::RecvTimeoutError::Disconnected) => return ready(),
            Ok(Err(error)) => return failed(self, error.to_string()),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        let path_shown = path.display().to_string();
        let started_in = commander.panels()[self.side].path();
        let (opener, started, mut ready) = (Rc::downgrade(self), Instant::now(), Some(ready));
        glib::timeout_add_local(TICK, move || {
            let Some(opener) = opener.upgrade() else { return glib::ControlFlow::Break };
            let Some(commander) = opener.commander.upgrade() else { return glib::ControlFlow::Break };
            if opener.generation.get() != generation {
                // Cancelled, or a newer opening took over the card.
                return glib::ControlFlow::Break;
            }
            if commander.panels()[opener.side].path() != started_in {
                opener.hide_card();
                return glib::ControlFlow::Break;
            }
            match answer.try_recv() {
                Err(mpsc::TryRecvError::Empty) => {}
                Ok(Ok(())) | Err(mpsc::TryRecvError::Disconnected) => {
                    opener.hide_card();
                    if let Some(ready) = ready.take() {
                        ready();
                    }
                    return glib::ControlFlow::Break;
                }
                Ok(Err(error)) => {
                    failed(&opener, error.to_string());
                    return glib::ControlFlow::Break;
                }
            }
            opener.show_restoring(&path_shown, started.elapsed());
            glib::ControlFlow::Continue
        });
    }

    /// The loader of [`Self::restore`]: what is tried and Cancel, saying
    /// more the longer it takes.
    fn show_restoring(&self, path_shown: &str, waited: Duration) {
        if waited < SHOW_LOADER {
            return;
        }
        let detail = if waited >= INACTIVE {
            format!("{path_shown}\n{}", gettext("Still trying, the location seems to be inactive…"))
        } else if waited >= SLOW {
            format!("{path_shown}\n{}", gettext("It is taking longer than usual…"))
        } else {
            path_shown.to_owned()
        };
        if self.detail.text() != detail {
            self.detail.set_text(&detail);
        }
        if !self.card.is_visible() {
            self.message.set_text(&gettext("Trying to connect to the last folders…"));
            self.warning.set_visible(false);
            self.detail.set_visible(true);
            self.close.set_visible(false);
            self.retry.set_visible(false);
            self.cancel.set_visible(true);
            self.cancel_home.set(true);
            self.spinner.set_visible(true);
            self.spinner.start();
            self.card.set_visible(true);
        }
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
        self.cancel.set_visible(false);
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

    /// The loader for an opening waiting `waited` so far, `first` at the
    /// start, saying more the longer it takes.
    fn show_loader(&self, first: &str, waited: Duration) {
        if waited < SHOW_LOADER {
            return;
        }
        let text = if waited >= INACTIVE {
            gettext("Still trying, the location seems to be inactive…")
        } else if waited >= SLOW {
            gettext("It is taking longer than usual…")
        } else {
            first.to_owned()
        };
        if self.message.text() != text {
            self.message.set_text(&text);
        }
        if !self.card.is_visible() {
            self.warning.set_visible(false);
            self.detail.set_visible(false);
            self.close.set_visible(false);
            self.retry.set_visible(false);
            self.cancel.set_visible(true);
            self.cancel_home.set(false);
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

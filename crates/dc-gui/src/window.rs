//! Main window, laid out as the original's.

use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use dc_core::keymap::Keymap;
use dc_core::startup::Startup;
use dc_i18n::{fill, gettext};
use dc_vfs::mounts;
use gtk::glib;
use gtk::prelude::*;

use crate::addons::AddonsUi;
use crate::commander::Commander;
use crate::operations::OperationsUi;
use crate::source_bookmarks::BookmarksFile;
use crate::panel_view::PanelView;
use crate::settings::Settings;
use crate::splitter::Splitter;
use crate::watcher::Watcher;
use crate::{dialogs, function_bar, menu, panel_column, texts, toolbar};

/// The options that shape the panels: icons, hidden files (as left last
/// time).
fn apply_settings(commander: &Commander) {
    for panel in commander.panels() {
        panel.set_icon_style(commander.settings().icons);
        if commander.settings().show_hidden {
            panel.set_show_hidden(true);
        }
    }
}

/// The main window, its panels where `startup` (the command line) says,
/// else at home. The window owns the commander; the caller gets a weak
/// reference, for a later command line.
pub fn build(app: &gtk::Application, startup: &Startup<PathBuf>) -> Weak<Commander> {
    let start_dir = glib::home_dir();
    let operations = OperationsUi::new();
    let addons = AddonsUi::new();
    let strip = addons.strip();
    let (settings, settings_error) = Settings::load();
    let commander = Rc::new(Commander::new(
        panels(start_dir),
        Keymap::with_defaults(),
        settings,
        Rc::clone(&operations),
        Rc::clone(&addons),
        Rc::clone(&strip),
    ));
    let weak = Rc::downgrade(&commander);
    addons.connect_installed(move || {
        if let Some(commander) = weak.upgrade() {
            commander.addons_installed();
        }
    });
    apply_settings(&commander);
    follow_operations(&commander, &operations);

    let drives = mounts::mount_points();
    let bookmarks = BookmarksFile::new();
    let columns = [panel_column::build(&commander, 0, &drives, &bookmarks), panel_column::build(&commander, 1, &drives, &bookmarks)];
    // Each column in a stack: the quick view (F3) shows in the place of a
    // whole column without disturbing it.
    let covers = columns.map(|column| {
        let cover = gtk::Stack::new();
        cover.add_named(&column, Some("files"));
        cover
    });
    let splitter = Splitter::new(&covers[0], &covers[1]);
    if let Some(saved) = commander.settings().window.splitter {
        splitter.set_hundredths(saved);
    }
    commander.set_splitter(Rc::clone(&splitter));
    // The click bringing a panel into view is no drag of its rows.
    for panel in commander.panels() {
        let sliding = Rc::downgrade(&splitter);
        panel.set_drag_allowed(move || sliding.upgrade().is_none_or(|splitter| !splitter.slid_lately()));
    }
    commander.set_covers(covers);
    connect_panels(&commander);

    let window = gtk::ApplicationWindow::builder()
        .application(app)
        .title(texts::APP_NAME)
        .default_width(1200)
        .default_height(750)
        .build();
    keep_between_runs(&window, &commander);

    // Layout of the original from top to bottom: menu, toolbar, panels (each
    // with drive bar, header and tabs), operations row, function keys.
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.append(&menu::build(&window, &commander));
    content.append(&toolbar::build(&commander));
    content.append(splitter.widget());
    content.append(operations.row());
    // Add-ons the panels would like, and installations, above the function keys.
    content.append(strip.widget());
    let function_bar = function_bar::build(&commander);
    content.append(function_bar.widget());
    commander.set_function_bar(Rc::clone(&function_bar));
    window.set_child(Some(&content));
    // The window keeps the bookmarks (and their file monitor) alive.
    window.connect_destroy(move |_| drop(Rc::clone(&bookmarks)));

    // Back from a dialog, the progress window or a question of an
    // operation: the keyboard goes to the active panel again, unless it
    // is in a panel already or in a text field (quick search, path).
    let returned = Rc::downgrade(&commander);
    window.connect_is_active_notify(move |window| {
        let Some(commander) = returned.upgrade() else { return };
        if !window.is_active() || commander.panels().iter().any(|panel| panel.has_focus()) {
            return;
        }
        let in_text = gtk::prelude::GtkWindowExt::focus(window).is_some_and(|widget| widget.is::<gtk::Text>());
        if !in_text {
            commander.active().focus();
        }
    });

    window.present();
    if let Some(err) = settings_error {
        let message = fill(&gettext("Cannot read the settings, the defaults are used: {path}"), &[("path", &err.path.display())]);
        dialogs::show_error(Some(window.upcast_ref()), &message, &err.reason);
    }
    if commander.settings().startup_wave {
        function_bar.play_wave();
    }
    commander.set_active(0);
    // Where the panels were saved, unless the command line says otherwise.
    commander.apply_startup(&startup.clone().over_saved(commander.settings().panels.clone()));
    // At home the panels the command line did not send elsewhere: listed
    // once the window is on its way, with the hidden files as set.
    for panel in commander.panels() {
        panel.list_unlisted();
    }
    // Only once the window is laid out: scrolling to the cursor earlier
    // leaves the list scrolled somewhere in the middle.
    let first_focus = Rc::clone(&commander);
    glib::idle_add_local_once(move || first_focus.active().focus());

    // Keys are caught before the list views see them, so commands win over
    // the default list behaviour. The window owns the commander through this
    // handler, everything else holds only weak references to it.
    let built = Rc::downgrade(&commander);
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let released = Rc::downgrade(&commander);
    keys.connect_key_released(move |_, key, _, _| {
        if let Some(commander) = released.upgrade() {
            commander.handle_key_released(key);
        }
    });
    keys.connect_key_pressed(move |_, key, _, state| commander.handle_key(key, state));
    window.add_controller(keys);
    built
}

/// Both panels at `dir`, sharing what they browse and what tells them
/// changes on disk.
fn panels(dir: PathBuf) -> [Rc<PanelView>; 2] {
    let source = Arc::new(dc_vfs::Vfs::default());
    let watcher = Watcher::new();
    [PanelView::new(dir.clone(), Arc::clone(&source), Rc::clone(&watcher)), PanelView::new(dir, source, watcher)]
}

/// A panel the keyboard goes into becomes the active one; a path typed
/// above it is gone to.
fn connect_panels(commander: &Rc<Commander>) {
    for (index, panel) in commander.panels().iter().enumerate() {
        let weak = Rc::downgrade(commander);
        panel.connect_focus_enter(move || {
            if let Some(commander) = weak.upgrade() {
                commander.set_active(index);
            }
        });
        let weak = Rc::downgrade(commander);
        panel.connect_path_entered(move |text, by_button| {
            if let Some(commander) = weak.upgrade() {
                commander.enter_path(index, &text, by_button);
            }
        });
        // A double click does what Enter does.
        let weak = Rc::downgrade(commander);
        panel.connect_activated(move || {
            if let Some(commander) = weak.upgrade() {
                commander.execute_on(index, dc_core::command::Command::Open);
            }
        });
    }
}

/// The window as saved ("Save Position"), and the panels and the window
/// saved when it closes, as the original does by default (the file says
/// when not). Whether it is maximized the desktop decides: Plasma and
/// GNOME do it, Omarchy ignores the request and tiles the window as any
/// other.
fn keep_between_runs(window: &gtk::ApplicationWindow, commander: &Rc<Commander>) {
    let saved = commander.settings().window;
    if let Some((width, height)) = saved.size {
        window.set_default_size(width, height);
    }
    if saved.maximized {
        window.maximize();
    }
    let closing = Rc::downgrade(commander);
    window.connect_close_request(move |_| {
        if let Some(commander) = closing.upgrade() {
            let save = commander.settings().save_on_exit;
            let saved = [save.panels.then(|| commander.save_panels()), save.window.then(|| commander.save_window())];
            // No dialog any more, the window is going.
            for err in saved.into_iter().flatten().filter_map(Result::err) {
                glib::g_warning!("doubycmd", "{err}");
            }
        }
        glib::Propagation::Proceed
    });
}

/// After operations: the panels list again, and the keyboard goes back to
/// the active panel unless the user is elsewhere.
fn follow_operations(commander: &Rc<Commander>, operations: &OperationsUi) {
    let weak = Rc::downgrade(commander);
    operations.connect_finished(move || {
        if let Some(commander) = weak.upgrade() {
            commander.refresh_panels();
            // The progress window is gone: back to the panel, unless the
            // user is somewhere else (another dialog has the window).
            let main = commander.active().window();
            // Nor while a name or the path is being typed.
            let typing = commander.panels().iter().any(|panel| panel.is_renaming() || panel.is_editing_path());
            if main.is_some_and(|window| window.is_active())
                && !typing
                && !commander.panels().iter().any(|panel| panel.has_focus())
            {
                commander.active().focus();
            }
        }
    });
}

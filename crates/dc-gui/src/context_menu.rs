//! Context menu of the panels: a right click, Shift+F10, the Menu key.
//!
//! The items of `TShellContextMenu` of the original
//! (`src/platform/unix/ushellcontextmenu.pas`). Items whose command does
//! not exist yet are shown disabled and come alive by themselves once it
//! is implemented, as in the menu bar (`menu.rs`).
//!
//! What a menu is for (unlike the original, which takes the marked items
//! even after a right click on another one):
//! - a right click on an item that is not marked: that item only, the
//!   marked ones are out of it;
//! - on a marked item, more of them marked: that item, then a part for all
//!   marked ones (bulk operations);
//! - beside the items or on `..`: the directory shown.
//!
//! Each part names what it is for in its heading. Its commands run on it
//! through the scope of the panel ([`TargetScope`]), set for the one
//! command.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use dc_core::TargetScope;
use dc_core::command::Command;
use dc_i18n::{NC_, fill, gettext, ngettext, pgettext, plural_count};
use dc_vfs::EntryKind;
use gtk::prelude::*;
use gtk::{gdk, gio, glib};

use crate::commander::Commander;
use crate::panel_view::PanelView;
use crate::{dialogs, keys};

/// Caption with its translation context, see [`NC_`].
type Caption = (&'static str, &'static str);

/// The prefix of the actions of the menu.
const GROUP: &str = "context";

/// Names of a long item are cut to this many characters in the heading.
const HEADING_CHARS: usize = 48;

/// Opening an item: in the heading's part, with "Open with" after it.
const OPEN: &[(Caption, &str)] = &[(NC_("context menu", "Open"), "cm_Open")];
const VIEW: &[(Caption, &str)] = &[(NC_("context menu", "Quick View"), "cm_QuickView")];
const FILE_OPERATIONS: &[(Caption, &str)] = &[
    (NC_("context menu", "Copy..."), "cm_Copy"),
    (NC_("context menu", "Move..."), "cm_Rename"),
    (NC_("context menu", "Rename"), "cm_RenameOnly"),
    (NC_("context menu", "Delete"), "cm_Delete"),
];
const CLIPBOARD: &[(Caption, &str)] = &[
    (NC_("context menu", "Cut"), "cm_CutToClipboard"),
    (NC_("context menu", "Copy to Clipboard"), "cm_CopyToClipboard"),
];
const BULK_OPERATIONS: &[(Caption, &str)] = &[
    (NC_("context menu", "Copy..."), "cm_Copy"),
    (NC_("context menu", "Move..."), "cm_Rename"),
    (NC_("context menu", "Multi-Rename..."), "cm_MultiRename"),
    (NC_("context menu", "Delete"), "cm_Delete"),
];
const BULK_MORE: &[(Caption, &str)] = &[
    (NC_("context menu", "Pack..."), "cm_PackFiles"),
    (NC_("context menu", "Calculate Occupied Space"), "cm_CalculateSpace"),
    (NC_("context menu", "Add to Stash"), "cm_AddToStash"),
];
const PROPERTIES: &[(Caption, &str)] = &[(NC_("context menu", "Properties"), "cm_FileProperties")];
const SORT_BY: &[(Caption, &str)] = &[
    (NC_("context menu", "Name"), "cm_SortByName"),
    (NC_("context menu", "Extension"), "cm_SortByExt"),
    (NC_("context menu", "Size"), "cm_SortBySize"),
    (NC_("context menu", "Date"), "cm_SortByDate"),
    (NC_("context menu", "Attributes"), "cm_SortByAttr"),
];
const REVERSE: &[(Caption, &str)] = &[(NC_("context menu", "Reverse Order"), "cm_ReverseOrder")];
const NEW: &[(Caption, &str)] = &[
    (NC_("context menu", "Directory"), "cm_MakeDir"),
    (NC_("context menu", "File"), "cm_EditNew"),
];

/// What a part of the menu works on, and whether its items show the
/// shortcuts (only where a key would do the same).
#[derive(Clone, Copy)]
struct Part<'a> {
    commander: &'a Commander,
    scope: TargetScope,
    shortcuts: bool,
}

impl Part<'_> {
    fn item(&self, (context, caption): Caption, command_text: &str) -> gio::MenuItem {
        let item = gio::MenuItem::new(Some(&pgettext(context, caption)), None);
        match command_text.parse::<Command>() {
            Ok(command) => {
                let target = format!("{}|{command_text}", scope_code(self.scope));
                item.set_action_and_target_value(Some(&format!("{GROUP}.run")), Some(&target.to_variant()));
                if self.shortcuts
                    && let Some(accel) = self.commander.keymap().shortcuts(command).iter().find_map(keys::accelerator)
                {
                    item.set_attribute_value("accel", Some(&accel.to_variant()));
                }
            }
            Err(_) => item.set_detailed_action(&format!("{GROUP}.not-yet")),
        }
        item
    }

    /// A section of `entries`, under `heading` if given.
    fn section(&self, menu: &gio::Menu, heading: Option<&str>, entries: &[(Caption, &str)]) -> gio::Menu {
        let section = gio::Menu::new();
        for (caption, command) in entries {
            section.append_item(&self.item(*caption, command));
        }
        menu.append_section(heading, &section);
        section
    }

    fn submenu(&self, section: &gio::Menu, (context, caption): Caption, parts: &[&[(Caption, &str)]]) {
        let submenu = gio::Menu::new();
        for entries in parts {
            self.section(&submenu, None, entries);
        }
        section.append_submenu(Some(&pgettext(context, caption)), &submenu);
    }
}

fn scope_code(scope: TargetScope) -> char {
    match scope {
        TargetScope::Marked => 'm',
        TargetScope::Cursor => 'c',
        TargetScope::Directory => 'd',
    }
}

fn scope_of(code: char) -> TargetScope {
    match code {
        'c' => TargetScope::Cursor,
        'd' => TargetScope::Directory,
        _ => TargetScope::Marked,
    }
}

/// The item a menu is for.
struct Clicked {
    name: String,
    path: PathBuf,
    directory: bool,
    archive: bool,
    marked: bool,
}

/// Shows the context menu of the panel of `side`, which becomes active:
/// for the item under the cursor when `on_item` (the directory on `..`),
/// for the directory otherwise; at `at` in the panel's
/// [`menu_parent`](crate::panel_view::PanelView::menu_parent), at its
/// corner if not given.
pub fn show(commander: &Rc<Commander>, side: usize, on_item: bool, at: Option<gdk::Rectangle>) {
    commander.set_active(side);
    let panel = Rc::clone(&commander.panels()[side]);
    let (clicked, marked) = {
        let state = panel.panel();
        let marked = state.items().iter().filter(|item| item.is_selected()).count();
        let clicked = state.current_item().filter(|item| on_item && !item.is_parent()).map(|item| Clicked {
            name: item.display_name().to_owned(),
            path: state.item_path(item),
            directory: item.is_directory_like(),
            archive: item.entry().kind == EntryKind::Archive,
            marked: item.is_selected(),
        });
        (clicked, marked)
    };

    let model = gio::Menu::new();
    let group = gio::SimpleActionGroup::new();
    match &clicked {
        Some(clicked) => {
            // Keys work on the marked items: their shortcuts only where
            // that is this one.
            let alone = marked == 0 || (clicked.marked && marked == 1);
            let one = Part { commander, scope: TargetScope::Cursor, shortcuts: alone };
            let bulk = clicked.marked && marked > 1;
            item_part(&one, &model, clicked, &group, !bulk);
            if bulk {
                let all = Part { commander, scope: TargetScope::Marked, shortcuts: true };
                let count = plural_count(marked);
                let heading = fill(&ngettext("Marked: {count} item", "Marked: {count} items", count), &[("count", &count)]);
                all.section(&model, Some(&heading), BULK_OPERATIONS);
                let more = all.section(&model, None, BULK_MORE);
                for (caption, command) in CLIPBOARD {
                    more.append_item(&all.item(*caption, command));
                }
                all.section(&model, None, PROPERTIES);
            }
        }
        None => directory_part(commander, &model, &panel.path()),
    }

    add_run_action(commander, side, &group);
    let not_yet = gio::SimpleAction::new("not-yet", None);
    not_yet.set_enabled(false);
    group.add_action(&not_yet);

    popup(&panel, &model, &group, at.unwrap_or_else(|| gdk::Rectangle::new(0, 0, 1, 1)));
}

/// Files dropped with Ctrl held on the panel of `side`: a menu at `at`
/// asks whether to copy or move them, `chosen` takes the answer (`true`:
/// moving). Nothing happens when it is closed without one.
pub fn ask_drop(commander: &Rc<Commander>, side: usize, at: gdk::Rectangle, chosen: impl FnOnce(bool) + 'static) {
    commander.set_active(side);
    let panel = Rc::clone(&commander.panels()[side]);
    let model = gio::Menu::new();
    let choices = gio::Menu::new();
    choices.append(Some(&pgettext("drop menu", "Copy Here")), Some(&format!("{GROUP}.drop(false)")));
    choices.append(Some(&pgettext("drop menu", "Move Here")), Some(&format!("{GROUP}.drop(true)")));
    model.append_section(None, &choices);
    let cancel = gio::Menu::new();
    cancel.append(Some(&pgettext("drop menu", "Cancel")), Some(&format!("{GROUP}.cancel")));
    model.append_section(None, &cancel);

    let group = gio::SimpleActionGroup::new();
    let chosen = RefCell::new(Some(chosen));
    let drop = gio::SimpleAction::new("drop", Some(glib::VariantTy::BOOLEAN));
    drop.connect_activate(move |_, moving| {
        if let (Some(chosen), Some(moving)) = (chosen.take(), moving.and_then(glib::Variant::get::<bool>)) {
            chosen(moving);
        }
    });
    group.add_action(&drop);
    group.add_action(&gio::SimpleAction::new("cancel", None));
    popup(&panel, &model, &group, at);
}

/// Shows `model` with the actions of `group` at `at` of the panel's
/// [`menu_parent`](crate::panel_view::PanelView::menu_parent); closed,
/// the menu goes away and the panel has the focus again.
fn popup(panel: &Rc<PanelView>, model: &gio::Menu, group: &gio::SimpleActionGroup, at: gdk::Rectangle) {
    let popover = gtk::PopoverMenu::from_model(Some(model));
    popover.insert_action_group(GROUP, Some(group));
    popover.set_has_arrow(false);
    popover.set_halign(gtk::Align::Start);
    popover.set_position(gtk::PositionType::Bottom);
    popover.set_parent(&panel.menu_parent());
    popover.set_pointing_to(Some(&at));
    let weak = Rc::downgrade(panel);
    popover.connect_closed(move |popover| {
        let popover = popover.clone();
        let weak = weak.clone();
        // After the chosen item ran: an editing it started keeps the focus.
        glib::idle_add_local_once(move || {
            popover.unparent();
            if let Some(panel) = weak.upgrade()
                && !panel.is_renaming()
                && !panel.is_editing_path()
            {
                panel.focus();
            }
        });
    });
    popover.popup();
}

/// The part of one item: opening it, operations on it, its properties.
/// `full`: with the tools of files (packing, the clipboard, the stash);
/// left out above the bulk part, which has them, so that the menu stays
/// short enough.
fn item_part(part: &Part<'_>, model: &gio::Menu, clicked: &Clicked, group: &gio::SimpleActionGroup, full: bool) {
    let heading = shortened(&clicked.name);
    let open = part.section(model, Some(&heading), OPEN);
    open_with(part, &open, &clicked.path, clicked.directory, group);
    if !clicked.directory {
        for (caption, command) in VIEW {
            open.append_item(&part.item(*caption, command));
        }
    }
    part.section(model, None, FILE_OPERATIONS);

    let tools = gio::Menu::new();
    if clicked.directory {
        tools.append_item(&part.item(NC_("context menu", "Calculate Occupied Space"), "cm_CalculateSpace"));
    }
    if full {
        tools.append_item(&part.item(NC_("context menu", "Pack Here..."), "cm_PackFiles PackHere"));
    }
    if clicked.archive {
        tools.append_item(&part.item(NC_("context menu", "Extract Here..."), "cm_ExtractFiles ExtractHere"));
    }
    if full {
        for (caption, command) in CLIPBOARD {
            tools.append_item(&part.item(*caption, command));
        }
        tools.append_item(&part.item(NC_("context menu", "Add to Stash"), "cm_AddToStash"));
    }
    if tools.n_items() > 0 {
        model.append_section(None, &tools);
    }
    part.section(model, None, PROPERTIES);
}

/// The part of the directory shown: refreshing, sorting, creating, its
/// properties.
fn directory_part(commander: &Commander, model: &gio::Menu, dir: &Path) {
    let part = Part { commander, scope: TargetScope::Marked, shortcuts: true };
    let heading = shortened(&dir.file_name().map_or_else(|| dir.display().to_string(), |name| name.to_string_lossy().into_owned()));
    let view = part.section(model, Some(&heading), &[(NC_("context menu", "Refresh"), "cm_Refresh")]);
    part.submenu(&view, NC_("context menu", "Sort By"), &[SORT_BY, REVERSE]);
    part.section(model, None, &[(NC_("context menu", "Paste"), "cm_PasteFromClipboard")]);
    let new = part.section(model, None, &[]);
    part.submenu(&new, NC_("context menu", "New"), &[NEW]);
    let own = Part { scope: TargetScope::Directory, ..part };
    own.section(model, None, PROPERTIES);
}

/// "Open With": the applications that open the type of `path`, the
/// default one first, then the choice of all (Shift+F4).
fn open_with(part: &Part<'_>, section: &gio::Menu, path: &Path, directory: bool, group: &gio::SimpleActionGroup) {
    let content_type =
        if directory { glib::GString::from("inode/directory") } else { gio::content_type_guess(Some(path), None).0 };
    let mut apps: Vec<gio::AppInfo> = gio::AppInfo::default_for_type(&content_type, false).into_iter().collect();
    for app in gio::AppInfo::all_for_type(&content_type) {
        if !apps.iter().any(|known| known.equal(&app)) && app.should_show() {
            apps.push(app);
        }
    }

    let submenu = gio::Menu::new();
    let listed = gio::Menu::new();
    for (index, app) in apps.iter().enumerate() {
        let item = gio::MenuItem::new(Some(&app.display_name()), None);
        item.set_action_and_target_value(
            Some(&format!("{GROUP}.open-with")),
            Some(&u32::try_from(index).unwrap_or(u32::MAX).to_variant()),
        );
        listed.append_item(&item);
    }
    submenu.append_section(None, &listed);
    let other = gio::Menu::new();
    other.append_item(&part.item(NC_("context menu", "Other Application..."), "cm_OpenWith"));
    submenu.append_section(None, &other);
    section.append_submenu(Some(&pgettext("context menu", "Open With")), &submenu);

    let action = gio::SimpleAction::new("open-with", Some(glib::VariantTy::UINT32));
    let path = path.to_owned();
    action.connect_activate(move |_, parameter| {
        let index = parameter.and_then(glib::Variant::get::<u32>).and_then(|index| usize::try_from(index).ok());
        if let Some(app) = index.and_then(|index| apps.get(index)) {
            let context = gdk::Display::default().map(|display| display.app_launch_context());
            if let Err(err) = app.launch(&[gio::File::for_path(&path)], context.as_ref()) {
                let message = fill(&gettext("Cannot open {path}"), &[("path", &path.display())]);
                dialogs::show_error(None, &message, &err.to_string());
            }
        }
    });
    group.add_action(&action);
}

/// Runs the command of an item on its scope, which holds for it only.
fn add_run_action(commander: &Rc<Commander>, side: usize, group: &gio::SimpleActionGroup) {
    let run = gio::SimpleAction::new("run", Some(glib::VariantTy::STRING));
    let weak = Rc::downgrade(commander);
    run.connect_activate(move |_, parameter| {
        let Some(commander) = weak.upgrade() else { return };
        let Some((code, text)) = parameter.and_then(glib::Variant::str).and_then(|text| text.split_once('|')) else { return };
        let Ok(command) = text.parse::<Command>() else { return };
        let panel = Rc::clone(&commander.panels()[side]);
        commander.set_active(side);
        panel.set_target_scope(scope_of(code.chars().next().unwrap_or('m')));
        commander.execute(command);
        panel.set_target_scope(TargetScope::Marked);
    });
    group.add_action(&run);
}

/// `name`, cut with an ellipsis when too long for a heading.
fn shortened(name: &str) -> String {
    if name.chars().count() <= HEADING_CHARS {
        return name.to_owned();
    }
    let mut short: String = name.chars().take(HEADING_CHARS - 1).collect();
    short.push('…');
    short
}

//! Small modal dialogs. Results come back through callbacks, the main loop
//! keeps running while a dialog is open.

use std::cell::{Cell, RefCell};
use std::ffi::OsString;
use std::path::Path;
use std::rc::Rc;

use dc_core::mask::MaskOptions;
use dc_i18n::{fill, gettext, ngettext, pgettext, plural_count};
use dc_ops::{Answer, QueueId, Question};

use crate::texts;
use gtk::prelude::*;
use gtk::{gio, glib};

/// F7: asks for the name of a new directory, the entry empty. `on_ok`
/// gets the text as typed; an empty text means nothing to do and is up
/// to the caller.
pub fn ask_new_directory(parent: Option<&gtk::Window>, on_ok: impl FnOnce(String) + 'static) {
    ask_text(parent, &gettext("Create new directory"), &gettext("_Input new directory name:"), "", on_ok);
}

/// A name put into `entry` comes in clean (Jirka 12. 12. 2026): tabs,
/// new lines and other control characters become a space, a pasted text
/// loses the spaces at its ends. A space typed at the end stays (the name
/// may go on); the caller trims the whole.
fn clean_name_input(entry: &gtk::Entry) {
    let Some(editable) = entry.delegate() else { return };
    // Set while putting in the cleaned text, which goes in as it is.
    let inserting = Rc::new(Cell::new(false));
    editable.connect_insert_text(move |editable, text, position| {
        if inserting.get() {
            return;
        }
        let cleaned = cleaned_name_part(text);
        if cleaned == text {
            return;
        }
        editable.stop_signal_emission_by_name("insert-text");
        inserting.set(true);
        editable.insert_text(&cleaned, position);
        inserting.set(false);
    });
}

/// `text` put into a name: control characters (tabs, new lines) a space
/// for each run, a pasted text (more than one character) trimmed.
fn cleaned_name_part(text: &str) -> String {
    let mut cleaned = String::with_capacity(text.len());
    let mut in_control = false;
    for character in text.chars() {
        if character.is_control() {
            if !in_control {
                cleaned.push(' ');
            }
            in_control = true;
        } else {
            cleaned.push(character);
            in_control = false;
        }
    }
    if text.chars().nth(1).is_some() { cleaned.trim().to_owned() } else { cleaned }
}

/// Asks for a text: `title` of the window, `prompt` above the entry
/// (with a mnemonic), `text` prefilled and selected. `on_ok` gets the text
/// as typed.
pub fn ask_text(parent: Option<&gtk::Window>, title: &str, prompt: &str, text: &str, on_ok: impl FnOnce(String) + 'static) {
    let dialog = gtk::Window::builder().title(title).modal(true).resizable(false).default_width(420).build();
    dialog.set_transient_for(parent);

    let label = gtk::Label::builder().label(prompt).use_underline(true).xalign(0.0).build();
    let entry = gtk::Entry::builder().text(text).activates_default(true).hexpand(true).build();
    clean_name_input(&entry);
    label.set_mnemonic_widget(Some(&entry));

    let cancel = gtk::Button::with_mnemonic(&cancel_label());
    let ok = gtk::Button::with_mnemonic(&ok_label());
    ok.add_css_class("suggested-action");
    let buttons = gtk::Box::builder().spacing(8).halign(gtk::Align::End).margin_top(8).build();
    buttons.append(&cancel);
    buttons.append(&ok);

    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .margin_top(12)
        .margin_bottom(12)
        .margin_start(12)
        .margin_end(12)
        .build();
    content.append(&label);
    content.append(&entry);
    content.append(&buttons);
    dialog.set_child(Some(&content));
    dialog.set_default_widget(Some(&ok));
    close_on_escape(&dialog);

    let on_ok = Cell::new(Some(on_ok));
    ok.connect_clicked(glib::clone!(
        #[weak]
        dialog,
        #[weak]
        entry,
        move |_| {
            let text = entry.text().to_string();
            dialog.close();
            if let Some(on_ok) = on_ok.take() {
                on_ok(text);
            }
        }
    ));
    cancel.connect_clicked(glib::clone!(
        #[weak]
        dialog,
        move |_| dialog.close()
    ));

    dialog.present();
    entry.grab_focus();
    entry.select_region(0, -1);
}

/// The password window: `message` above the field, `error` (a wrong
/// password) under it; `on_answer` gets the password or `None`.
pub fn ask_password(parent: Option<&gtk::Window>, title: &str, message: &str, error: Option<&str>, on_answer: impl FnOnce(Option<String>) + 'static) {
    let dialog = gtk::Window::builder().title(title).modal(true).resizable(false).default_width(440).build();
    dialog.set_transient_for(parent);
    let label = gtk::Label::builder().label(message).xalign(0.0).wrap(true).build();
    let entry = gtk::PasswordEntry::builder().show_peek_icon(true).activates_default(true).hexpand(true).build();
    let cancel = gtk::Button::with_mnemonic(&cancel_label());
    let ok = gtk::Button::with_mnemonic(&ok_label());
    ok.add_css_class("suggested-action");
    let buttons = gtk::Box::builder().spacing(8).halign(gtk::Align::End).margin_top(8).build();
    buttons.append(&cancel);
    buttons.append(&ok);
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(8)
        .margin_top(14)
        .margin_bottom(14)
        .margin_start(14)
        .margin_end(14)
        .build();
    let icon = gtk::Image::builder().icon_name("dialog-password-symbolic").pixel_size(32).halign(gtk::Align::Start).build();
    content.append(&icon);
    content.append(&label);
    content.append(&entry);
    if let Some(error) = error {
        content.append(&gtk::Label::builder().label(error).xalign(0.0).css_classes(["error"]).build());
    }
    content.append(&buttons);
    dialog.set_child(Some(&content));
    dialog.set_default_widget(Some(&ok));
    close_on_escape(&dialog);

    let on_answer = Rc::new(RefCell::new(Some(on_answer)));
    let answer = move |password: Option<String>| {
        if let Some(on_answer) = on_answer.borrow_mut().take() {
            on_answer(password);
        }
    };
    let answered = answer.clone();
    ok.connect_clicked(glib::clone!(
        #[weak]
        dialog,
        #[weak]
        entry,
        move |_| {
            let password = entry.text().to_string();
            entry.set_text("");
            answered(Some(password));
            dialog.close();
        }
    ));
    cancel.connect_clicked(glib::clone!(
        #[weak]
        dialog,
        move |_| dialog.close()
    ));
    // Closed in any other way: cancelled (after OK nothing more happens).
    dialog.connect_close_request(move |_| {
        answer(None);
        glib::Propagation::Proceed
    });
    dialog.present();
    entry.grab_focus();
}

/// Num+ / Num- (`TfrmMaskInputDlg` of the original, without its predefined
/// selections): asks for a mask, `mask` prefilled and selected, earlier masks
/// under the arrow next to it. `on_ok` gets the mask and the options as set.
pub fn ask_mask(
    parent: Option<&gtk::Window>,
    select: bool,
    mask: &str,
    history: &[String],
    options: MaskOptions,
    on_ok: impl FnOnce(String, MaskOptions) + 'static,
) {
    let title = if select { gettext("Select mask") } else { gettext("Unselect mask") };
    let dialog = gtk::Window::builder().title(title).modal(true).resizable(false).default_width(380).build();
    dialog.set_transient_for(parent);

    let label = gtk::Label::builder().label(gettext("_Input mask:")).use_underline(true).xalign(0.0).build();
    let entry = gtk::Entry::builder().text(mask).activates_default(true).hexpand(true).build();
    label.set_mnemonic_widget(Some(&entry));

    // Earlier masks, newest first; a click puts one into the entry.
    let earlier = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let popover = gtk::Popover::builder().child(&earlier).build();
    for text in history {
        let item = gtk::Button::builder().label(text).build();
        item.add_css_class("flat");
        if let Some(label) = item.child().and_downcast::<gtk::Label>() {
            label.set_xalign(0.0);
        }
        item.connect_clicked(glib::clone!(
            #[weak]
            entry,
            #[weak]
            popover,
            move |item| {
                entry.set_text(&item.label().unwrap_or_default());
                popover.popdown();
                entry.grab_focus();
                entry.select_region(0, -1);
            }
        ));
        earlier.append(&item);
    }
    let history_button = gtk::MenuButton::builder()
        .popover(&popover)
        .tooltip_text(gettext("Previous masks"))
        .sensitive(!history.is_empty())
        .build();
    let mask_row = gtk::Box::builder().css_classes(["linked"]).build();
    mask_row.append(&entry);
    mask_row.append(&history_button);

    let case_sensitive =
        gtk::CheckButton::builder().label(gettext("_Case sensitive")).use_underline(true).active(options.case_sensitive).build();
    let ignore_accents = gtk::CheckButton::builder()
        .label(gettext("Ignore _accents"))
        .use_underline(true)
        .active(options.ignore_accents)
        .build();

    let cancel = gtk::Button::with_mnemonic(&cancel_label());
    let ok = gtk::Button::with_mnemonic(&ok_label());
    ok.add_css_class("suggested-action");
    let buttons = gtk::Box::builder().spacing(8).halign(gtk::Align::End).margin_top(8).build();
    buttons.append(&cancel);
    buttons.append(&ok);

    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .margin_top(12)
        .margin_bottom(12)
        .margin_start(12)
        .margin_end(12)
        .build();
    content.append(&label);
    content.append(&mask_row);
    content.append(&case_sensitive);
    content.append(&ignore_accents);
    content.append(&buttons);
    dialog.set_child(Some(&content));
    dialog.set_default_widget(Some(&ok));
    close_on_escape(&dialog);

    let on_ok = Cell::new(Some(on_ok));
    ok.connect_clicked(glib::clone!(
        #[weak]
        dialog,
        #[weak]
        entry,
        #[weak]
        case_sensitive,
        #[weak]
        ignore_accents,
        move |_| {
            let options =
                MaskOptions { case_sensitive: case_sensitive.is_active(), ignore_accents: ignore_accents.is_active() };
            let mask = entry.text().to_string();
            dialog.close();
            if let Some(on_ok) = on_ok.take() {
                on_ok(mask, options);
            }
        }
    ));
    cancel.connect_clicked(glib::clone!(
        #[weak]
        dialog,
        move |_| dialog.close()
    ));

    dialog.present();
    entry.grab_focus();
    entry.select_region(0, -1);
}

/// Confirmation of a file operation (`TfrmButtonForm` of the original):
/// OK runs it at once, "Add To Queue #N" puts it into queue N, the "▾" menu
/// offers queues 1 to 5 and a new queue. `on_ok` gets the chosen queue.
pub fn confirm_operation(
    parent: Option<&gtk::Window>,
    message: &str,
    last_queue: u32,
    new_queue: QueueId,
    on_ok: impl FnOnce(QueueId) + 'static,
) {
    let dialog = gtk::Window::builder().title(texts::APP_NAME).modal(true).resizable(false).build();
    dialog.set_transient_for(parent);
    let label = gtk::Label::builder().label(message).xalign(0.0).wrap(true).max_width_chars(70).build();

    let add_to_queue =
        gtk::Button::with_mnemonic(&fill(&gettext("A_dd To Queue #{number}"), &[("number", &last_queue)]));
    let queue_menu = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let popover = gtk::Popover::builder().child(&queue_menu).build();
    // Without a label the button shows the theme's own arrow ("▾" of the original).
    let more_queues = gtk::MenuButton::builder().popover(&popover).build();
    let cancel = gtk::Button::with_mnemonic(&cancel_label());
    let ok = gtk::Button::with_mnemonic(&ok_label());
    ok.add_css_class("suggested-action");

    let spacer = gtk::Box::builder().hexpand(true).build();
    let buttons = gtk::Box::builder().spacing(8).margin_top(12).build();
    for widget in [add_to_queue.upcast_ref::<gtk::Widget>(), more_queues.upcast_ref(), spacer.upcast_ref(), cancel.upcast_ref(), ok.upcast_ref()]
    {
        buttons.append(widget);
    }
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .margin_top(12)
        .margin_bottom(12)
        .margin_start(12)
        .margin_end(12)
        .width_request(400)
        .build();
    content.append(&label);
    content.append(&buttons);
    dialog.set_child(Some(&content));
    dialog.set_default_widget(Some(&ok));
    close_on_escape(&dialog);

    // Several buttons, one decision.
    let on_ok = Rc::new(Cell::new(Some(on_ok)));
    let choose = move |dialog: &gtk::Window, queue: QueueId| {
        dialog.close();
        if let Some(on_ok) = on_ok.take() {
            on_ok(queue);
        }
    };
    let choose = Rc::new(choose);

    let connect = |button: &gtk::Button, queue: QueueId| {
        let (choose, dialog) = (Rc::clone(&choose), dialog.downgrade());
        button.connect_clicked(move |_| {
            if let Some(dialog) = dialog.upgrade() {
                choose(&dialog, queue);
            }
        });
    };
    connect(&ok, QueueId::Free);
    connect(&add_to_queue, QueueId::Numbered(last_queue));
    let new_queue_button = gtk::Button::builder().label(gettext("New queue")).css_classes(["flat"]).build();
    connect(&new_queue_button, new_queue);
    queue_menu.append(&new_queue_button);
    for number in 1..=5 {
        let queue = QueueId::Numbered(number);
        let button = gtk::Button::builder().label(queue.to_string()).css_classes(["flat"]).build();
        connect(&button, queue);
        queue_menu.append(&button);
    }
    cancel.connect_clicked(glib::clone!(
        #[weak]
        dialog,
        move |_| dialog.close()
    ));

    dialog.present();
    ok.grab_focus();
}

/// What [`confirm_create_directories`] asks about.
pub struct NewDirectories<'a> {
    /// The path typed, which does not exist.
    pub target: &'a Path,
    /// The deepest directory on the way that does.
    pub existing: &'a Path,
    /// The directories to create under it, outermost first.
    pub missing: &'a [OsString],
    /// Whether the user may create them (see `path_input::Destination`).
    pub allowed: bool,
}

/// The typed path does not exist: asks whether to create the missing
/// directories and go there. Shows how many, and the path as a tree: what
/// is there dimmed, each directory to create on a line of its own,
/// highlighted. Without permission to create them they have a key and
/// are struck through, and the dialog only says so. Esc or Cancel: nothing.
pub fn confirm_create_directories(parent: Option<&gtk::Window>, request: &NewDirectories, on_yes: impl FnOnce() + 'static) {
    let NewDirectories { target, existing, missing, allowed } = *request;
    let dialog = gtk::Window::builder().title(gettext("Create directories")).modal(true).resizable(false).build();
    dialog.set_transient_for(parent);

    let message = fill(&gettext("Directory {path} does not exist."), &[("path", &target.display())]);
    let text = gtk::Label::builder().label(message).xalign(0.0).wrap(true).max_width_chars(70).build();
    let count = plural_count(missing.len());
    let question = fill(
        &ngettext(
            "Create {count} directory and go there?",
            "Create {count} directories and go there?",
            count,
        ),
        &[("count", &count)],
    );
    let question = gtk::Label::builder().label(question).xalign(0.0).wrap(true).max_width_chars(70).build();
    question.add_css_class("heading");

    let scrolled = directory_tree(existing, missing, allowed);

    let cancel = gtk::Button::with_mnemonic(&cancel_label());
    let create = gtk::Button::with_mnemonic(&gettext("C_reate and go"));
    create.add_css_class("suggested-action");
    let buttons = gtk::Box::builder().spacing(8).halign(gtk::Align::End).margin_top(8).build();
    buttons.append(&cancel);
    buttons.append(&create);

    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(8)
        .margin_top(12)
        .margin_bottom(12)
        .margin_start(12)
        .margin_end(12)
        .width_request(420)
        .build();
    content.append(&text);
    if allowed {
        content.append(&question);
    } else {
        let refusal = crate::panel_view::no_permission_to_create(existing);
        let refusal = gtk::Label::builder().label(refusal).xalign(0.0).wrap(true).max_width_chars(70).build();
        refusal.add_css_class("heading");
        refusal.add_css_class("error");
        content.append(&refusal);
    }
    content.append(&scrolled);
    content.append(&buttons);
    dialog.set_child(Some(&content));
    close_on_escape(&dialog);
    if allowed {
        dialog.set_default_widget(Some(&create));
    } else {
        create.set_sensitive(false);
    }

    let on_yes = Cell::new(Some(on_yes));
    create.connect_clicked(glib::clone!(
        #[weak]
        dialog,
        move |_| {
            dialog.close();
            if let Some(on_yes) = on_yes.take() {
                on_yes();
            }
        }
    ));
    cancel.connect_clicked(glib::clone!(
        #[weak]
        dialog,
        move |_| dialog.close()
    ));

    dialog.present();
    if allowed {
        create.grab_focus();
    } else {
        cancel.grab_focus();
    }
}

/// The path of [`confirm_create_directories`] as a tree: `existing`, then
/// each directory of `missing` a step deeper.
fn directory_tree(existing: &Path, missing: &[OsString], allowed: bool) -> gtk::ScrolledWindow {
    let tree = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(2).margin_top(4).build();
    tree.add_css_class("dc-new-directories");
    let line = |depth: usize, icon: &str, name: &str, new: bool| {
        let locked = new && !allowed;
        let row = gtk::Box::builder().spacing(6).build();
        let indent = i32::try_from(depth * 18).unwrap_or(i32::MAX);
        row.set_margin_start(indent);
        if depth > 0 {
            row.append(&gtk::Label::new(Some("└")));
        }
        row.append(&gtk::Image::from_icon_name(if locked { "dialog-password-symbolic" } else { icon }));
        let label = gtk::Label::builder().label(name).xalign(0.0).wrap(true).max_width_chars(60).build();
        label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        if locked {
            let struck = gtk::pango::AttrList::new();
            struck.insert(gtk::pango::AttrInt::new_strikethrough(true));
            label.set_attributes(Some(&struck));
        }
        row.append(&label);
        if locked {
            row.add_css_class("dc-locked-directory");
        } else if new {
            row.add_css_class("dc-new-directory");
            let badge = gtk::Label::new(Some(&gettext("new")));
            badge.add_css_class("dc-new-badge");
            row.append(&badge);
        } else {
            row.add_css_class("dim-label");
        }
        tree.append(&row);
    };
    line(0, "folder", &existing.display().to_string(), false);
    for (depth, name) in missing.iter().enumerate() {
        line(depth + 1, "folder-new", &name.to_string_lossy(), true);
    }
    // A very deep path scrolls instead of growing past the screen.
    gtk::ScrolledWindow::builder()
        .child(&tree)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .max_content_height(320)
        .build()
}

/// Yes / No question, Yes is the default. Dismissing it counts as No.
pub fn yes_no(parent: Option<&gtk::Window>, message: &str, on_answer: impl FnOnce(bool) + 'static) {
    const NO: i32 = 0;
    const YES: i32 = 1;
    let (no, yes) = (pgettext("button", "_No"), pgettext("button", "_Yes"));
    let dialog = gtk::AlertDialog::builder()
        .message(message)
        .buttons([no.as_str(), yes.as_str()])
        .cancel_button(NO)
        .default_button(YES)
        .modal(true)
        .build();
    dialog.choose(parent, None::<&gio::Cancellable>, move |answer| on_answer(answer == Ok(YES)));
}

/// Buttons per row of a question (`TfrmMsg` of the original).
const BUTTONS_PER_ROW: usize = 3;
/// With this many answers or more, only the first [`SHOWN_BUTTONS`] are
/// buttons and the rest are under "Other".
const OTHER_FROM: usize = 10;
const SHOWN_BUTTONS: usize = 8;

/// A question of a running operation, laid out as the message box of the
/// original: the text, the detail below, buttons three per row. A question
/// with `input` has an entry for a text (a new name). Enter is the default
/// answer, Esc and closing the cancel answer. `cancellable` closes the
/// dialog when the question goes away without an answer (operation
/// stopped); `on_answer` is then not called.
pub fn ask(
    parent: Option<&gtk::Window>,
    question: &Question,
    cancellable: &gio::Cancellable,
    on_answer: impl FnOnce(Answer, Option<String>) + 'static,
) {
    let dialog = gtk::Window::builder().title(texts::APP_NAME).modal(true).resizable(false).build();
    dialog.set_transient_for(parent);

    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(8)
        .margin_top(12)
        .margin_bottom(12)
        .margin_start(12)
        .margin_end(12)
        .width_request(420)
        .build();
    let text = gtk::Label::builder().label(&question.text).xalign(0.0).wrap(true).max_width_chars(80).selectable(true).build();
    text.set_focusable(false);
    content.append(&text);
    if !question.detail.is_empty() {
        let detail = gtk::Label::builder().label(&question.detail).xalign(0.0).wrap(true).max_width_chars(80).build();
        detail.add_css_class("dim-label");
        content.append(&detail);
    }
    let entry = question.input.as_ref().map(|initial| {
        let entry = gtk::Entry::builder().text(initial).activates_default(true).build();
        content.append(&entry);
        entry
    });

    // One answer, whichever button, key or close comes first.
    let on_answer = Rc::new(Cell::new(Some(on_answer)));
    let finish = {
        let (dialog, entry, on_answer) = (dialog.downgrade(), entry.clone(), Rc::clone(&on_answer));
        Rc::new(move |answer: Answer| {
            let text = entry.as_ref().map(|entry| entry.text().to_string());
            if let Some(on_answer) = on_answer.take() {
                on_answer(answer, text);
            }
            if let Some(dialog) = dialog.upgrade() {
                dialog.close();
            }
        })
    };

    let answers = &question.answers;
    let (shown, other) =
        if answers.len() >= OTHER_FROM { answers.split_at(SHOWN_BUTTONS) } else { (answers.as_slice(), &[][..]) };
    let grid = gtk::Grid::builder().row_spacing(6).column_spacing(6).column_homogeneous(true).margin_top(8).build();
    let mut cells = 0;
    for &answer in shown {
        // A text question: Yes is OK.
        let label = if entry.is_some() && answer == Answer::Yes { ok_label() } else { answer.label() };
        let button = gtk::Button::with_mnemonic(&label);
        let finish = Rc::clone(&finish);
        button.connect_clicked(move |_| finish(answer));
        if answer == question.default {
            button.add_css_class("suggested-action");
            dialog.set_default_widget(Some(&button));
        }
        attach_cell(&grid, &button, cells);
        cells += 1;
    }
    if !other.is_empty() {
        let list = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let popover = gtk::Popover::builder().child(&list).build();
        for &answer in other {
            let button = gtk::Button::builder().label(answer.label()).use_underline(true).css_classes(["flat"]).build();
            let finish = Rc::clone(&finish);
            button.connect_clicked(move |_| finish(answer));
            list.append(&button);
        }
        let more = gtk::MenuButton::builder().label(pgettext("button", "Ot_her")).use_underline(true).popover(&popover).build();
        attach_cell(&grid, &more, cells);
    }
    content.append(&grid);
    dialog.set_child(Some(&content));

    let cancel = question.cancel;
    let finish_on_close = Rc::clone(&finish);
    dialog.connect_close_request(move |_| {
        finish_on_close(cancel);
        glib::Propagation::Proceed
    });
    close_on_escape(&dialog);
    // The question went away (operation stopped): close without answering.
    let (weak, cancelled) = (dialog.downgrade(), Rc::clone(&on_answer));
    cancellable.connect_cancelled_local(move |_| {
        drop(cancelled.take());
        if let Some(dialog) = weak.upgrade() {
            dialog.close();
        }
    });

    dialog.present();
    match &entry {
        Some(entry) => {
            entry.grab_focus();
            entry.select_region(0, -1);
        }
        None => {
            if let Some(default) = dialog.default_widget() {
                default.grab_focus();
            }
        }
    }
}

fn attach_cell(grid: &gtk::Grid, widget: &impl IsA<gtk::Widget>, index: usize) {
    let column = i32::try_from(index % BUTTONS_PER_ROW).unwrap_or(0);
    let row = i32::try_from(index / BUTTONS_PER_ROW).unwrap_or(0);
    grid.attach(widget, column, row, 1, 1);
}

pub fn show_error(parent: Option<&gtk::Window>, message: &str, detail: &str) {
    gtk::AlertDialog::builder().message(message).detail(detail).modal(true).build().show(parent);
}

pub fn ok_label() -> String {
    pgettext("button", "_OK")
}

pub fn cancel_label() -> String {
    pgettext("button", "_Cancel")
}

pub fn close_on_escape(window: &gtk::Window) {
    let shortcuts = gtk::ShortcutController::new();
    shortcuts.add_shortcut(gtk::Shortcut::new(
        gtk::ShortcutTrigger::parse_string("Escape"),
        Some(gtk::CallbackAction::new(|widget, _| {
            if let Some(window) = widget.downcast_ref::<gtk::Window>() {
                window.close();
            }
            glib::Propagation::Stop
        })),
    ));
    window.add_controller(shortcuts);
}

#[cfg(test)]
mod tests {
    use super::cleaned_name_part;

    #[test]
    fn a_pasted_name_comes_in_clean() {
        assert_eq!(cleaned_name_part("  nová složka \n"), "nová složka");
        assert_eq!(cleaned_name_part("a\tb\r\n\nc"), "a b c");
        assert_eq!(cleaned_name_part("hotová"), "hotová");
    }

    #[test]
    fn a_typed_space_stays() {
        assert_eq!(cleaned_name_part(" "), " ");
        assert_eq!(cleaned_name_part("\t"), " ");
    }
}

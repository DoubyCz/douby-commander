//! List model item of a panel row.
//!
//! Texts of the name are fixed for the lifetime of the row. What a change
//! on disk or a calculation can alter (`size-text`, `modified-text`,
//! `attributes-text`), the mark and the glow of a change are `GObject`
//! properties, so cells bound to them update themselves.

use std::cell::{Cell, OnceCell, RefCell};
use std::ffi::OsString;

use dc_core::{FileItem, format};
use dc_vfs::EntryKind;
use gtk::glib;
use gtk::subclass::prelude::*;
use jiff::tz::TimeZone;

/// Pre-formatted column texts.
#[derive(Debug, Default)]
pub struct RowTexts {
    /// Without the extension, for the Name column next to Ext (details).
    pub name: String,
    /// With the extension, directories in brackets (list view).
    pub full_name: String,
    /// The name as on disk, for the file type and the preview.
    pub file_name: OsString,
    pub extension: String,
    /// What the item is, for its icon.
    pub kind: RowKind,
    /// The name is shown in bold: directories and archives the panel enters.
    pub bold: bool,
    /// A symbolic link: its icon has the link emblem.
    pub link: bool,
}

/// What a row is, as its icon tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RowKind {
    /// `..`, the way up.
    Parent,
    /// A directory or a link to one.
    Directory,
    /// A file anyone may run: of a type unknown by its name, it gets the
    /// icon of a program.
    Executable,
    /// Any other file.
    #[default]
    File,
}

/// How a row shows a change on disk (see `watcher.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Glow {
    #[default]
    None,
    /// Changed: lights up once and fades.
    Changed,
    /// Being written to: pulses until the writing is over.
    Writing,
}

/// Columns of the details view a [`Glow`] lights (Jirka 12. 12. 2026):
/// a new item its name, writing its size and time, a change of
/// permissions its attributes. The list and icons views have no columns,
/// any lights their item.
pub mod glow_columns {
    pub const NAME: u32 = 1;
    pub const EXTENSION: u32 = 2;
    pub const SIZE: u32 = 4;
    pub const MODIFIED: u32 = 8;
    pub const ATTRIBUTES: u32 = 16;
    pub const ALL: u32 = NAME | EXTENSION | SIZE | MODIFIED | ATTRIBUTES;
    /// A new item, one renamed to its name.
    pub const NEW: u32 = NAME | EXTENSION;
    /// Writing, and a change with nothing seen changed.
    pub const WRITTEN: u32 = SIZE | MODIFIED;
}

mod imp {
    use super::{Cell, OnceCell, RefCell, RowTexts, glib};
    use gtk::prelude::*;
    use gtk::subclass::prelude::*;

    #[derive(Debug, Default, glib::Properties)]
    #[properties(wrapper_type = super::FileRow)]
    pub struct FileRow {
        pub texts: OnceCell<RowTexts>,
        #[property(get, set)]
        marked: Cell<bool>,
        /// The Size column; changes when a directory's size is calculated.
        #[property(get, set)]
        size_text: RefCell<String>,
        #[property(get, set)]
        modified_text: RefCell<String>,
        #[property(get, set)]
        attributes_text: RefCell<String>,
        /// Lit up after a change on disk.
        #[property(get, set)]
        changed: Cell<bool>,
        /// Pulsing while being written to.
        #[property(get, set)]
        writing: Cell<bool>,
        /// Which columns `changed` and `writing` light, see
        /// [`glow_columns`](super::glow_columns).
        #[property(get, set)]
        glow_columns: Cell<u32>,
        /// Preview of an image in the icons view, once made.
        #[property(get, set, nullable)]
        thumbnail: RefCell<Option<gtk::gdk::Texture>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for FileRow {
        const NAME: &'static str = "DcFileRow";
        type Type = super::FileRow;
    }

    #[glib::derived_properties]
    impl ObjectImpl for FileRow {}
}

glib::wrapper! {
    pub struct FileRow(ObjectSubclass<imp::FileRow>);
}

impl FileRow {
    pub fn new(item: &FileItem, tz: &TimeZone) -> Self {
        let entry = item.entry();
        let texts = RowTexts {
            name: format::name_column(item),
            full_name: format::full_name(item),
            file_name: entry.name.clone(),
            extension: item.extension().to_owned(),
            kind: if item.is_parent() {
                RowKind::Parent
            } else if item.is_directory_like() {
                RowKind::Directory
            } else if entry.kind == EntryKind::File && entry.mode & 0o111 != 0 {
                RowKind::Executable
            } else {
                RowKind::File
            },
            bold: entry.is_container(),
            link: matches!(entry.kind, EntryKind::Symlink { .. }),
        };
        let row: Self = glib::Object::builder().property("marked", item.is_selected()).build();
        row.update(item, tz);
        row.imp().texts.set(texts).expect("texts are set only here");
        row
    }

    pub fn texts(&self) -> &RowTexts {
        self.imp().texts.get().expect("texts are set in FileRow::new")
    }

    /// Shows `item` changed on disk: the same name, of the same kind.
    /// Returns the columns whose text changed ([`glow_columns`]).
    pub fn update(&self, item: &FileItem, tz: &TimeZone) -> u32 {
        let entry = item.entry();
        let attributes = if item.is_parent() { String::new() } else { format::attributes(entry.mode, entry.kind) };
        let mut changed = 0;
        if set_if_changed(self, "size-text", &self.size_text(), format::size_column(item)) {
            changed |= glow_columns::SIZE;
        }
        if set_if_changed(self, "modified-text", &self.modified_text(), format::modified(entry.modified, tz)) {
            changed |= glow_columns::MODIFIED;
        }
        if set_if_changed(self, "attributes-text", &self.attributes_text(), attributes) {
            changed |= glow_columns::ATTRIBUTES;
        }
        changed
    }

    /// The columns whose text differs from `other`, the same item before.
    pub fn differences(&self, other: &Self) -> u32 {
        let mut differ = 0;
        if self.size_text() != other.size_text() {
            differ |= glow_columns::SIZE;
        }
        if self.modified_text() != other.modified_text() {
            differ |= glow_columns::MODIFIED;
        }
        if self.attributes_text() != other.attributes_text() {
            differ |= glow_columns::ATTRIBUTES;
        }
        differ
    }

    pub fn glow(&self) -> Glow {
        if self.writing() {
            Glow::Writing
        } else if self.changed() {
            Glow::Changed
        } else {
            Glow::None
        }
    }

    /// Lights `columns` ([`glow_columns`]) with `glow`.
    pub fn set_glow(&self, glow: Glow, columns: u32) {
        if self.glow() != glow || self.glow_columns() != columns {
            // Off first: the animation starts anew on the columns now lit.
            self.set_writing(false);
            self.set_changed(false);
            self.set_glow_columns(columns);
            self.set_writing(glow == Glow::Writing);
            self.set_changed(glow == Glow::Changed);
        }
    }
}

/// Sets a text property only when it differs: a notification redraws the
/// bound label.
/// Sets `property` to `new` when it differs from `old`; whether it did.
fn set_if_changed(row: &FileRow, property: &str, old: &str, new: String) -> bool {
    let differs = old != new;
    if differs {
        glib::prelude::ObjectExt::set_property(row, property, new);
    }
    differs
}

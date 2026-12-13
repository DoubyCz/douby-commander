//! GUI independent core of Double Commander.
//!
//! Everything here can be tested without a display. The GUI only renders
//! the state kept in [`Panel`] and forwards user actions to it.

pub mod addons;
pub mod checksum;
pub mod command;
pub mod find;
pub mod format;
mod item;
pub mod keymap;
pub mod mask;
pub mod multi_rename;
mod panel;
pub mod path_input;
pub mod preview;
pub mod program;
pub mod properties;
pub mod quick_search;
mod sort;
pub mod source_bookmarks;
pub mod space;
pub mod startup;
pub mod stored_settings;

pub use item::FileItem;
pub use panel::{Activation, EntryUpdate, Panel, SelectionInfo, TargetScope};
pub use sort::{SortColumn, SortDirection, Sorting};

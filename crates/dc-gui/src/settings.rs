//! Options of the application.
//!
//! The defaults, and over them the options the user set while running, kept
//! in `~/.config/doubycmd/settings.toml` (`dc_core::stored_settings`; for
//! now "show hidden files"). The options dialog comes with the
//! configuration design.
//! Every option lives here, never as a loose constant in the code.

use std::path::PathBuf;

use dc_core::stored_settings::{StoredSettings, StoredSettingsError, keys};
use gtk::glib;

/// The file of the options the user set.
pub fn file() -> PathBuf {
    glib::user_config_dir().join("doubycmd").join("settings.toml")
}

/// Keeps "show hidden files" for the next run.
///
/// # Errors
/// When the file cannot be written (or is broken, then it is left alone).
pub fn store_show_hidden(show: bool) -> Result<(), StoredSettingsError> {
    StoredSettings::store_bool(&file(), keys::SHOW_HIDDEN, show)
}

#[derive(Debug, Clone)]
pub struct Settings {
    /// "Use trash" of the original (`gUseTrash`): F8 deletes into the trash,
    /// Shift+F8 permanently; when off, the other way round.
    pub use_trash: bool,
    /// A wave of the theme's accent color runs over the function key buttons
    /// when the application starts, to point them out. Skipped anyway when
    /// the system turns animations off.
    pub startup_wave: bool,
    /// "Show hidden/system files" of the original (`gShowSystemFiles`, off
    /// by default): names starting with a dot listed too, in both panels.
    /// Ctrl+. switches it while running.
    pub show_hidden: bool,
    /// "Show icons" of the original (`gShowIcons`): icons of the desktop's
    /// theme in front of the names, and in which style (see `file_icon.rs`).
    pub icons: IconStyle,
}

impl Default for Settings {
    fn default() -> Self {
        Self { use_trash: true, startup_wave: true, show_hidden: false, icons: IconStyle::Symbolic }
    }
}

impl Settings {
    /// The defaults with the options the user set over them. A file that
    /// cannot be read leaves the defaults (and is not overwritten later),
    /// the error says why.
    pub fn load() -> (Self, Option<StoredSettingsError>) {
        let mut settings = Self::default();
        match StoredSettings::load(&file()) {
            Ok(stored) => {
                if let Some(show) = stored.bool(keys::SHOW_HIDDEN) {
                    settings.show_hidden = show;
                }
                (settings, None)
            }
            Err(err) => (settings, Some(err)),
        }
    }
}

/// Icons in front of the names in the list and details views. The icons
/// view always shows the full-color ones: symbolic icons are drawn for
/// 16 px, at 128 px their strokes look clumsy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconStyle {
    /// Names only.
    None,
    /// One-color line icons in the color of the text, directories in the
    /// accent of the theme, as the file manager of Omarchy has them.
    Symbolic,
    /// The full-color icons of the theme.
    Colored,
}

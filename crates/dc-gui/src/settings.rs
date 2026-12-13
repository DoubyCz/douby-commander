//! Options of the application.
//!
//! The defaults, and over them the options the user set while running, kept
//! in `~/.config/doubycmd/settings.toml` (`dc_core::stored_settings`: "show
//! hidden files", the panels and the window as saved). The options dialog
//! comes with the configuration design; till then the file is edited by
//! hand (`[save_on_exit]`).
//! Every option lives here, never as a loose constant in the code.

use std::path::PathBuf;

use dc_core::startup::{Side, Startup};
use dc_core::stored_settings::{StoredSettings, StoredSettingsError, StoredValue, keys};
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

/// Keeps the directories of the panels and the active one for the next
/// run. A path that is no text (not UTF-8) cannot be in the file, the
/// panel then starts where it was saved before.
///
/// # Errors
/// When the file cannot be written (or is broken, then it is left alone).
pub fn store_panels(left: &std::path::Path, right: &std::path::Path, active: Side) -> Result<(), StoredSettingsError> {
    let path = |key, path: &std::path::Path| path.to_str().map(|path| (key, StoredValue::Text(path.to_owned())));
    let active = match active {
        Side::Left => "left",
        Side::Right => "right",
    };
    let values = [path(keys::LEFT_PATH, left), path(keys::RIGHT_PATH, right), Some((keys::ACTIVE_PANEL, StoredValue::Text(active.to_owned())))];
    StoredSettings::store(&file(), values.into_iter().flatten())
}

/// Keeps the window for the next run: maximized, or its size (left as
/// saved when the desktop gave the size: maximized, tiled, full screen),
/// and the share of the left panel.
///
/// # Errors
/// When the file cannot be written (or is broken, then it is left alone).
pub fn store_window(window: &SavedWindow) -> Result<(), StoredSettingsError> {
    let mut values = vec![(keys::WINDOW_MAXIMIZED, StoredValue::Bool(window.maximized))];
    if let Some((width, height)) = window.size {
        values.push((keys::WINDOW_WIDTH, StoredValue::Integer(i64::from(width))));
        values.push((keys::WINDOW_HEIGHT, StoredValue::Integer(i64::from(height))));
    }
    if let Some(splitter) = window.splitter {
        values.push((keys::SPLITTER, StoredValue::Integer(i64::from(splitter))));
    }
    StoredSettings::store(&file(), values)
}

/// What is saved also when the window closes, on by default as in the
/// original (`gSaveFolderTabs`, `gSaveWindowState`); `[save_on_exit]` in
/// the file turns it off. The menu items save anyway.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SaveOnExit {
    /// The directories of the panels ("Save Settings").
    pub panels: bool,
    /// The window ("Save Position").
    pub window: bool,
}

/// The window as saved ("Save Position").
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SavedWindow {
    pub maximized: bool,
    /// Width and height, when the window had a size of its own.
    pub size: Option<(i32, i32)>,
    /// The share of the left panel in hundredths of a percent.
    pub splitter: Option<u16>,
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
    /// What is saved also when the window closes.
    pub save_on_exit: SaveOnExit,
    /// Where the panels were saved, for the start.
    pub panels: Startup<PathBuf>,
    /// The window as saved, for the start.
    pub window: SavedWindow,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            use_trash: true,
            startup_wave: true,
            show_hidden: false,
            icons: IconStyle::Symbolic,
            save_on_exit: SaveOnExit { panels: true, window: true },
            panels: Startup { left: None, right: None, active: None, active_path: None },
            window: SavedWindow::default(),
        }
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
                if let Some(save) = stored.bool(keys::SAVE_PANELS_ON_EXIT) {
                    settings.save_on_exit.panels = save;
                }
                if let Some(save) = stored.bool(keys::SAVE_WINDOW_ON_EXIT) {
                    settings.save_on_exit.window = save;
                }
                let path = |key| stored.text(key).map(PathBuf::from).filter(|path| path.is_absolute());
                settings.panels.left = path(keys::LEFT_PATH);
                settings.panels.right = path(keys::RIGHT_PATH);
                settings.panels.active = match stored.text(keys::ACTIVE_PANEL) {
                    Some("left") => Some(Side::Left),
                    Some("right") => Some(Side::Right),
                    _ => None,
                };
                let dimension = |key| stored.integer(key).and_then(|value| i32::try_from(value).ok()).filter(|&value| value > 0);
                settings.window = SavedWindow {
                    maximized: stored.bool(keys::WINDOW_MAXIMIZED).unwrap_or(false),
                    size: dimension(keys::WINDOW_WIDTH).zip(dimension(keys::WINDOW_HEIGHT)),
                    splitter: stored
                        .integer(keys::SPLITTER)
                        .and_then(|value| u16::try_from(value).ok())
                        .filter(|&value| value <= 10_000),
                };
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

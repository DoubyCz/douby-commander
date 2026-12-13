//! Options the user chose, kept between runs in a TOML file
//! (`~/.config/doubycmd/settings.toml`).
//!
//! Only the keys the user set are in the file; every other option keeps
//! its default, which a newer version may change. Keys this version does
//! not know, and the user's own edits, survive a save: the file is read
//! again, the keys changed, written back.
//!
//! A key with a dot is in a section: `panels.left` is `left` in `[panels]`.

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// The keys of the file.
pub mod keys {
    /// "Show hidden/system files" (`cm_ShowSysFiles`, Ctrl+.).
    pub const SHOW_HIDDEN: &str = "show_hidden";
    /// The directories of the panels and the active one ("Save Settings",
    /// `cm_ConfigSaveSettings`): paths, and `left` or `right`.
    pub const LEFT_PATH: &str = "panels.left";
    pub const RIGHT_PATH: &str = "panels.right";
    pub const ACTIVE_PANEL: &str = "panels.active";
    /// The window ("Save Position", `cm_ConfigSavePos`): maximized, else
    /// its size; the share of the left panel in hundredths of a percent.
    pub const WINDOW_MAXIMIZED: &str = "window.maximized";
    pub const WINDOW_WIDTH: &str = "window.width";
    pub const WINDOW_HEIGHT: &str = "window.height";
    pub const SPLITTER: &str = "window.splitter";
    /// Both saved also when the window closes, as the original does by
    /// default (`gSaveFolderTabs`, `gSaveWindowState`); `false` only when
    /// asked for.
    pub const SAVE_PANELS_ON_EXIT: &str = "save_on_exit.panels";
    pub const SAVE_WINDOW_ON_EXIT: &str = "save_on_exit.window";
}

/// A value to store.
#[derive(Debug, Clone, PartialEq)]
pub enum StoredValue {
    Bool(bool),
    Integer(i64),
    Text(String),
}

impl From<StoredValue> for toml::Value {
    fn from(value: StoredValue) -> Self {
        match value {
            StoredValue::Bool(value) => Self::Boolean(value),
            StoredValue::Integer(value) => Self::Integer(value),
            StoredValue::Text(value) => Self::String(value),
        }
    }
}

/// The file could not be read, understood or written.
#[derive(Debug)]
pub struct StoredSettingsError {
    pub path: PathBuf,
    pub reason: String,
}

impl fmt::Display for StoredSettingsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.path.display(), self.reason)
    }
}

impl std::error::Error for StoredSettingsError {}

/// The options in the file.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct StoredSettings {
    table: toml::Table,
}

impl StoredSettings {
    /// The options in `path`, none when there is no such file.
    ///
    /// # Errors
    /// When the file is there but cannot be read or understood.
    pub fn load(path: &Path) -> Result<Self, StoredSettingsError> {
        let error = |reason: String| StoredSettingsError { path: path.to_owned(), reason };
        match fs::read_to_string(path) {
            Ok(text) => text.parse::<toml::Table>().map(|table| Self { table }).map_err(|err| error(err.to_string())),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(error(err.to_string())),
        }
    }

    /// The option `key`, when set.
    fn get(&self, key: &str) -> Option<&toml::Value> {
        let (sections, name) = key.rsplit_once('.').map_or((None, key), |(sections, name)| (Some(sections), name));
        let mut table = &self.table;
        for section in sections.into_iter().flat_map(|sections| sections.split('.')) {
            table = table.get(section)?.as_table()?;
        }
        table.get(name)
    }

    /// The option `key`, when set and a boolean.
    #[must_use]
    pub fn bool(&self, key: &str) -> Option<bool> {
        self.get(key).and_then(toml::Value::as_bool)
    }

    /// The option `key`, when set and a whole number.
    #[must_use]
    pub fn integer(&self, key: &str) -> Option<i64> {
        self.get(key).and_then(toml::Value::as_integer)
    }

    /// The option `key`, when set and a text.
    #[must_use]
    pub fn text(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(toml::Value::as_str)
    }

    /// Puts `value` at `key`, making its sections; a section that is not
    /// a table (edited by hand) becomes one.
    fn set(&mut self, key: &str, value: StoredValue) {
        let (sections, name) = key.rsplit_once('.').map_or((None, key), |(sections, name)| (Some(sections), name));
        let mut table = &mut self.table;
        for section in sections.into_iter().flat_map(|sections| sections.split('.')) {
            let entry = table.entry(section).or_insert_with(|| toml::Value::Table(toml::Table::new()));
            if !entry.is_table() {
                *entry = toml::Value::Table(toml::Table::new());
            }
            let toml::Value::Table(inner) = entry else { unreachable!("made a table just above") };
            table = inner;
        }
        table.insert(name.to_owned(), value.into());
    }

    /// Sets `key` in the file at `path`, see [`StoredSettings::store`].
    ///
    /// # Errors
    /// When the file cannot be read, understood or written; it stays as it was.
    pub fn store_bool(path: &Path, key: &str, value: bool) -> Result<(), StoredSettingsError> {
        Self::store(path, [(key, StoredValue::Bool(value))])
    }

    /// Sets the `values` in the file at `path`: read again, changed,
    /// written back whole or not at all (a new file renamed over the old
    /// one), its directory created when missing.
    ///
    /// # Errors
    /// When the file cannot be read, understood or written; it stays as it was.
    pub fn store<'a>(
        path: &Path,
        values: impl IntoIterator<Item = (&'a str, StoredValue)>,
    ) -> Result<(), StoredSettingsError> {
        let mut settings = Self::load(path)?;
        for (key, value) in values {
            settings.set(key, value);
        }
        let error = |reason: String| StoredSettingsError { path: path.to_owned(), reason };
        let text = toml::to_string_pretty(&settings.table).map_err(|err| error(err.to_string()))?;
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).map_err(|err| error(err.to_string()))?;
        }
        let new = path.with_extension("toml.new");
        fs::write(&new, text).and_then(|()| fs::rename(&new, path)).map_err(|err| error(err.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_file_has_no_options() {
        let dir = tempfile::tempdir().unwrap();
        let settings = StoredSettings::load(&dir.path().join("settings.toml")).unwrap();
        assert_eq!(settings.bool(keys::SHOW_HIDDEN), None);
    }

    #[test]
    fn a_stored_option_is_read_back_and_other_keys_survive() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("doubycmd").join("settings.toml");
        StoredSettings::store_bool(&path, keys::SHOW_HIDDEN, true).unwrap();
        assert_eq!(StoredSettings::load(&path).unwrap().bool(keys::SHOW_HIDDEN), Some(true));

        // A key of a newer version, or written by hand, stays.
        let text = fs::read_to_string(&path).unwrap() + "future_option = \"kept\"\n";
        fs::write(&path, text).unwrap();
        StoredSettings::store_bool(&path, keys::SHOW_HIDDEN, false).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("future_option = \"kept\""), "{text}");
        assert_eq!(StoredSettings::load(&path).unwrap().bool(keys::SHOW_HIDDEN), Some(false));
    }

    #[test]
    fn values_in_sections_are_stored_together_and_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        StoredSettings::store_bool(&path, keys::SHOW_HIDDEN, true).unwrap();
        StoredSettings::store(
            &path,
            [
                (keys::LEFT_PATH, StoredValue::Text("/home/jirka/Projekty".to_owned())),
                (keys::ACTIVE_PANEL, StoredValue::Text("right".to_owned())),
                (keys::WINDOW_WIDTH, StoredValue::Integer(1400)),
                (keys::WINDOW_MAXIMIZED, StoredValue::Bool(false)),
            ],
        )
        .unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("[panels]") && text.contains("[window]"), "{text}");
        let settings = StoredSettings::load(&path).unwrap();
        assert_eq!(settings.text(keys::LEFT_PATH), Some("/home/jirka/Projekty"));
        assert_eq!(settings.text(keys::ACTIVE_PANEL), Some("right"));
        assert_eq!(settings.integer(keys::WINDOW_WIDTH), Some(1400));
        assert_eq!(settings.bool(keys::WINDOW_MAXIMIZED), Some(false));
        assert_eq!(settings.bool(keys::SHOW_HIDDEN), Some(true));
        assert_eq!(settings.text(keys::RIGHT_PATH), None);
        // A section edited into a plain value becomes a section again.
        fs::write(&path, "panels = 1\n").unwrap();
        StoredSettings::store(&path, [(keys::RIGHT_PATH, StoredValue::Text("/tmp".to_owned()))]).unwrap();
        assert_eq!(StoredSettings::load(&path).unwrap().text(keys::RIGHT_PATH), Some("/tmp"));
    }

    #[test]
    fn a_broken_file_is_an_error_and_is_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        fs::write(&path, "show_hidden = ").unwrap();
        assert!(StoredSettings::load(&path).is_err());
        assert!(StoredSettings::store_bool(&path, keys::SHOW_HIDDEN, true).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "show_hidden = ");
    }
}

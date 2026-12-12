//! Options the user chose, kept between runs in a TOML file
//! (`~/.config/doubycmd/settings.toml`).
//!
//! Only the keys the user set are in the file; every other option keeps
//! its default, which a newer version may change. Keys this version does
//! not know, and the user's own edits, survive a save: the file is read
//! again, the one key changed, written back.

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// The keys of the file.
pub mod keys {
    /// "Show hidden/system files" (`cm_ShowSysFiles`, Ctrl+.).
    pub const SHOW_HIDDEN: &str = "show_hidden";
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

    /// The option `key`, when set and a boolean.
    #[must_use]
    pub fn bool(&self, key: &str) -> Option<bool> {
        self.table.get(key).and_then(toml::Value::as_bool)
    }

    /// Sets `key` in the file at `path`: read again, changed, written back
    /// whole or not at all (a new file renamed over the old one), its
    /// directory created when missing.
    ///
    /// # Errors
    /// When the file cannot be read, understood or written; it stays as it was.
    pub fn store_bool(path: &Path, key: &str, value: bool) -> Result<(), StoredSettingsError> {
        let mut settings = Self::load(path)?;
        settings.table.insert(key.to_owned(), toml::Value::Boolean(value));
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
    fn a_broken_file_is_an_error_and_is_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        fs::write(&path, "show_hidden = ").unwrap();
        assert!(StoredSettings::load(&path).is_err());
        assert!(StoredSettings::store_bool(&path, keys::SHOW_HIDDEN, true).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "show_hidden = ");
    }
}

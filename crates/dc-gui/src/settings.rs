//! Options of the application.
//!
//! For now only the defaults: loading, saving and the options dialog come
//! with the configuration design.
//! Every option lives here, never as a loose constant in the code.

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

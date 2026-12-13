//! Look of the application: the base style, and a palette from the desktop
//! theme that is followed live.
//!
//! - Light/dark mode and icons come from GTK itself (`color-scheme`,
//!   `gtk-theme`, `icon-theme`), which switches them in running apps.
//! - Widgets are libadwaita's, colored through its CSS variables
//!   (`--accent-bg-color`, `--window-bg-color`, ...). Our own colors are
//!   variables too (`--dc-*`) and default to libadwaita's, never to fixed
//!   values.
//! - A palette stylesheet sets these variables on `:root`. On Omarchy
//!   it is generated from the theme's colors by the template
//!   `extras/omarchy/doubycmd.css.tpl` on every theme change; its
//!   directory is watched and the stylesheet reloaded right away.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use gtk::prelude::*;
use gtk::{gdk, gio, glib};

/// Base style. Colors only through CSS variables: those of libadwaita
/// (`--accent-bg-color`, `--view-bg-color`, ...) and ours (`--dc-*`), which
/// default to libadwaita's. A palette redefines them on `:root`.
const BASE_CSS: &str = "
:root {
    --dc-marked-color: var(--red-3);
    --dc-cursor-bg-color: color-mix(in srgb, var(--accent-bg-color) 45%, var(--view-bg-color));
    --dc-cursor-fg-color: var(--view-fg-color);
    --dc-active-path-bg-color: var(--accent-bg-color);
    --dc-active-path-fg-color: var(--accent-fg-color);
    --dc-inactive-cursor-color: var(--accent-bg-color);
    --dc-current-drive-color: color-mix(in srgb, var(--accent-bg-color) 35%, transparent);
    --dc-menu-border-color: var(--accent-bg-color);
    --dc-menu-item-bg-color: color-mix(in srgb, var(--accent-bg-color) 30%, var(--popover-bg-color));
    --dc-wave-bg-color: var(--accent-bg-color);
    --dc-wave-fg-color: var(--accent-fg-color);
    --dc-changed-color: color-mix(in srgb, var(--accent-bg-color) 60%, transparent);
}

/* Startup wave over the function keys (function_bar.rs): a button with
   .dc-wave is shown inverted, the transition fades it in and out. */
.dc-function-bar button {
    transition: background-color 250ms ease-in-out, color 250ms ease-in-out;
}
/* .dc-held: lit while what the button started goes on (`FunctionBar::hold`):
   the quick view open, its dialog or progress window on screen. */
.dc-function-bar button.dc-wave,
.dc-function-bar button.dc-wave:disabled,
.dc-function-bar button.dc-held {
    background-image: none;
    background-color: var(--dc-wave-bg-color);
    color: var(--dc-wave-fg-color);
    /* Disabled buttons are dimmed; the wave lights all alike. */
    filter: none;
    opacity: 1;
}

.dc-path { padding: 2px 6px; }
.dc-active .dc-path { background: var(--dc-active-path-bg-color); color: var(--dc-active-path-fg-color); }
/* Editing the path (cm_EditPath): one frame laid over the path label, in
   its height (the label sets it), with the entry and at its right end the
   buttons (Go or Create and go, the cross) inside, parted by thin lines
   only. The frame is what the entry alone would look like focused, the
   parts inside have no frames of their own. The text starts where the
   label has it (6px: 1px border and 5px padding). */
.dc-path-frame {
    border: 1px solid var(--accent-bg-color);
    background-color: var(--view-bg-color);
}
.dc-path-frame > entry {
    min-height: 0;
    padding: 0 5px;
    margin: 0;
    border: none;
    border-radius: 0;
    background: none;
    box-shadow: none;
    outline: none;
}
.dc-path-frame > button {
    min-height: 0;
    padding: 0 10px;
    margin: 0;
    border: none;
    border-left: 1px solid color-mix(in srgb, currentColor 20%, transparent);
    border-radius: 0;
    background: none;
    box-shadow: none;
}
.dc-path-frame > button:hover { background-color: color-mix(in srgb, currentColor 10%, transparent); }
.dc-path-frame > button:active { background-color: color-mix(in srgb, currentColor 18%, transparent); }
/* The question whether to create the directories of a typed path: the
   ones to create in the accent, with a small mark saying so. */
.dc-new-directory { color: var(--accent-color); font-weight: bold; }
/* Those that cannot be created (no permission): key, struck through, in
   the error color. */
.dc-locked-directory { color: var(--error-color); }
.dc-new-badge {
    font-size: smaller;
    font-weight: normal;
    padding: 0 6px;
    border-radius: 9px;
    background-color: var(--accent-bg-color);
    color: var(--accent-fg-color);
}
.dc-panel columnview > listview > row:selected {
    background-color: var(--dc-cursor-bg-color);
    color: var(--dc-cursor-fg-color);
}
.dc-panel:not(.dc-active) columnview > listview > row:selected {
    background-color: transparent;
    color: inherit;
    box-shadow: inset 0 0 0 1px var(--dc-inactive-cursor-color);
}
/* The cursor is the highlighted row, as in the original. The focus ring of
   the GTK theme (accent colored and animated, so it trails behind the
   cursor) is not drawn on rows and cells. */
.dc-panel columnview > listview > row,
.dc-panel columnview > listview > row > cell {
    outline: none;
    transition: none;
}
/* List view: rows tight (padding as LIST_CELL_PADDING and
   LIST_CELL_SIDE_PADDING in panel_view.rs, which also sets the 20rem
   width), the cursor as in details. */
.dc-list-view > child {
    min-height: 0;
    padding: 1px 6px;
    margin: 0;
    border-radius: 0;
    outline: none;
    transition: none;
}
.dc-panel .dc-list-view > child:selected {
    background-color: var(--dc-cursor-bg-color);
    color: var(--dc-cursor-fg-color);
}
.dc-panel:not(.dc-active) .dc-list-view > child:selected {
    background-color: transparent;
    color: inherit;
    box-shadow: inset 0 0 0 1px var(--dc-inactive-cursor-color);
}
/* Icons view: the cursor and marks as in the other views. */
.dc-icon-view > child { padding: 6px; border-radius: 6px; outline: none; transition: none; }
.dc-panel .dc-icon-view > child:selected {
    background-color: var(--dc-cursor-bg-color);
    color: var(--dc-cursor-fg-color);
}
.dc-panel:not(.dc-active) .dc-icon-view > child:selected {
    background-color: transparent;
    color: inherit;
    box-shadow: inset 0 0 0 1px var(--dc-inactive-cursor-color);
}
/* Renaming in place: an entry the size of the name it covers, opaque:
   in details it covers the extension column too, which must not show
   through (the name with its extension is in the entry). */
entry.dc-rename {
    min-height: 0;
    padding: 0 4px;
    border-radius: 0;
    background-color: var(--view-bg-color);
    background-image: none;
}
/* The arrow of the sort column, in both headers, in the accent. */
.dc-panel columnview > header > button sort-indicator { color: var(--accent-bg-color); }
.dc-marked { color: var(--dc-marked-color); }
/* A change on disk (watcher.rs): a changed item lights up and fades, one
   being written pulses until the writing is over. GTK runs the animation,
   the program only switches the class. In details the padding of the
   cells is in their labels, so the light fills the row without gaps. */
@keyframes dc-changed {
    from { background-color: var(--dc-changed-color); }
    to { background-color: transparent; }
}
.dc-changed { animation: dc-changed 1200ms ease-out; }
/* Pulsing to the beat of the panel (.dc-pulse, panel_view.rs), so that
   all cells of a row being written are lit at once. */
.dc-writing { transition: background-color 450ms ease-in-out; }
.dc-pulse .dc-writing { background-color: var(--dc-changed-color); }
.dc-panel columnview > listview > row > cell { padding: 0; }
.dc-panel columnview > listview > row > cell > label,
.dc-panel columnview > listview > row > cell > .dc-name-cell { padding: 2px 6px; }
/* Icons (file_icon.rs): symbolic ones in the color of the text,
   directories in the accent, on the cursor in the cursor's text (the
   accent would vanish in it). The emblem of a link stays readable over
   the icon on a background of its own. */
.dc-folder-icon { color: var(--accent-color); }
.dc-panel.dc-active row:selected .dc-folder-icon,
.dc-panel.dc-active .dc-list-view > child:selected .dc-folder-icon,
.dc-panel.dc-active .dc-icon-view > child:selected .dc-folder-icon { color: inherit; }
.dc-link-emblem { background-color: var(--view-bg-color); border-radius: 2px; }
/* A menu dropped from the menu bar hangs from its item: sharp corner there,
   framed in the accent. */
menubar > item > popover > contents {
    border-top-left-radius: 0;
    border: 1px solid var(--dc-menu-border-color);
}
/* The open or hovered menu bar item: tinted, no underline. */
menubar > item:hover,
menubar > item:selected,
menubar > item.active,
menubar > item:focus-visible {
    background-color: var(--dc-menu-item-bg-color);
    color: var(--window-fg-color);
    box-shadow: none;
}
.dc-status { padding: 2px 6px; }
.dc-bar button { padding: 2px 4px; min-height: 0; }
.dc-current-drive { background: var(--dc-current-drive-color); }
/* Source bookmarks in the bar above a panel: bold, in the accent. */
.dc-source-bookmark { color: var(--accent-color); font-weight: bold; }
/* Drag and drop: the directory row or the panel a drop goes into. */
.dc-drop-target { background: var(--dc-current-drive-color); border-radius: 4px; }
.dc-drop-panel { box-shadow: inset 0 0 0 2px var(--accent-bg-color); }
/* Under the pointer in a drag of several items: how many. */
.dc-drag-count {
  padding: 4px 10px; border-radius: 6px;
  background: var(--accent-bg-color); color: var(--accent-fg-color);
}
/* The speed graph of the progress window draws in its color (`speed_graph.rs`). */
.dc-speed-graph { color: var(--accent-bg-color); }
.dc-speed-graph-text { font-size: smaller; }
/* Opening a source: the loader, then the failure, on a card over the panel's files. */
.dc-card { padding: 24px 32px; border-radius: 12px; background: var(--popover-bg-color); box-shadow: 0 2px 8px rgba(0, 0, 0, 0.4); }
.dc-card spinner { min-width: 32px; min-height: 32px; }
.dc-card-message { font-weight: bold; }
.dc-card-warning { color: var(--warning-color); }
/* Highlighted, the accent text would sink into the accent background. */
.dc-source-bookmark.dc-current-drive { color: var(--window-fg-color); }
.dc-tab { padding: 2px 10px; border-radius: 4px 4px 0 0; background: color-mix(in srgb, currentColor 8%, transparent); }
.dc-active .dc-tab { background: var(--dc-current-drive-color); }
/* A checksum file in the quick view (`checksum_view.rs`): checked, a quiet
   badge in the theme's green; not matching, a loud warning, the verdict on
   a grey card with a big mark in its red (Jirka: not the accent under it).
   Loud and quiet differ in shape too: a theme of one color (Hackerman) has
   a green red. */
.dc-checksum { padding: 12px; }
.dc-checksum-banner { padding: 12px; border-radius: 12px; }
.dc-checksum-icon { -gtk-icon-size: 48px; }
.dc-checksum-title { font-weight: bold; font-size: larger; }
.dc-checksum-banner.dc-checksum-checked .dc-checksum-icon,
.dc-checksum-banner.dc-checksum-checked .dc-checksum-title { color: var(--success-bg-color); }
.dc-checksum-banner.dc-checksum-failed { background: color-mix(in srgb, var(--view-fg-color) 14%, var(--view-bg-color)); }
.dc-checksum-banner.dc-checksum-failed .dc-checksum-icon { -gtk-icon-size: 64px; color: var(--error-bg-color); }
.dc-checksum-banner.dc-checksum-failed .dc-checksum-title { font-size: x-large; }
.dc-checksum-row { padding: 2px 4px; }
.dc-checksum-bad { color: var(--error-bg-color); font-weight: bold; }
.dc-checksum-summary { font-weight: bold; }
/* The map of a directory's space in the quick view (`space_view.rs`): it
   draws in the accent (its color), the names in the text's. */
.dc-space { padding: 12px; }
.dc-space-title { font-weight: bold; }
.dc-space-map { color: var(--accent-bg-color); }
/* A page of a document in the quick view, on its own sheet. */
.dc-page { background: white; box-shadow: 0 1px 4px rgba(0, 0, 0, 0.4); }
/* The queue of add-ons above the function keys: a strip in the accent. */
.dc-addons-bar { padding: 3px 0; background: color-mix(in srgb, var(--accent-bg-color) 22%, transparent); }
";

/// Name of the palette stylesheet the Omarchy template produces.
const PALETTE_FILE: &str = "doubycmd.css";

/// The same template, built in: used when the user has not installed it in
/// Omarchy, so the application follows the theme without any setup.
const PALETTE_TEMPLATE: &str = include_str!("../../../extras/omarchy/doubycmd.css.tpl");

/// Wait after the first change before reloading: a theme switch replaces a
/// whole directory, which comes as a burst of events.
const RELOAD_DELAY: Duration = Duration::from_millis(300);

/// Keeps the palette provider and the directory monitor alive.
struct Palette {
    provider: gtk::CssProvider,
    theme_dir: PathBuf,
    _monitor: Option<gio::FileMonitor>,
    reload_pending: bool,
    /// Terminal colors of the theme, read when first asked for.
    terminal: Option<TerminalColors>,
    terminal_read: bool,
}

/// Told about a new theme; returns `false` when no longer interested.
type ThemeListener = Box<dyn Fn() -> bool>;

thread_local! {
    static PALETTE: RefCell<Option<Palette>> = const { RefCell::new(None) };
    static LISTENERS: RefCell<Vec<ThemeListener>> = const { RefCell::new(Vec::new()) };
}

/// Colors of a terminal, as the theme gives them to the desktop's terminals
/// (`color0` to `color15`, foreground, background, cursor, selection).
#[derive(Debug, Clone)]
pub struct TerminalColors {
    pub foreground: gdk::RGBA,
    pub background: gdk::RGBA,
    pub palette: Vec<gdk::RGBA>,
    pub cursor: Option<gdk::RGBA>,
    pub selection_background: Option<gdk::RGBA>,
    pub selection_foreground: Option<gdk::RGBA>,
}

impl TerminalColors {
    fn from_theme(colors: &HashMap<String, String>) -> Option<Self> {
        let color = |key: &str| colors.get(key).and_then(|value| gdk::RGBA::parse(value.as_str()).ok());
        let palette: Vec<gdk::RGBA> = (0..16).map(|index| color(&format!("color{index}"))).collect::<Option<_>>()?;
        Some(Self {
            foreground: color("foreground")?,
            background: color("background")?,
            palette,
            cursor: color("cursor"),
            selection_background: color("selection_background"),
            selection_foreground: color("selection_foreground"),
        })
    }
}

/// Terminal colors of the Omarchy theme; `None` without Omarchy.
pub fn terminal_colors() -> Option<TerminalColors> {
    PALETTE.with_borrow_mut(|slot| {
        let palette = slot.as_mut()?;
        if !palette.terminal_read {
            palette.terminal_read = true;
            palette.terminal =
                theme_colors(&palette.theme_dir.join("colors.toml")).and_then(|colors| TerminalColors::from_theme(&colors));
        }
        palette.terminal.clone()
    })
}

/// `callback` runs after every theme change, until it returns `false`.
pub fn connect_changed(callback: impl Fn() -> bool + 'static) {
    LISTENERS.with_borrow_mut(|listeners| listeners.push(Box::new(callback)));
}

fn notify_listeners() {
    // Taken out while they run: a listener may ask for the colors or connect anew.
    let mut listeners = LISTENERS.take();
    listeners.retain(|listener| listener());
    LISTENERS.with_borrow_mut(|added| listeners.append(added));
    LISTENERS.set(listeners);
}

/// Installs the base style and the followed palette for `display`.
pub fn install(display: &gdk::Display) {
    let base = gtk::CssProvider::new();
    base.load_from_string(BASE_CSS);
    gtk::style_context_add_provider_for_display(display, &base, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);

    let Some(theme_dir) = omarchy_theme_dir() else { return };
    let provider = gtk::CssProvider::new();
    // Above the base style, below the user's own gtk.css.
    gtk::style_context_add_provider_for_display(display, &provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 1);

    // Omarchy swaps the whole theme directory, so its parent is watched.
    let monitor = theme_dir
        .parent()
        .and_then(|parent| gio::File::for_path(parent).monitor_directory(gio::FileMonitorFlags::WATCH_MOVES, None::<&gio::Cancellable>).ok());
    if let Some(monitor) = &monitor {
        monitor.connect_changed(|_, _, _, _| schedule_reload());
    }

    let palette = Palette { provider, theme_dir, _monitor: monitor, reload_pending: false, terminal: None, terminal_read: false };
    load(&palette);
    PALETTE.with_borrow_mut(|slot| *slot = Some(palette));
}

fn schedule_reload() {
    let already = PALETTE.with_borrow_mut(|slot| match slot {
        Some(palette) => std::mem::replace(&mut palette.reload_pending, true),
        None => true,
    });
    if already {
        return;
    }
    glib::timeout_add_local_once(RELOAD_DELAY, || {
        PALETTE.with_borrow_mut(|slot| {
            if let Some(palette) = slot {
                palette.reload_pending = false;
                palette.terminal_read = false;
                load(palette);
            }
        });
        notify_listeners();
    });
}

/// Loads the palette: the stylesheet Omarchy rendered from the user's
/// template if there is one, else the built-in template filled with the
/// theme's colors; nothing (the GTK theme's colors) without a theme.
fn load(palette: &Palette) {
    let rendered = palette.theme_dir.join(PALETTE_FILE);
    if rendered.is_file() {
        palette.provider.load_from_path(&rendered);
        return;
    }
    match theme_colors(&palette.theme_dir.join("colors.toml")) {
        Some(colors) => palette.provider.load_from_string(&render(PALETTE_TEMPLATE, &colors)),
        None => palette.provider.load_from_string(""),
    }
}

/// Colors of the theme with everything Omarchy derives from them (aliases,
/// shades), from Omarchy's own resolver, so the result equals what its
/// template rendering would produce.
fn theme_colors(colors_file: &Path) -> Option<HashMap<String, String>> {
    if !colors_file.is_file() {
        return None;
    }
    let output =
        Command::new("omarchy-theme-color").arg("--file").arg(colors_file).arg("--all").output().ok()?;
    output.status.success().then(|| parse_color_list(&String::from_utf8_lossy(&output.stdout)))
}

/// `key<TAB>value` lines of `omarchy-theme-color --all`.
fn parse_color_list(text: &str) -> HashMap<String, String> {
    text.lines()
        .filter_map(|line| line.split_once('\t'))
        .map(|(key, value)| (key.trim().to_owned(), value.trim().to_owned()))
        .collect()
}

/// Fills `{{ key }}` and `{{ mix first second 30% }}` placeholders as
/// Omarchy's `omarchy-theme-set-templates` does. Unknown ones stay as they
/// are; GTK then skips that declaration.
fn render(template: &str, colors: &HashMap<String, String>) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        let Some(length) = rest[start..].find("}}") else { break };
        let token = &rest[start + 2..start + length];
        out.push_str(&rest[..start]);
        match fill_token(token.trim(), colors) {
            Some(value) => out.push_str(&value),
            None => out.push_str(&rest[start..start + length + 2]),
        }
        rest = &rest[start + length + 2..];
    }
    out.push_str(rest);
    out
}

fn fill_token(token: &str, colors: &HashMap<String, String>) -> Option<String> {
    let words: Vec<&str> = token.split_whitespace().collect();
    match words.as_slice() {
        ["mix", first, second, amount] => mix(colors.get(*first)?, colors.get(*second)?, amount),
        [key] => colors.get(*key).cloned(),
        _ => None,
    }
}

/// `first` blended towards `second` by `amount` (`30%` or `0.3`), rounded
/// as Omarchy's `mix_color`.
fn mix(first: &str, second: &str, amount: &str) -> Option<String> {
    let amount = if let Some(percent) = amount.strip_suffix('%') {
        percent.parse::<f64>().ok()? / 100.0
    } else {
        let value = amount.parse::<f64>().ok()?;
        if value > 1.0 { value / 100.0 } else { value }
    }
    .clamp(0.0, 1.0);
    let (a, b) = (rgb(first)?, rgb(second)?);
    let channel = |i: usize| {
        let value = f64::from(a[i]) * (1.0 - amount) + f64::from(b[i]) * amount + 0.5;
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a blend of two bytes stays in 0..=255")]
        let value = value.floor() as u8;
        value
    };
    Some(format!("#{:02x}{:02x}{:02x}", channel(0), channel(1), channel(2)))
}

fn rgb(hex: &str) -> Option<[u8; 3]> {
    let hex = hex.strip_prefix('#')?;
    if hex.len() < 6 {
        return None;
    }
    let byte = |i: usize| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok();
    Some([byte(0)?, byte(2)?, byte(4)?])
}

/// `~/.local/state/omarchy/current/theme`, where Omarchy renders its theme
/// templates; `None` when Omarchy is not there.
fn omarchy_theme_dir() -> Option<PathBuf> {
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| glib::home_dir().join(".local/state"));
    let current = state.join("omarchy/current");
    current.is_dir().then(|| current.join("theme"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn colors() -> HashMap<String, String> {
        parse_color_list("accent\t#f38d70\nbackground\t#2c2525\nforeground\t#fff1f3\nred\t#fd6883\n")
    }

    #[test]
    fn fills_keys_and_mixes_like_omarchy() {
        let css = render("a {{ accent }}; b {{ mix background accent 30% }}; c {{ mix background foreground 0.15 }}", &colors());
        // Values from Omarchy's own mix_color for the same input.
        assert_eq!(css, "a #f38d70; b #68443c; c #4c4444");
    }

    #[test]
    fn unknown_placeholders_stay() {
        assert_eq!(render("x {{ nothing }} {{ mix accent nothing 5% }}", &colors()), "x {{ nothing }} {{ mix accent nothing 5% }}");
    }

    #[test]
    fn built_in_template_is_fully_filled_by_a_real_theme() {
        let Some(colors) = theme_colors(Path::new("/usr/share/omarchy/themes/tokyo-night/colors.toml")) else {
            return; // Not on Omarchy.
        };
        assert!(!render(PALETTE_TEMPLATE, &colors).contains("{{"));
    }
}

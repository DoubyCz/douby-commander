//! A directory in the quick view: what it is at once, then, once the
//! cursor rests on it, a map of what takes its space (as `SpaceMonger`
//! drew it, `dc_core::space`): directories as frames with their name on
//! top and their content inside, each item as large as its share.
//!
//! The scan runs in a worker thread and the map grows as it goes. Another
//! item shown, or the quick view closed, stops it on the spot: nobody
//! waits for that map any more. Finished maps are kept while the quick
//! view is open, coming back is instant.
//!
//! The mouse: an item under it is told in the line below the map; a click
//! on a directory zooms into it, the right button back out. The keys stay
//! with the panel, as everywhere in the quick view.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use dc_core::format;
use dc_core::space::{self, Kind, Node, Progress, Rect};
use dc_i18n::{fill, gettext, ngettext, plural_count};
use gtk::glib;
use gtk::prelude::*;
use jiff::tz::TimeZone;

/// How long the cursor rests on a directory before its scan starts (moving
/// through a list with the arrows scans nothing).
const SCAN_DELAY: Duration = Duration::from_millis(500);

/// How often a running scan shows what it found.
const SCAN_TICK: Duration = Duration::from_millis(200);

/// A directory on the map gets a frame with its name above its content
/// when it is at least this large, else it is one block.
const FRAME_MIN_WIDTH: f64 = 48.0;
const FRAME_MIN_HEIGHT: f64 = 36.0;
/// Height of the name of a framed directory.
const HEADER: f64 = 13.0;
/// The names on the map are this much of the theme's font: more fit.
const FONT_SCALE: f64 = 0.8;
/// A block shows its name when it is at least this large...
const LABEL_MIN_WIDTH: f64 = 24.0;
const LABEL_MIN_HEIGHT: f64 = 12.0;
/// ...and only so much of it that this many characters are left, else
/// none (a name cut to "m… 3d" says nothing; the tooltip has it whole).
const LABEL_MIN_CHARS: usize = 5;
/// Smaller than this, nothing is drawn (it shows as its parent).
const VISIBLE: f64 = 2.0;

/// A rectangle drawn last time, for the mouse: which node it is, by the
/// indices of the children leading to it from the shown root.
struct Hit {
    rect: Rect,
    path: Vec<usize>,
}

pub struct SpaceView {
    root: gtk::Box,
    title: gtk::Label,
    info: gtk::Label,
    area: gtk::DrawingArea,
    /// Under the map: the item under the mouse, or how the scan goes.
    status: gtk::Label,
    /// The directory shown and what was found in it so far.
    dir: RefCell<Option<PathBuf>>,
    tree: RefCell<Option<Node>>,
    /// The node shown as the whole map: indices from the root.
    zoom: RefCell<Vec<usize>>,
    hits: RefCell<Vec<Hit>>,
    hovered: RefCell<Option<Vec<usize>>>,
    scanning: Cell<bool>,
    /// Finished maps, while the quick view is open.
    done: RefCell<HashMap<PathBuf, Node>>,
    /// Stops the scan of what was shown before.
    cancel: RefCell<Arc<AtomicBool>>,
    /// Raised by every new item shown: results for older ones are dropped.
    generation: Cell<u64>,
    tz: TimeZone,
    this: Weak<Self>,
}

impl SpaceView {
    pub fn new() -> Rc<Self> {
        let icon = gtk::Image::from_icon_name("folder");
        icon.set_pixel_size(32);
        let title = gtk::Label::builder().xalign(0.0).ellipsize(gtk::pango::EllipsizeMode::Middle).build();
        title.add_css_class("dc-space-title");
        let info = gtk::Label::builder().xalign(0.0).ellipsize(gtk::pango::EllipsizeMode::End).build();
        info.add_css_class("dim-label");
        let texts = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(2).hexpand(true).build();
        texts.append(&title);
        texts.append(&info);
        let head = gtk::Box::builder().spacing(10).build();
        head.append(&icon);
        head.append(&texts);
        let area = gtk::DrawingArea::builder().vexpand(true).hexpand(true).build();
        area.add_css_class("dc-space-map");
        let status = gtk::Label::builder().xalign(0.0).ellipsize(gtk::pango::EllipsizeMode::Middle).build();
        let root = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(8).build();
        root.add_css_class("dc-space");
        root.append(&head);
        root.append(&area);
        root.append(&status);

        let view = Rc::new_cyclic(|this| Self {
            root,
            title,
            info,
            area,
            status,
            dir: RefCell::default(),
            tree: RefCell::default(),
            zoom: RefCell::default(),
            hits: RefCell::default(),
            hovered: RefCell::default(),
            scanning: Cell::new(false),
            done: RefCell::default(),
            cancel: RefCell::default(),
            generation: Cell::new(0),
            tz: TimeZone::system(),
            this: this.clone(),
        });
        view.connect_area();
        view
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.root
    }

    /// Nothing shown, a scan on its way stopped.
    pub fn clear(&self) {
        self.generation.set(self.generation.get() + 1);
        self.cancel.borrow().store(true, Ordering::Relaxed);
        self.scanning.set(false);
        self.dir.replace(None);
        self.tree.replace(None);
        self.zoom.borrow_mut().clear();
        self.hovered.replace(None);
        self.hits.borrow_mut().clear();
        self.area.queue_draw();
    }

    /// The quick view closed: the maps kept go too.
    pub fn forget(&self) {
        self.clear();
        self.done.borrow_mut().clear();
    }

    /// Shows the directory `path`: what it is at once, its map once the
    /// cursor rested on it a moment (or at once, when mapped before).
    pub fn show(&self, path: &Path) {
        self.clear();
        self.dir.replace(Some(path.to_owned()));
        self.title.set_text(&path.file_name().map_or_else(|| path.display().to_string(), |name| name.to_string_lossy().into_owned()));
        self.info.set_text("");
        self.status.set_text("");
        let generation = self.generation.get();
        let weak = self.this.clone();
        let asked = path.to_owned();
        glib::spawn_future_local(async move {
            let read = asked.clone();
            let about = gtk::gio::spawn_blocking(move || about(&read)).await.ok().flatten();
            let Some(view) = weak.upgrade() else { return };
            if view.generation.get() == generation
                && let Some((items, modified)) = about
            {
                let count = fill(&ngettext("{count} item", "{count} items", plural_count(items)), &[("count", &items)]);
                let date = format::modified(modified, &view.tz);
                view.info.set_text(&format!("{count} · {date}"));
            }
        });
        if let Some(tree) = self.done.borrow().get(path) {
            self.tree.replace(Some(tree.clone()));
            self.show_total(false);
            self.area.queue_draw();
            return;
        }
        let weak = self.this.clone();
        glib::timeout_add_local_once(SCAN_DELAY, move || {
            if let Some(view) = weak.upgrade()
                && view.generation.get() == generation
            {
                view.scan();
            }
        });
    }

    /// Scans the directory shown in a worker thread; what it finds comes
    /// to the map every tick.
    fn scan(&self) {
        let Some(dir) = self.dir.borrow().clone() else { return };
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel.replace(Arc::clone(&cancel)).store(true, Ordering::Relaxed);
        let progress = Arc::new(Progress::default());
        let (sender, found) = mpsc::channel();
        let worker_dir = dir.clone();
        let worker_progress = Arc::clone(&progress);
        std::thread::spawn(move || {
            // Each item right under the directory as it is done; the end
            // (or nothing: stopped, unreadable) when the channel closes.
            let _ = space::scan(&worker_dir, &cancel, &worker_progress, |node| {
                let _ = sender.send(node);
            });
        });
        let name = dir.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        self.tree.replace(Some(Node { name, size: 0, kind: Kind::Directory, children: Vec::new() }));
        self.scanning.set(true);
        self.show_total(true);
        let generation = self.generation.get();
        let weak = self.this.clone();
        glib::timeout_add_local(SCAN_TICK, move || {
            let Some(view) = weak.upgrade() else { return glib::ControlFlow::Break };
            if view.generation.get() != generation {
                return glib::ControlFlow::Break;
            }
            let mut finished = false;
            {
                let mut tree = view.tree.borrow_mut();
                let Some(tree) = tree.as_mut() else { return glib::ControlFlow::Break };
                loop {
                    match found.try_recv() {
                        Ok(node) => {
                            tree.size += node.size;
                            tree.children.push(node);
                        }
                        Err(mpsc::TryRecvError::Empty) => break,
                        Err(mpsc::TryRecvError::Disconnected) => {
                            finished = true;
                            break;
                        }
                    }
                }
                let total = tree.size;
                space::prune(&mut tree.children, total);
            }
            // The items moved: the one outlined is found again by the mouse.
            view.hovered.replace(None);
            view.scanning.set(!finished);
            view.show_total(!finished);
            if !finished && view.hovered.borrow().is_none() {
                let files = progress.files.load(Ordering::Relaxed);
                view.status.set_text(&fill(
                    &ngettext(
                        "Mapping: {count} file, {size}",
                        "Mapping: {count} files, {size}",
                        plural_count(usize::try_from(files).unwrap_or(usize::MAX)),
                    ),
                    &[("count", &files), ("size", &format::size(progress.bytes.load(Ordering::Relaxed)))],
                ));
            }
            view.area.queue_draw();
            if finished {
                if let (Some(dir), Some(tree)) = (view.dir.borrow().clone(), view.tree.borrow().clone()) {
                    view.done.borrow_mut().insert(dir, tree);
                }
                if view.hovered.borrow().is_none() {
                    view.status.set_text("");
                }
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
    }

    /// The size of the directory, as far as known.
    fn show_total(&self, scanning: bool) {
        let size = self.tree.borrow().as_ref().map_or(0, |tree| tree.size);
        let text = if scanning {
            fill(&gettext("{size} so far..."), &[("size", &format::size(size))])
        } else {
            format::size(size)
        };
        let title = self.dir.borrow().as_ref().map(|dir| dir.file_name().map_or_else(|| dir.display().to_string(), |name| name.to_string_lossy().into_owned())).unwrap_or_default();
        self.title.set_text(&format!("{title} · {text}"));
    }

    fn connect_area(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.area.set_draw_func(move |area, cairo, width, height| {
            if let Some(view) = weak.upgrade() {
                view.draw(area, cairo, f64::from(width), f64::from(height));
            }
        });

        let motion = gtk::EventControllerMotion::new();
        let weak = Rc::downgrade(self);
        motion.connect_motion(move |_, x, y| {
            if let Some(view) = weak.upgrade() {
                view.hover(view.hit(x, y));
            }
        });
        let weak = Rc::downgrade(self);
        motion.connect_leave(move |_| {
            if let Some(view) = weak.upgrade() {
                view.hover(None);
            }
        });
        self.area.add_controller(motion);

        // The whole name, which the map may not have room for.
        self.area.set_has_tooltip(true);
        let weak = Rc::downgrade(self);
        self.area.connect_query_tooltip(move |_, x, y, _, tooltip| {
            let Some(view) = weak.upgrade() else { return false };
            let Some(text) = view.hit(f64::from(x), f64::from(y)).and_then(|path| view.tooltip(&path)) else { return false };
            tooltip.set_text(Some(&text));
            true
        });

        // Left: into a directory; right: back out.
        let click = gtk::GestureClick::builder().button(0).build();
        let weak = Rc::downgrade(self);
        click.connect_pressed(move |click, _, x, y| {
            let Some(view) = weak.upgrade() else { return };
            // While scanning, the items still change places as they grow.
            if view.scanning.get() {
                return;
            }
            if click.current_button() == gtk::gdk::BUTTON_SECONDARY {
                view.zoom.borrow_mut().pop();
            } else if let Some(path) = view.hit(x, y) {
                let is_directory = view.with_node(&path, Node::is_directory).unwrap_or(false);
                // The directory clicked, or the one the clicked item is in.
                let directory = if is_directory { path } else { path[..path.len().saturating_sub(1)].to_vec() };
                if !directory.is_empty() {
                    view.zoom.borrow_mut().extend(directory);
                }
            }
            view.hovered.replace(None);
            view.area.queue_draw();
        });
        self.area.add_controller(click);
    }

    /// The item under the mouse, outlined and told below the map.
    fn hover(&self, path: Option<Vec<usize>>) {
        if *self.hovered.borrow() == path {
            return;
        }
        let text = path.as_ref().and_then(|path| self.describe(path)).unwrap_or_default();
        self.hovered.replace(path);
        if !self.scanning.get() || !text.is_empty() {
            self.status.set_text(&text);
        }
        self.area.queue_draw();
    }

    /// "a/b/c.iso · 4.2 G", for the item at `path` from the shown root.
    fn describe(&self, path: &[usize]) -> Option<String> {
        let tree = self.tree.borrow();
        let mut node = zoomed(tree.as_ref()?, &self.zoom.borrow())?;
        let mut names: Vec<String> = Vec::new();
        for &index in path {
            node = node.children.get(index)?;
            names.push(match node.kind {
                Kind::Rest(count) => rest_name(count),
                _ => node.name.clone(),
            });
        }
        Some(format!("{} · {}", names.join("/"), format::size(node.size)))
    }

    /// The item at `path` for its tooltip: its name, its size and, of a
    /// directory, what is in it; below, where it is.
    fn tooltip(&self, path: &[usize]) -> Option<String> {
        let tree = self.tree.borrow();
        let mut node = zoomed(tree.as_ref()?, &self.zoom.borrow())?;
        let mut names: Vec<String> = Vec::new();
        for &index in path {
            node = node.children.get(index)?;
            names.push(node.name.clone());
        }
        let size = format::size(node.size);
        let headline = match node.kind {
            Kind::Rest(count) => format!("{} · {size}", rest_name(count)),
            Kind::File => format!("{} · {size}", node.name),
            Kind::Directory => {
                let count = node.children.iter().map(|child| if let Kind::Rest(count) = child.kind { count } else { 1 }).sum::<u64>();
                let items = fill(&ngettext("{count} item", "{count} items", plural_count(usize::try_from(count).unwrap_or(usize::MAX))), &[("count", &count)]);
                format!("{} · {size} · {items}", node.name)
            }
        };
        names.pop();
        Some(if names.is_empty() { headline } else { format!("{headline}\n{}", names.join("/")) })
    }

    fn with_node<T>(&self, path: &[usize], read: impl FnOnce(&Node) -> T) -> Option<T> {
        let tree = self.tree.borrow();
        let mut node = zoomed(tree.as_ref()?, &self.zoom.borrow())?;
        for &index in path {
            node = node.children.get(index)?;
        }
        Some(read(node))
    }

    /// The innermost item drawn at `x`, `y`.
    fn hit(&self, x: f64, y: f64) -> Option<Vec<usize>> {
        self.hits
            .borrow()
            .iter()
            .rev()
            .find(|hit| x >= hit.rect.x && x < hit.rect.x + hit.rect.width && y >= hit.rect.y && y < hit.rect.y + hit.rect.height)
            .map(|hit| hit.path.clone())
    }

    fn draw(&self, area: &gtk::DrawingArea, cairo: &gtk::cairo::Context, width: f64, height: f64) {
        let mut hits = Vec::new();
        let tree = self.tree.borrow();
        let zoom = self.zoom.borrow();
        if let Some(node) = tree.as_ref().and_then(|tree| zoomed(tree, &zoom)) {
            let colors = Colors::of(area);
            let painter = Painter { cairo, colors: &colors, area, font: small_font(area) };
            let whole = Rect { x: 0.0, y: 0.0, width, height };
            painter.children(node, whole, 0, &mut Vec::new(), &mut hits);
            if let Some(hovered) = self.hovered.borrow().as_ref()
                && let Some(hit) = hits.iter().find(|hit| &hit.path == hovered)
            {
                painter.outline(hit.rect);
            }
        }
        self.hits.replace(hits);
    }
}

/// The font of the theme at [`FONT_SCALE`] of its size.
fn small_font(area: &gtk::DrawingArea) -> gtk::pango::FontDescription {
    let mut font = area.pango_context().font_description().unwrap_or_default();
    #[expect(clippy::cast_possible_truncation, reason = "a font size")]
    let size = (f64::from(font.size()) * FONT_SCALE) as i32;
    if font.is_size_absolute() {
        font.set_absolute_size(f64::from(size));
    } else {
        font.set_size(size);
    }
    font
}

/// "123 small items": what the items taken together are called.
fn rest_name(count: u64) -> String {
    fill(&ngettext("{count} small item", "{count} small items", plural_count(usize::try_from(count).unwrap_or(usize::MAX))), &[("count", &count)])
}

/// The node `zoom` leads to from `tree`.
fn zoomed<'a>(tree: &'a Node, zoom: &[usize]) -> Option<&'a Node> {
    zoom.iter().try_fold(tree, |node, &index| node.children.get(index))
}

/// How many items are right in `dir`, and when it changed.
fn about(dir: &Path) -> Option<(usize, Option<std::time::SystemTime>)> {
    let modified = std::fs::metadata(dir).ok()?.modified().ok();
    let items = std::fs::read_dir(dir).ok()?.count();
    Some((items, modified))
}

/// The colors of the map, from the theme: its accent for the items (by
/// depth), its text for names and lines.
struct Colors {
    accent: gtk::gdk::RGBA,
    text: gtk::gdk::RGBA,
}

impl Colors {
    fn of(area: &gtk::DrawingArea) -> Self {
        // `.dc-space-map` has the accent as its color, the page the text's.
        let text = area.parent().map_or_else(|| area.color(), |page| page.color());
        Self { accent: area.color(), text }
    }
}

struct Painter<'a> {
    cairo: &'a gtk::cairo::Context,
    colors: &'a Colors,
    area: &'a gtk::DrawingArea,
    /// The theme's font, smaller: more names fit.
    font: gtk::pango::FontDescription,
}

impl Painter<'_> {
    fn set(&self, color: gtk::gdk::RGBA, alpha: f64) {
        self.cairo.set_source_rgba(f64::from(color.red()), f64::from(color.green()), f64::from(color.blue()), f64::from(color.alpha()) * alpha);
    }

    /// The items of `node` laid out in `rect`.
    fn children(&self, node: &Node, rect: Rect, depth: u32, path: &mut Vec<usize>, hits: &mut Vec<Hit>) {
        let sizes: Vec<u64> = node.children.iter().map(|child| child.size).collect();
        for (index, (child, child_rect)) in node.children.iter().zip(space::squarify(&sizes, rect)).enumerate() {
            if child_rect.width < VISIBLE || child_rect.height < VISIBLE {
                continue;
            }
            path.push(index);
            self.item(child, child_rect, depth, path, hits);
            path.pop();
        }
    }

    fn item(&self, node: &Node, rect: Rect, depth: u32, path: &mut Vec<usize>, hits: &mut Vec<Hit>) {
        hits.push(Hit { rect, path: path.clone() });
        let framed =
            node.is_directory() && !node.children.is_empty() && rect.width >= FRAME_MIN_WIDTH && rect.height >= FRAME_MIN_HEIGHT;
        // Deeper, a little stronger: the nesting shows.
        let shade = f64::from(depth.min(6)).mul_add(0.07, 0.12);
        let (color, alpha) = match node.kind {
            Kind::Rest(_) => (self.colors.text, 0.10),
            Kind::Directory => (self.colors.accent, shade),
            Kind::File => (self.colors.accent, shade + 0.25),
        };
        self.set(color, alpha);
        self.cairo.rectangle(rect.x, rect.y, rect.width, rect.height);
        let _ = self.cairo.fill();
        // A line between items.
        self.set(self.colors.text, 0.35);
        self.cairo.set_line_width(1.0);
        self.cairo.rectangle(rect.x + 0.5, rect.y + 0.5, (rect.width - 1.0).max(0.0), (rect.height - 1.0).max(0.0));
        let _ = self.cairo.stroke();

        if framed {
            self.label(&node.name, None, Rect { x: rect.x + 3.0, y: rect.y + 1.0, width: rect.width - 6.0, height: HEADER }, true);
            let inner = Rect { x: rect.x + 2.0, y: rect.y + HEADER + 1.0, width: rect.width - 4.0, height: rect.height - HEADER - 3.0 };
            self.children(node, inner, depth + 1, path, hits);
        } else if rect.width >= LABEL_MIN_WIDTH && rect.height >= LABEL_MIN_HEIGHT {
            let name = match node.kind {
                Kind::Rest(count) => rest_name(count),
                _ => node.name.clone(),
            };
            let size = format::size(node.size);
            self.label(&name, Some(&size), Rect { x: rect.x + 2.0, y: rect.y + 1.0, width: rect.width - 4.0, height: rect.height - 2.0 }, false);
        }
    }

    /// `text` in `rect`, shortened to fit; a header at the top left, a
    /// block's name in its middle.
    /// `name` (and below it `size`, when given and it fits whole) in
    /// `rect`: a header at the top left, a block's name in its middle. A
    /// name is shown whole, or shortened at its end when enough of it is
    /// left to tell what it is; else not at all (the tooltip has it).
    fn label(&self, name: &str, size: Option<&str>, rect: Rect, header: bool) {
        if rect.width <= 4.0 || rect.height <= 4.0 {
            return;
        }
        let Some(name_layout) = self.fitted(name, rect.width) else { return };
        let (_, line) = name_layout.pixel_size();
        let size_layout = size
            .filter(|_| !header && rect.height >= f64::from(line) * 2.0 + 2.0)
            .map(|size| self.layout(size))
            .filter(|layout| f64::from(layout.pixel_size().0) <= rect.width);
        let height = f64::from(line) * if size_layout.is_some() { 2.0 } else { 1.0 };
        let top = if header { rect.y } else { rect.y + ((rect.height - height) / 2.0).max(0.0) };
        self.cairo.save().ok();
        self.cairo.rectangle(rect.x, rect.y, rect.width, rect.height);
        self.cairo.clip();
        self.set(self.colors.text, if header { 1.0 } else { 0.9 });
        let lines = std::iter::once(name_layout).chain(size_layout);
        for (index, layout) in (0_u32..).zip(lines) {
            let width = f64::from(layout.pixel_size().0);
            let x = if header { rect.x } else { rect.x + ((rect.width - width) / 2.0).max(0.0) };
            self.cairo.move_to(x, top + f64::from(line) * f64::from(index));
            pangocairo::functions::show_layout(self.cairo, &layout);
        }
        self.cairo.restore().ok();
    }

    /// A line of the map's small text.
    fn layout(&self, text: &str) -> gtk::pango::Layout {
        let layout = self.area.create_pango_layout(Some(text));
        layout.set_font_description(Some(&self.font));
        layout
    }

    /// `text` as it fits in `width`: whole, or shortened at the end with at
    /// least [`LABEL_MIN_CHARS`] of it left; `None` when not even that.
    fn fitted(&self, text: &str, width: f64) -> Option<gtk::pango::Layout> {
        let layout = self.layout(text);
        if f64::from(layout.pixel_size().0) <= width {
            return Some(layout);
        }
        let start: String = text.chars().take(LABEL_MIN_CHARS).collect();
        if f64::from(self.layout(&format!("{start}…")).pixel_size().0) > width {
            return None;
        }
        #[expect(clippy::cast_possible_truncation, reason = "pixels")]
        layout.set_width((width * f64::from(gtk::pango::SCALE)) as i32);
        layout.set_ellipsize(gtk::pango::EllipsizeMode::End);
        Some(layout)
    }

    /// The item under the mouse.
    fn outline(&self, rect: Rect) {
        self.set(self.colors.accent, 1.0);
        self.cairo.set_line_width(2.0);
        self.cairo.rectangle(rect.x + 1.0, rect.y + 1.0, (rect.width - 2.0).max(0.0), (rect.height - 2.0).max(0.0));
        let _ = self.cairo.stroke();
    }
}

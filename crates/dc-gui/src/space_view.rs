//! A directory in the quick view: what it is at once, then, once the
//! cursor rests on it, a map of what takes its space (as `SpaceMonger`
//! drew it, `dc_core::space`): directories as frames with their name on
//! top and their content inside, each item as large as its share.
//!
//! The map is a session tied to the panel it was opened from (Jirka, 13.
//! 12. 2026): the panel is the one truth, the map shows where the panel is
//! (`follow`), and asks the panel to go somewhere (`PanelRequest`) rather
//! than moving on its own. The panel entering a subdirectory zooms the map
//! into it, smoothly, going back zooms out; the cursor's item is outlined.
//! Nothing is scanned again inside the session; the panel going up past
//! where it started grows the session to the parent, which scans only what
//! it did not know yet.
//!
//! The scan runs in a worker thread and the map grows as it goes. Another
//! item shown, or the quick view closed, stops it on the spot: nobody
//! waits for that map any more. Finished maps are kept while the quick
//! view is open, coming back is instant.
//!
//! The mouse: an item under it is told below the map and in its tooltip;
//! a click puts the panel's cursor on it, a double click on a directory
//! enters it, the right button goes up. The keys stay with the panel, as
//! everywhere in the quick view.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use adw::prelude::*;
use dc_core::format;
use dc_core::space::{self, Kind, Node, Progress, Rect};
use dc_i18n::{fill, gettext, ngettext, plural_count};
use gtk::glib;
use jiff::tz::TimeZone;

use crate::quick_view::{PanelRequest, Place};

/// How long the cursor rests on a directory before its scan starts (moving
/// through a list with the arrows scans nothing).
const SCAN_DELAY: Duration = Duration::from_millis(500);

/// How often a running scan shows what it found.
const SCAN_TICK: Duration = Duration::from_millis(200);

/// How long the map takes to zoom into a directory or out of it.
const ZOOM: Duration = Duration::from_millis(300);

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

/// Names from the root of the session down to an item.
type Names = Vec<String>;

/// Asks the panel the map belongs to to go somewhere.
type Request = Rc<dyn Fn(PanelRequest)>;

/// A rectangle drawn last time, for the mouse.
struct Hit {
    rect: Rect,
    names: Names,
    /// Small items taken together: no one item to go to.
    rest: bool,
}

/// The tree of a session: the directory it started at (or grew to) and
/// what was found in it.
struct Session {
    root: PathBuf,
    tree: Node,
    /// The place the session was opened at: the panel on the parent with
    /// the cursor on `root`. Shows `root` itself, as long as the panel has
    /// not moved since (back there later, the map shows the parent).
    start: Option<Place>,
}

/// A zoom on its way: between `outer` and `inner` (one inside the other),
/// `into` the inner one or out of it.
struct Zooming {
    outer: Names,
    inner: Names,
    into: bool,
    done: Rc<Cell<f64>>,
    _animation: adw::TimedAnimation,
}

pub struct SpaceView {
    root: gtk::Box,
    title: gtk::Label,
    info: gtk::Label,
    area: gtk::DrawingArea,
    /// Under the map: the item under the mouse, or how the scan goes.
    status: gtk::Label,
    session: RefCell<Option<Session>>,
    /// The directory shown as the whole map, from the session's root.
    zoom: RefCell<Names>,
    /// The item under the panel's cursor, outlined.
    cursor: RefCell<Option<Names>>,
    zooming: RefCell<Option<Zooming>>,
    hits: RefCell<Vec<Hit>>,
    hovered: RefCell<Option<Names>>,
    scanning: Cell<bool>,
    /// Finished maps, while the quick view is open.
    done: RefCell<HashMap<PathBuf, Node>>,
    /// Stops the scan of what was shown before.
    cancel: RefCell<Arc<AtomicBool>>,
    /// Raised by every new session: results for older ones are dropped.
    generation: Cell<u64>,
    /// Raised by every new directory shown: its facts for older ones too.
    shown: Cell<u64>,
    request: RefCell<Option<Request>>,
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
            session: RefCell::default(),
            zoom: RefCell::default(),
            cursor: RefCell::default(),
            zooming: RefCell::default(),
            hits: RefCell::default(),
            hovered: RefCell::default(),
            scanning: Cell::new(false),
            done: RefCell::default(),
            cancel: RefCell::default(),
            generation: Cell::new(0),
            shown: Cell::new(0),
            request: RefCell::default(),
            tz: TimeZone::system(),
            this: this.clone(),
        });
        view.connect_area();
        view
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.root
    }

    /// `request` asks the panel the map belongs to to go somewhere.
    pub fn connect_request(&self, request: impl Fn(PanelRequest) + 'static) {
        *self.request.borrow_mut() = Some(Rc::new(request));
    }

    fn ask(&self, request: PanelRequest) {
        let ask = self.request.borrow().clone();
        if let Some(ask) = ask {
            ask(request);
        }
    }

    /// Whether a session is on, to follow the panel.
    pub fn is_active(&self) -> bool {
        self.session.borrow().is_some()
    }

    /// The session ends, a scan on its way stops.
    pub fn clear(&self) {
        self.generation.set(self.generation.get() + 1);
        self.shown.set(self.shown.get() + 1);
        self.cancel.borrow().store(true, Ordering::Relaxed);
        self.scanning.set(false);
        self.session.replace(None);
        self.zoom.borrow_mut().clear();
        self.cursor.replace(None);
        self.zooming.replace(None);
        self.hovered.replace(None);
        self.hits.borrow_mut().clear();
        self.area.queue_draw();
    }

    /// The quick view closed: the maps kept go too.
    pub fn forget(&self) {
        self.clear();
        self.done.borrow_mut().clear();
    }

    /// A new session for the directory `root`, the panel at `place`.
    pub fn start(&self, root: &Path, place: Option<&Place>) {
        self.clear();
        let tree = Node { name: name_of(root), size: 0, kind: Kind::Directory, children: Vec::new() };
        self.session.replace(Some(Session { root: root.to_owned(), tree, start: place.cloned() }));
        self.show_dir();
        let cached = self.done.borrow().get(root).cloned();
        match cached {
            Some(tree) => {
                if let Some(session) = self.session.borrow_mut().as_mut() {
                    session.tree = tree;
                }
                self.show_title();
                self.area.queue_draw();
            }
            None => self.scan_later(None),
        }
        if let Some(place) = place {
            self.follow(place);
        }
    }

    /// The panel moved to `place`: the map shows it, when it is inside
    /// the session (or right above, which grows the session to there).
    /// `false` when the session cannot show it.
    pub fn follow(&self, place: &Place) -> bool {
        let Some((root, start)) = self.session.borrow().as_ref().map(|session| (session.root.clone(), session.start.clone())) else {
            return false;
        };
        let cursor = |root: &Path| place.cursor.as_deref().and_then(|cursor| names_in(root, cursor));
        if start.as_ref() == Some(place) {
            // Where it opened: the directory under the cursor itself.
            self.show(Vec::new(), None);
            return true;
        }
        if let Some(session) = self.session.borrow_mut().as_mut() {
            // Moved: back here, the parent is shown.
            session.start = None;
        }
        if let Some(zoom) = names_in(&root, &place.dir) {
            self.show(zoom, cursor(&root));
            return true;
        }
        if root.parent() == Some(place.dir.as_path()) {
            self.grow(&place.dir);
            self.show(Vec::new(), cursor(&place.dir));
            return true;
        }
        false
    }

    /// The session grows to `parent` of its root: the map known so far
    /// becomes a part of it, the rest is scanned.
    fn grow(&self, parent: &Path) {
        let Some(known) = self.session.borrow_mut().take().map(|session| session.tree) else { return };
        let old = known.name.clone();
        self.generation.set(self.generation.get() + 1);
        self.cancel.borrow().store(true, Ordering::Relaxed);
        let cached = self.done.borrow().get(parent).cloned();
        // The known part shows at once, the scan brings the rest.
        let tree = cached.clone().unwrap_or_else(|| Node {
            name: name_of(parent),
            size: known.size,
            kind: Kind::Directory,
            children: vec![known.clone()],
        });
        self.session.replace(Some(Session { root: parent.to_owned(), tree, start: None }));
        // What was shown is now one level deeper.
        let deeper = |names: &mut Names| names.insert(0, old.clone());
        deeper(&mut self.zoom.borrow_mut());
        if let Some(names) = self.cursor.borrow_mut().as_mut() {
            deeper(names);
        }
        self.zooming.replace(None);
        if cached.is_none() {
            self.scan_later(Some(known));
        }
    }

    /// Shows the directory at `zoom` with `cursor` outlined: zooming
    /// smoothly when one is inside the other.
    fn show(&self, zoom: Names, cursor: Option<Names>) {
        let from = self.zoom.replace(zoom.clone());
        self.cursor.replace(cursor);
        if from != zoom {
            self.hovered.replace(None);
            self.animate(from, zoom);
            self.show_dir();
        }
        self.show_title();
        self.area.queue_draw();
    }

    fn animate(&self, from: Names, to: Names) {
        let (outer, inner, into) = if to.starts_with(&from) {
            (from, to, true)
        } else if from.starts_with(&to) {
            (to, from, false)
        } else {
            self.zooming.replace(None);
            return;
        };
        let done = Rc::new(Cell::new(0.0));
        let (progress, area) = (Rc::clone(&done), self.area.clone());
        let target = adw::CallbackAnimationTarget::new(move |value| {
            progress.set(value);
            area.queue_draw();
        });
        #[expect(clippy::cast_possible_truncation, reason = "a third of a second")]
        let animation = adw::TimedAnimation::new(&self.area, 0.0, 1.0, ZOOM.as_millis() as u32, target);
        animation.set_easing(adw::Easing::EaseInOutCubic);
        let weak = self.this.clone();
        animation.connect_done(move |_| {
            if let Some(view) = weak.upgrade() {
                view.zooming.replace(None);
                view.area.queue_draw();
            }
        });
        self.zooming.replace(Some(Zooming { outer, inner, into, done, _animation: animation.clone() }));
        animation.play();
    }

    /// The directory shown: its name, how many items, when it changed.
    fn show_dir(&self) {
        let Some(path) = self.zoom_path() else { return };
        self.shown.set(self.shown.get() + 1);
        let shown = self.shown.get();
        self.info.set_text("");
        let weak = self.this.clone();
        glib::spawn_future_local(async move {
            let read = path.clone();
            let about = gtk::gio::spawn_blocking(move || about(&read)).await.ok().flatten();
            let Some(view) = weak.upgrade() else { return };
            if view.shown.get() == shown
                && let Some((items, modified)) = about
            {
                let count = fill(&ngettext("{count} item", "{count} items", plural_count(items)), &[("count", &items)]);
                let date = format::modified(modified, &view.tz);
                view.info.set_text(&format!("{count} · {date}"));
            }
        });
    }

    /// The path of the directory shown.
    fn zoom_path(&self) -> Option<PathBuf> {
        let session = self.session.borrow();
        Some(self.zoom.borrow().iter().fold(session.as_ref()?.root.clone(), |path, name| path.join(name)))
    }

    /// Name and size of the directory shown, as far as known.
    fn show_title(&self) {
        let session = self.session.borrow();
        let Some(session) = session.as_ref() else { return };
        let zoom = self.zoom.borrow();
        let name = zoom.last().cloned().unwrap_or_else(|| session.tree.name.clone());
        let size = space::find(&session.tree, &zoom).map_or(0, |node| node.size);
        let size = if self.scanning.get() { fill(&gettext("{size} so far..."), &[("size", &format::size(size))]) } else { format::size(size) };
        self.title.set_text(&format!("{name} · {size}"));
    }

    /// Scans the session's root once the cursor rested a moment; `known`,
    /// a part of it scanned before, is taken as it is.
    fn scan_later(&self, known: Option<Node>) {
        let generation = self.generation.get();
        let weak = self.this.clone();
        let known = RefCell::new(known);
        glib::timeout_add_local_once(SCAN_DELAY, move || {
            if let Some(view) = weak.upgrade()
                && view.generation.get() == generation
            {
                view.scan(known.take());
            }
        });
    }

    /// Scans the session's root in a worker thread; what it finds comes to
    /// the map every tick.
    fn scan(&self, known: Option<Node>) {
        let Some(dir) = self.session.borrow().as_ref().map(|session| session.root.clone()) else { return };
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel.replace(Arc::clone(&cancel)).store(true, Ordering::Relaxed);
        let progress = Arc::new(Progress::default());
        let (sender, found) = mpsc::channel();
        let worker_dir = dir.clone();
        let worker_progress = Arc::clone(&progress);
        std::thread::spawn(move || {
            // Each item right under the directory as it is done; the end
            // (or nothing: stopped, unreadable) when the channel closes.
            let _ = space::scan(&worker_dir, known, &cancel, &worker_progress, |node| {
                let _ = sender.send(node);
            });
        });
        self.scanning.set(true);
        self.show_title();
        let generation = self.generation.get();
        let weak = self.this.clone();
        glib::timeout_add_local(SCAN_TICK, move || {
            let Some(view) = weak.upgrade() else { return glib::ControlFlow::Break };
            if view.generation.get() != generation {
                return glib::ControlFlow::Break;
            }
            let finished = view.take_found(&found);
            view.scanning.set(!finished);
            view.show_title();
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
                if let Some(session) = view.session.borrow().as_ref() {
                    view.done.borrow_mut().insert(session.root.clone(), session.tree.clone());
                }
                if view.hovered.borrow().is_none() {
                    view.status.set_text("");
                }
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
    }

    /// What the scan found since the last tick, into the tree; `true` when
    /// it is over.
    fn take_found(&self, found: &mpsc::Receiver<Node>) -> bool {
        let mut session = self.session.borrow_mut();
        let Some(tree) = session.as_mut().map(|session| &mut session.tree) else { return true };
        let finished = loop {
            match found.try_recv() {
                Ok(node) => {
                    tree.size += node.size;
                    // The known part, shown already: in its place.
                    match tree.children.iter_mut().find(|child| !matches!(child.kind, Kind::Rest(_)) && child.name == node.name) {
                        Some(shown) => {
                            tree.size -= shown.size;
                            *shown = node;
                        }
                        None => tree.children.push(node),
                    }
                }
                Err(mpsc::TryRecvError::Empty) => break false,
                Err(mpsc::TryRecvError::Disconnected) => break true,
            }
        };
        let total = tree.size;
        space::prune(&mut tree.children, total);
        finished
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
                view.hover(view.hit(x, y).filter(|hit| !hit.1).map(|hit| hit.0));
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
            let Some(text) = view.hit(f64::from(x), f64::from(y)).and_then(|(names, rest)| view.tooltip(&names, rest)) else {
                return false;
            };
            tooltip.set_text(Some(&text));
            true
        });

        // A click: the panel's cursor there; a double click on a directory:
        // the panel enters it; the right button: the panel goes up. The
        // map follows the panel.
        let click = gtk::GestureClick::builder().button(0).build();
        let weak = Rc::downgrade(self);
        click.connect_pressed(move |click, presses, x, y| {
            let Some(view) = weak.upgrade() else { return };
            if click.current_button() == gtk::gdk::BUTTON_SECONDARY {
                view.go_up();
                return;
            }
            let Some((names, rest)) = view.hit(x, y) else { return };
            // Small items together: no one of them to go to, their directory.
            let names = if rest { names[..names.len().saturating_sub(1)].to_vec() } else { names };
            let Some(path) = view.path_of(&names) else { return };
            let is_directory = view.node_at(&names, Node::is_directory).unwrap_or(false);
            if presses >= 2 && is_directory {
                view.ask(PanelRequest::Enter(path));
            } else if presses == 1 {
                view.ask(PanelRequest::Focus(path));
            }
        });
        self.area.add_controller(click);
    }

    /// The right button: the panel up from the directory shown, its cursor
    /// on it (the map zooms out to the parent).
    fn go_up(&self) {
        let Some(path) = self.zoom_path() else { return };
        if path.parent().is_none() {
            return;
        }
        // Where the session opened, the panel is there already: grown
        // to the parent here.
        let start = self.session.borrow_mut().as_mut().and_then(|session| session.start.take());
        if let Some(start) = start {
            self.follow(&start);
        }
        self.ask(PanelRequest::Focus(path));
    }

    fn path_of(&self, names: &[String]) -> Option<PathBuf> {
        let session = self.session.borrow();
        Some(names.iter().fold(session.as_ref()?.root.clone(), |path, name| path.join(name)))
    }

    fn node_at<T>(&self, names: &[String], read: impl FnOnce(&Node) -> T) -> Option<T> {
        let session = self.session.borrow();
        space::find(&session.as_ref()?.tree, names).map(read)
    }

    /// The item under the mouse, outlined and told below the map.
    fn hover(&self, names: Option<Names>) {
        if *self.hovered.borrow() == names {
            return;
        }
        let text = names.as_ref().and_then(|names| self.tooltip(names, false)).map(|text| text.replace('\n', " · ")).unwrap_or_default();
        self.hovered.replace(names);
        if !self.scanning.get() || !text.is_empty() {
            self.status.set_text(&text);
        }
        self.area.queue_draw();
    }

    /// The item at `names` (`rest`: the small items of that directory) for
    /// its tooltip: name, size and, of a directory, what is in it; below,
    /// where it is.
    fn tooltip(&self, names: &[String], rest: bool) -> Option<String> {
        let session = self.session.borrow();
        let tree = &session.as_ref()?.tree;
        let (headline, place) = if rest {
            let dir = space::find(tree, &names[..names.len().saturating_sub(1)])?;
            let small = dir.children.iter().find(|child| matches!(child.kind, Kind::Rest(_)))?;
            let Kind::Rest(count) = small.kind else { return None };
            (format!("{} · {}", rest_name(count), format::size(small.size)), names[..names.len().saturating_sub(1)].join("/"))
        } else {
            let node = space::find(tree, names)?;
            let size = format::size(node.size);
            let headline = if node.is_directory() {
                let count = node.children.iter().map(|child| if let Kind::Rest(count) = child.kind { count } else { 1 }).sum::<u64>();
                let items = fill(&ngettext("{count} item", "{count} items", plural_count(usize::try_from(count).unwrap_or(usize::MAX))), &[("count", &count)]);
                format!("{} · {size} · {items}", node.name)
            } else {
                format!("{} · {size}", node.name)
            };
            (headline, names[..names.len().saturating_sub(1)].join("/"))
        };
        Some(if place.is_empty() { headline } else { format!("{headline}\n{place}") })
    }

    /// The innermost item drawn at `x`, `y`, and whether it is the small
    /// items taken together.
    fn hit(&self, x: f64, y: f64) -> Option<(Names, bool)> {
        self.hits
            .borrow()
            .iter()
            .rev()
            .find(|hit| x >= hit.rect.x && x < hit.rect.x + hit.rect.width && y >= hit.rect.y && y < hit.rect.y + hit.rect.height)
            .map(|hit| (hit.names.clone(), hit.rest))
    }

    fn draw(&self, area: &gtk::DrawingArea, cairo: &gtk::cairo::Context, width: f64, height: f64) {
        let session = self.session.borrow();
        let Some(tree) = session.as_ref().map(|session| &session.tree) else {
            self.hits.borrow_mut().clear();
            return;
        };
        let colors = Colors::of(area);
        let painter = Painter { cairo, colors: &colors, area, font: small_font(area) };
        let whole = Rect { x: 0.0, y: 0.0, width, height };
        if let Some(zooming) = self.zooming.borrow().as_ref()
            && Self::draw_zooming(&painter, tree, zooming, whole)
        {
            // Nothing to point at while it moves.
            self.hits.borrow_mut().clear();
            return;
        }
        let zoom = self.zoom.borrow().clone();
        let mut hits = Vec::new();
        if let Some(node) = space::find(tree, &zoom) {
            painter.children(node, whole, depth_of(&zoom), &mut zoom.clone(), &mut hits);
        }
        let outline = |names: &Names, color: gtk::gdk::RGBA, width: f64| {
            if let Some(hit) = hits.iter().find(|hit| &hit.names == names && !hit.rest) {
                painter.outline(hit.rect, color, width);
            }
        };
        if let Some(cursor) = self.cursor.borrow().as_ref() {
            outline(cursor, colors.accent, 3.0);
        }
        if let Some(hovered) = self.hovered.borrow().as_ref() {
            outline(hovered, colors.text, 1.5);
        }
        self.hits.replace(hits);
    }

    /// A frame of a zoom: the outer directory magnified until the inner
    /// one fills the map (or back), the inner one's own map growing in
    /// over it, so that the end is the map as drawn after. `false` when
    /// the inner one has no place on the map to zoom from.
    fn draw_zooming(painter: &Painter, tree: &Node, zooming: &Zooming, whole: Rect) -> bool {
        let (Some(outer), Some(inner)) = (space::find(tree, &zooming.outer), space::find(tree, &zooming.inner)) else { return false };
        let Some(from) = locate(outer, &zooming.inner[zooming.outer.len()..], whole) else { return false };
        if from.width <= 0.0 || from.height <= 0.0 {
            return false;
        }
        let progress = zooming.done.get();
        let toward_inner = if zooming.into { progress } else { 1.0 - progress };
        let now = lerp(from, whole, toward_inner);
        let cairo = painter.cairo;
        let mut nothing = Vec::new();
        // The outer one, magnified so that the inner one's place is `now`.
        cairo.save().ok();
        let (scale_x, scale_y) = (now.width / from.width, now.height / from.height);
        cairo.translate(now.x - from.x * scale_x, now.y - from.y * scale_y);
        cairo.scale(scale_x, scale_y);
        cairo.push_group();
        painter.children(outer, whole, depth_of(&zooming.outer), &mut zooming.outer.clone(), &mut nothing);
        cairo.pop_group_to_source().ok();
        cairo.paint_with_alpha(1.0 - toward_inner).ok();
        cairo.restore().ok();
        // The inner one, as drawn after, in `now`.
        cairo.save().ok();
        cairo.rectangle(now.x, now.y, now.width, now.height);
        cairo.clip();
        cairo.translate(now.x, now.y);
        cairo.scale(now.width / whole.width, now.height / whole.height);
        cairo.push_group();
        painter.children(inner, whole, depth_of(&zooming.inner), &mut zooming.inner.clone(), &mut nothing);
        cairo.pop_group_to_source().ok();
        cairo.paint_with_alpha(toward_inner).ok();
        cairo.restore().ok();
        true
    }
}

/// The names leading from `root` to `path`, `None` when it is not inside.
fn names_in(root: &Path, path: &Path) -> Option<Names> {
    path.strip_prefix(root).ok().map(|inside| inside.iter().map(|name| name.to_string_lossy().into_owned()).collect())
}

fn name_of(path: &Path) -> String {
    path.file_name().map_or_else(|| path.display().to_string(), |name| name.to_string_lossy().into_owned())
}

fn depth_of(names: &Names) -> u32 {
    u32::try_from(names.len()).unwrap_or(u32::MAX)
}

fn lerp(from: Rect, to: Rect, at: f64) -> Rect {
    let mix = |a: f64, b: f64| (b - a).mul_add(at, a);
    Rect { x: mix(from.x, to.x), y: mix(from.y, to.y), width: mix(from.width, to.width), height: mix(from.height, to.height) }
}

/// Where the item at `names` under `node` is when `node` fills `rect`, as
/// the map lays it out (a frame's name above its content).
fn locate(node: &Node, names: &[String], rect: Rect) -> Option<Rect> {
    let Some((name, deeper)) = names.split_first() else { return Some(rect) };
    let sizes: Vec<u64> = node.children.iter().map(|child| child.size).collect();
    let rects = space::squarify(&sizes, rect);
    let (child, child_rect) = node.children.iter().zip(rects).find(|(child, _)| !matches!(child.kind, Kind::Rest(_)) && &child.name == name)?;
    if deeper.is_empty() {
        return Some(child_rect);
    }
    let inner = Rect { x: child_rect.x + 2.0, y: child_rect.y + HEADER + 1.0, width: child_rect.width - 4.0, height: child_rect.height - HEADER - 3.0 };
    locate(child, deeper, inner)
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

    /// The items of `node` laid out in `rect`; `names` leads to `node`.
    fn children(&self, node: &Node, rect: Rect, depth: u32, names: &mut Names, hits: &mut Vec<Hit>) {
        let sizes: Vec<u64> = node.children.iter().map(|child| child.size).collect();
        for (child, child_rect) in node.children.iter().zip(space::squarify(&sizes, rect)) {
            if child_rect.width < VISIBLE || child_rect.height < VISIBLE {
                continue;
            }
            names.push(child.name.clone());
            self.item(child, child_rect, depth, names, hits);
            names.pop();
        }
    }

    fn item(&self, node: &Node, rect: Rect, depth: u32, names: &mut Names, hits: &mut Vec<Hit>) {
        hits.push(Hit { rect, names: names.clone(), rest: matches!(node.kind, Kind::Rest(_)) });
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
            self.children(node, inner, depth + 1, names, hits);
        } else if rect.width >= LABEL_MIN_WIDTH && rect.height >= LABEL_MIN_HEIGHT {
            let name = match node.kind {
                Kind::Rest(count) => rest_name(count),
                _ => node.name.clone(),
            };
            let size = format::size(node.size);
            self.label(&name, Some(&size), Rect { x: rect.x + 2.0, y: rect.y + 1.0, width: rect.width - 4.0, height: rect.height - 2.0 }, false);
        }
    }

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

    /// The item under the cursor (`width` thick) or the mouse.
    fn outline(&self, rect: Rect, color: gtk::gdk::RGBA, width: f64) {
        self.set(color, 1.0);
        self.cairo.set_line_width(width);
        let inset = width / 2.0;
        self.cairo.rectangle(rect.x + inset, rect.y + inset, (rect.width - width).max(0.0), (rect.height - width).max(0.0));
        let _ = self.cairo.stroke();
    }
}

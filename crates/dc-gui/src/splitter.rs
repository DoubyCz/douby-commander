//! Divider between the two panels (`MainSplitter` of the original): drag it
//! to change the ratio, which is shown in percent while dragging; a double
//! click sets 50:50. The ratio, not the pixel position, stays when the
//! window is resized.
//!
//! A panel never gets narrower than it can be: when the window is too
//! narrow for both, or the divider is dragged so far that the other panel
//! would have less, that panel goes out of the window and the panels slide
//! sideways: the active one is shown whole, of the other one the part that
//! fits, still to look into and drop onto (see [`Widths`]).

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use dc_i18n::{fill, gettext};
use gtk::glib;

/// How far from the handle a press still counts as on the handle (pixels).
const HANDLE_TOLERANCE: f64 = 3.0;

/// How long the panels take to slide to the active one.
const SLIDE: Duration = Duration::from_millis(250);

/// How far from the divider the mouse has to be in the other panel to show
/// it (Jirka: the divider must stay easy to take).
const PEEK_CLEARANCE: f64 = 40.0;

/// After a slide, how long a press moving the mouse is still no drag of a
/// row: the click that brought the panel into view.
const DRAG_PAUSE: Duration = Duration::from_millis(150);

/// Share of the left panel in hundredths of a percent, `0..=10_000`
/// (5000 = 50.00 %). An integer rather than a float: it is stored and
/// compared exactly, cannot be NaN, and a hundredth of a percent is below
/// half a pixel up to 8K, so pixel -> ratio -> pixel is exact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Ratio(u16);

impl Ratio {
    const FULL: i64 = 10_000;
    const HALF: Self = Self(5_000);

    fn from_percent(percent: u8) -> Self {
        Self(u16::from(percent.min(100)) * 100)
    }

    /// Ratio of `position` in `shared_width`, rounded to the nearest
    /// hundredth; `None` before layout.
    fn of(position: i32, shared_width: i32) -> Option<Self> {
        if shared_width <= 0 {
            return None;
        }
        let (position, width) = (i64::from(position.clamp(0, shared_width)), i64::from(shared_width));
        let hundredths = (2 * position * Self::FULL + width) / (2 * width);
        u16::try_from(hundredths).ok().map(Self)
    }

    /// Divider position in whole pixels, rounded to the nearest; `None`
    /// before layout.
    ///
    /// Stable by construction: the position is always computed afresh from
    /// the remembered ratio (never adjusted by a delta), and the ratio is
    /// only taken from a pixel position when the user drags. Resizing the
    /// window back and forth always lands on the same pixel.
    fn position(self, shared_width: i32) -> Option<i32> {
        if shared_width <= 0 {
            return None;
        }
        let width = i64::from(shared_width);
        let position = (2 * i64::from(self.0) * width + Self::FULL) / (2 * Self::FULL);
        i32::try_from(position).ok()
    }

    /// "42.50" for showing as a percentage.
    fn percent_text(self) -> String {
        format!("{}.{:02}", self.0 / 100, self.0 % 100)
    }
}

/// Widths of the two panels: where the divider is, as long as each panel
/// keeps its minimum. A panel the divider would make narrower keeps it and
/// goes out of the window instead; the panels are wider than the window
/// then, and slide (`Splitter::reveal`). Nothing to switch on or off: once
/// they fit again, nothing slides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Widths {
    left: i32,
    right: i32,
}

impl Widths {
    /// `view` the width of the window's part for the panels, `handle` the
    /// divider's, `min` the minimum widths of the panels.
    fn of(view: i32, handle: i32, ratio: Ratio, min: (i32, i32)) -> Self {
        let shared = (view - handle).max(0);
        let divider = ratio.position(shared).unwrap_or(shared / 2);
        Self { left: divider.max(min.0), right: (shared - divider).max(min.1) }
    }

    /// Where the divider is in the window: the left panel, pushed out to
    /// the left, shows only its end.
    fn divider_in_view(self, view: i32, handle: i32, ratio: Ratio) -> i32 {
        ratio.position((view - handle).max(0)).unwrap_or(0).min(self.left)
    }
}

pub struct Splitter {
    paned: gtk::Paned,
    /// Around the paned: slides the panels when the window is too narrow
    /// for both, no scrollbar of its own.
    scroller: gtk::ScrolledWindow,
    /// The panel kept in view (0 left, 1 right): the active one.
    shown: Cell<usize>,
    /// The other panel shown for a while, the mouse over it; the active
    /// one stays active (see `Splitter::peek`).
    peeked: Cell<Option<usize>>,
    /// A panel shown by the mouse that a key sent back: not again until
    /// the mouse leaves it and comes back.
    peek_spent: Cell<[bool; 2]>,
    slide: RefCell<Option<adw::TimedAnimation>>,
    /// When the last slide started: a press then is not a drag of a row.
    slid_at: Cell<Option<Instant>>,
    /// Where the divider is in the width both panels share in the window
    /// (`FMainSplitterPos` of the original); see [`Widths`].
    ratio: Cell<Ratio>,
    hint: gtk::Popover,
    hint_label: gtk::Label,
    /// While the divider is dragged: where on the handle it was taken.
    grab: Cell<Option<f64>>,
}

impl Splitter {
    pub fn new(left: &impl IsA<gtk::Widget>, right: &impl IsA<gtk::Widget>) -> Rc<Self> {
        let paned = gtk::Paned::builder()
            .orientation(gtk::Orientation::Horizontal)
            .start_child(left)
            .end_child(right)
            .resize_start_child(true)
            .resize_end_child(true)
            .shrink_start_child(false)
            .shrink_end_child(false)
            .wide_handle(true)
            .vexpand(true)
            .build();
        let hint_label = gtk::Label::new(None);
        let hint = gtk::Popover::builder().child(&hint_label).autohide(false).has_arrow(false).build();
        hint.set_parent(&paned);
        // External: scrollable, but the panels need not fit and there is no
        // scrollbar; the window may be narrower than both panels.
        let scroller = gtk::ScrolledWindow::builder()
            .child(&paned)
            .hscrollbar_policy(gtk::PolicyType::External)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .build();
        // The slide is ours: the viewport would jump to every focused row.
        if let Some(viewport) = scroller.child().and_downcast::<gtk::Viewport>() {
            viewport.set_scroll_to_focus(false);
        }

        let splitter = Rc::new(Self {
            paned,
            scroller,
            shown: Cell::new(0),
            peeked: Cell::new(None),
            peek_spent: Cell::new([false; 2]),
            slide: RefCell::default(),
            slid_at: Cell::new(None),
            ratio: Cell::new(Ratio::HALF),
            hint,
            hint_label,
            grab: Cell::new(None),
        });
        splitter.connect_signals();
        splitter.peek_on_hover(left.upcast_ref(), 0);
        splitter.peek_on_hover(right.upcast_ref(), 1);
        splitter
    }

    /// The mouse over the panel `side`, partly out of the window, shows it
    /// for as long as it stays there, without making it active; a drag of
    /// files coming over it too, to drop there.
    fn peek_on_hover(self: &Rc<Self>, panel: &gtk::Widget, side: usize) {
        // Not right beside the divider: the mouse on its way to take it
        // would slide the panels away under it.
        let away_from_divider = move |panel: &gtk::Widget, x: f64| {
            let from_divider = if side == 0 { f64::from(panel.width()) - x } else { x };
            from_divider >= PEEK_CLEARANCE
        };
        let motion = gtk::EventControllerMotion::new();
        let weak = Rc::downgrade(self);
        let peek_at = move |controller: &gtk::EventControllerMotion, x: f64| {
            if let (Some(splitter), Some(panel)) = (weak.upgrade(), controller.widget())
                && away_from_divider(&panel, x)
            {
                splitter.peek(side);
            }
        };
        let at_enter = peek_at.clone();
        motion.connect_enter(move |controller, x, _| at_enter(controller, x));
        motion.connect_motion(move |controller, x, _| peek_at(controller, x));
        let weak = Rc::downgrade(self);
        motion.connect_leave(move |_| {
            if let Some(splitter) = weak.upgrade() {
                splitter.unpeek(side);
            }
        });
        panel.add_controller(motion);
        let dragging = gtk::DropControllerMotion::new();
        let weak = Rc::downgrade(self);
        let peek_at = move |controller: &gtk::DropControllerMotion, x: f64| {
            if let (Some(splitter), Some(panel)) = (weak.upgrade(), controller.widget())
                && away_from_divider(&panel, x)
            {
                splitter.peek(side);
            }
        };
        let at_enter = peek_at.clone();
        dragging.connect_enter(move |controller, x, _| at_enter(controller, x));
        dragging.connect_motion(move |controller, x, _| peek_at(controller, x));
        let weak = Rc::downgrade(self);
        dragging.connect_leave(move |_| {
            if let Some(splitter) = weak.upgrade() {
                splitter.unpeek(side);
            }
        });
        panel.add_controller(dragging);
    }

    /// Shows the panel `side` for a while (once; again only after the
    /// mouse left it).
    fn peek(&self, side: usize) {
        if self.peeked.get() == Some(side) {
            return;
        }
        if side == self.shown.get() || self.peek_spent.get()[side] || self.grab.get().is_some() {
            return;
        }
        self.peeked.set(Some(side));
        self.slide_to(side);
    }

    /// The mouse left the panel `side`: back to the active one, and the
    /// panel may be shown by the mouse again.
    fn unpeek(&self, side: usize) {
        let mut spent = self.peek_spent.get();
        spent[side] = false;
        self.peek_spent.set(spent);
        if self.peeked.get() == Some(side) {
            self.peeked.set(None);
            self.slide_to(self.shown.get());
        }
    }

    /// A key pressed: it is for the active panel, which comes back into
    /// view. The panel the mouse showed is not shown again while the mouse
    /// stays over it.
    pub fn end_peek(&self) {
        let Some(side) = self.peeked.take() else { return };
        let mut spent = self.peek_spent.get();
        spent[side] = true;
        self.peek_spent.set(spent);
        self.slide_to(self.shown.get());
    }

    /// Whether the panels slide, or did a moment ago: a press then was to
    /// bring a panel into view, its movement is no drag of a row.
    pub fn slid_lately(&self) -> bool {
        self.slid_at.get().is_some_and(|at| at.elapsed() < SLIDE + DRAG_PAUSE)
    }

    /// The panel shown whole now: the one the mouse shows, else the active one.
    fn in_view(&self) -> usize {
        self.peeked.get().unwrap_or(self.shown.get())
    }

    pub fn widget(&self) -> &gtk::ScrolledWindow {
        &self.scroller
    }

    /// Slides the panels so that `side` (0 left, 1 right) is shown whole,
    /// when the window is too narrow for both; nothing moves otherwise.
    pub fn reveal(&self, side: usize) {
        self.shown.set(side);
        self.peeked.set(None);
        self.slide_to(side);
    }

    fn slide_to(&self, side: usize) {
        // A slide on the way stops where it is, the new one goes on from there.
        if let Some(running) = self.slide.take() {
            running.pause();
        }
        let adjustment = self.scroller.hadjustment();
        let (from, to) = (adjustment.value(), Self::target(&adjustment, side));
        if (from - to).abs() < 1.0 {
            return;
        }
        let target = adw::CallbackAnimationTarget::new(move |value| adjustment.set_value(value));
        #[expect(clippy::cast_possible_truncation, reason = "a quarter of a second")]
        let animation = adw::TimedAnimation::new(&self.scroller, from, to, SLIDE.as_millis() as u32, target);
        animation.set_easing(adw::Easing::EaseOutCubic);
        animation.play();
        self.slid_at.set(Some(Instant::now()));
        *self.slide.borrow_mut() = Some(animation);
    }

    /// Where `adjustment` shows `side` whole: the start for the left
    /// panel, the end for the right one.
    fn target(adjustment: &gtk::Adjustment, side: usize) -> f64 {
        if side == 0 { adjustment.lower() } else { (adjustment.upper() - adjustment.page_size()).max(adjustment.lower()) }
    }

    /// `cm_PanelsSplitterPerPos`: the left panel gets `percent` of the width.
    pub fn set_percent(&self, percent: u8) {
        self.ratio.set(Ratio::from_percent(percent));
        self.apply();
    }

    /// The share of the left panel in hundredths of a percent, as saved
    /// ("Save Position").
    pub fn hundredths(&self) -> u16 {
        self.ratio.get().0
    }

    /// The share saved last time, see [`Splitter::hundredths`].
    pub fn set_hundredths(&self, hundredths: u16) {
        self.ratio.set(Ratio(hundredths.min(10_000)));
        self.apply();
    }

    fn connect_signals(self: &Rc<Self>) {
        // A new width of the window (its part for the panels) or of the
        // panels: lay them out again, right after the layout that told it
        // (a new size does not take effect during one). The panel kept in
        // view stays shown whole, at once (a slide on the way finishes).
        let weak = Rc::downgrade(self);
        self.scroller.hadjustment().connect_changed(move |adjustment| {
            let Some(splitter) = weak.upgrade() else { return };
            let sliding = splitter.slide.borrow().as_ref().is_some_and(|slide| slide.state() == adw::AnimationState::Playing);
            if !sliding {
                adjustment.set_value(Self::target(adjustment, splitter.in_view()));
            }
            let weak = Rc::downgrade(&splitter);
            glib::idle_add_local_once(move || {
                if let Some(splitter) = weak.upgrade() {
                    splitter.apply();
                }
            });
        });

        // The drag of the divider is ours, taken on the way down to the
        // paned (capture on the scroller): the paned's own would stop at
        // the minimum width of a panel, ours pushes that panel out of the
        // window. Coordinates of the scroller, which does not slide.
        let drag = gtk::GestureDrag::new();
        drag.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        drag.connect_drag_begin(move |drag, x, _| {
            let Some(splitter) = weak.upgrade() else { return };
            let on_paned = x + splitter.scroller.hadjustment().value();
            if splitter.on_handle(on_paned) {
                drag.set_state(gtk::EventSequenceState::Claimed);
                splitter.grab.set(Some(on_paned - f64::from(splitter.paned.position())));
            } else {
                drag.set_state(gtk::EventSequenceState::Denied);
            }
        });
        let weak = Rc::downgrade(self);
        drag.connect_drag_update(move |drag, offset_x, _| {
            let Some(splitter) = weak.upgrade() else { return };
            let (Some(grab), Some((start_x, _))) = (splitter.grab.get(), drag.start_point()) else { return };
            splitter.drag_to(start_x + offset_x - grab);
        });
        let weak = Rc::downgrade(self);
        drag.connect_drag_end(move |_, _, _| {
            if let Some(splitter) = weak.upgrade() {
                // The divider let go of: the mouse, however deep in a
                // panel by now, shows none until it leaves one and comes
                // back (while dragging, `peek` shows none either).
                if splitter.grab.take().is_some() {
                    splitter.peek_spent.set([true, true]);
                }
                splitter.hint.popdown();
            }
        });
        self.scroller.add_controller(drag.clone());

        let click = gtk::GestureClick::new();
        click.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        click.connect_pressed(move |_, presses, x, _| {
            if let Some(splitter) = weak.upgrade()
                && presses == 2
                && splitter.on_handle(x + splitter.scroller.hadjustment().value())
            {
                splitter.set_percent(50);
            }
        });
        self.scroller.add_controller(click.clone());
        // One press, both gestures: the drag claiming it leaves the click
        // its double click.
        click.group_with(&drag);
    }

    /// The divider dragged to `x` in the window's part for the panels.
    fn drag_to(&self, x: f64) {
        let view = self.scroller.width();
        let shared = (view - self.handle_width()).max(0);
        #[expect(clippy::cast_possible_truncation, reason = "a position on screen")]
        let Some(ratio) = Ratio::of(x.round() as i32, shared) else { return };
        self.ratio.set(ratio);
        // The panel growing is the one in view: the left one, unless the
        // left one is pushed out to the left.
        let widths = Widths::of(view, self.handle_width(), ratio, self.min_widths());
        self.shown.set(usize::from(widths.divider_in_view(view, self.handle_width(), ratio) < widths.left));
        self.peeked.set(None);
        self.apply();
        self.show_hint();
    }

    /// Lays the panels out as [`Widths`] says for the window as it is.
    fn apply(&self) {
        let view = self.scroller.width();
        if view <= 0 {
            return;
        }
        let handle = self.handle_width();
        let widths = Widths::of(view, handle, self.ratio.get(), self.min_widths());
        let total = widths.left + handle + widths.right;
        // Wider than the window: the panels slide. Otherwise the paned
        // takes the window's width, as any other widget.
        let request = if total > view { total } else { -1 };
        if self.paned.width_request() != request {
            self.paned.set_width_request(request);
        }
        if self.paned.position() != widths.left {
            self.paned.set_position(widths.left);
        }
        let adjustment = self.scroller.hadjustment();
        adjustment.set_value(Self::target(&adjustment, self.in_view()));
    }

    fn min_widths(&self) -> (i32, i32) {
        let min = |child: Option<gtk::Widget>| child.map_or(0, |child| child.measure(gtk::Orientation::Horizontal, -1).0);
        (min(self.paned.start_child()), min(self.paned.end_child()))
    }

    /// Width of the handle: what the two panels do not get.
    fn handle_width(&self) -> i32 {
        let (start, end) = (self.paned.start_child(), self.paned.end_child());
        let mut child = self.paned.first_child();
        while let Some(widget) = child {
            if Some(&widget) != start.as_ref() && Some(&widget) != end.as_ref() && widget.type_().name() == "GtkPanedHandle" {
                return widget.measure(gtk::Orientation::Horizontal, -1).0;
            }
            child = widget.next_sibling();
        }
        0
    }

    /// Whether `x` (paned coordinates) is on the divider, not in a panel.
    fn on_handle(&self, x: f64) -> bool {
        let start = f64::from(self.paned.position());
        let end = start + f64::from(self.handle_width());
        x >= start - HANDLE_TOLERANCE && x <= end + HANDLE_TOLERANCE
    }

    /// "42.50%" next to the divider, as the original shows while dragging.
    fn show_hint(&self) {
        let percent = self.ratio.get().percent_text();
        self.hint_label.set_text(&fill(&gettext("{percent}%"), &[("percent", &percent)]));
        let rect = gtk::gdk::Rectangle::new(self.paned.position(), self.paned.height() / 2, 1, 1);
        self.hint.set_pointing_to(Some(&rect));
        if !self.hint.is_visible() {
            self.hint.popup();
        }
    }
}

impl Drop for Splitter {
    fn drop(&mut self) {
        self.hint.unparent();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panel_too_narrow_for_the_divider_goes_out_of_the_window() {
        let min = (366, 366);
        // Room for both: where the divider is, nothing slides.
        assert_eq!(Widths::of(1905, 5, Ratio::HALF, min), Widths { left: 950, right: 950 });
        assert_eq!(Widths::of(1905, 5, Ratio::from_percent(70), min), Widths { left: 1330, right: 570 });
        // Dragged right past the minimum of the right panel: it keeps it,
        // out of the window on the right (1000 + 5 + 366 > 1005).
        let pushed = Widths::of(1005, 5, Ratio::from_percent(80), min);
        assert_eq!(pushed, Widths { left: 800, right: 366 });
        assert_eq!(pushed.divider_in_view(1005, 5, Ratio::from_percent(80)), 800);
        // Dragged left past the minimum of the left panel: it goes out on
        // the left, the divider stays where it was dragged.
        let pushed = Widths::of(1005, 5, Ratio::from_percent(20), min);
        assert_eq!(pushed, Widths { left: 366, right: 800 });
        assert_eq!(pushed.divider_in_view(1005, 5, Ratio::from_percent(20)), 200);
        // Back to a share both fit in: nothing slides any more.
        let back = Widths::of(1005, 5, Ratio::HALF, min);
        assert_eq!(back.left + 5 + back.right, 1005);
        // A window narrower than both minimums: both keep them.
        assert_eq!(Widths::of(600, 5, Ratio::HALF, min), Widths { left: 366, right: 366 });
    }

    #[test]
    fn ratio_and_position_convert_both_ways() {
        assert_eq!(Ratio::HALF.position(1190), Some(595));
        assert_eq!(Ratio::from_percent(30).position(1000), Some(300));
        assert_eq!(Ratio::of(300, 1000), Some(Ratio(3000)));
        assert_eq!(Ratio::of(1, 3), Some(Ratio(3333)));
        assert_eq!(Ratio::from_percent(200), Ratio(10_000));
        assert_eq!(Ratio::HALF.position(0), None);
        assert_eq!(Ratio::of(10, 0), None);
        assert_eq!(Ratio(4250).percent_text(), "42.50");
        assert_eq!(Ratio(5).percent_text(), "0.05");
    }

    #[test]
    fn dragged_pixel_survives_the_round_trip_exactly_up_to_8k() {
        for width in 1..=7680 {
            for position in 0..=width {
                let ratio = Ratio::of(position, width).unwrap();
                assert_eq!(ratio.position(width), Some(position), "width {width}, position {position}");
            }
        }
    }

    #[test]
    fn resizing_back_and_forth_does_not_drift() {
        let ratio = Ratio::of(437, 1190).unwrap();
        for width in (300..3000).step_by(7).chain((300..3000).rev().step_by(11)) {
            let _ = ratio.position(width);
        }
        assert_eq!(ratio.position(1190), Some(437));
    }

    #[test]
    fn same_share_on_any_window_width() {
        let ratio = Ratio::of(270, 900).unwrap();
        assert_eq!(ratio, Ratio(3000));
        for width in [600, 1190, 1904] {
            let position = ratio.position(width).unwrap();
            assert_eq!(Ratio::of(position, width).map(|r| (i32::from(r.0) - 3000).abs() <= 1), Some(true), "{width}");
        }
    }
}

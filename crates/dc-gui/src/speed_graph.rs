//! The total bar of the progress window as a graph of the speed: the done
//! part filled as in a bar, over it how fast each piece of it went.
//!
//! Not in the original; Jirka 12. 12. 2026, after the copy dialog of
//! Windows. Across goes the progress (not time), so the graph grows with
//! the bar; up the speed, scaled to the fastest so far. A pause shows as
//! a dip to nothing. The speed is the one of the last moment, not the
//! average since the start, so that a slowdown shows at once.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::prelude::*;

/// The speed shown: over this much time back.
const SPEED_WINDOW: Duration = Duration::from_secs(1);
/// The time remaining: from the speed over this much time back, steadier.
const ESTIMATE_WINDOW: Duration = Duration::from_secs(5);
/// Pieces of the progress the graph has across; each shows the average
/// speed of its piece.
const BUCKETS: usize = 400;
const HEIGHT: i32 = 72;
/// Lines where a next file started, at least this far apart, in pixels.
const FILE_LINES_APART: f64 = 5.0;

/// Speeds of an operation from its done amounts over time (bytes or
/// files), without GTK.
#[derive(Debug, Default)]
pub struct SpeedMeter {
    /// Done amounts of the last [`ESTIMATE_WINDOW`], oldest first.
    samples: VecDeque<(Instant, u64)>,
    /// Sum and count of the speeds seen in each piece of the progress.
    buckets: Vec<(f64, u32)>,
    /// The last piece a speed went into: pieces skipped since (a jump of
    /// the progress, a big file done at once) take its speed too.
    last_bucket: Option<usize>,
}

impl SpeedMeter {
    /// Takes the state at `now`: `done` of the operation, `fraction` of it
    /// done. Paused: speed nothing, and the samples start anew after.
    pub fn record(&mut self, now: Instant, done: u64, fraction: f64, paused: bool) {
        if self.buckets.is_empty() {
            self.buckets = vec![(0.0, 0); BUCKETS];
        }
        if paused {
            self.samples.clear();
        } else {
            // A sample older than the window stays as its start.
            while self.samples.len() > 1 && self.samples.get(1).is_some_and(|&(time, _)| now - time >= ESTIMATE_WINDOW) {
                self.samples.pop_front();
            }
            self.samples.push_back((now, done));
        }
        let speed = if paused { Some(0.0) } else { self.speed_over(SPEED_WINDOW) };
        let Some(speed) = speed else { return };
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss,
            reason = "a fraction between 0 and 1 to a piece of a few hundred"
        )]
        let bucket = ((fraction.clamp(0.0, 1.0) * BUCKETS as f64) as usize).min(BUCKETS - 1);
        let from = self.last_bucket.filter(|&last| last < bucket).map_or(bucket, |last| last + 1);
        for piece in &mut self.buckets[from..=bucket] {
            piece.0 += speed;
            piece.1 += 1;
        }
        self.last_bucket = Some(bucket);
    }

    /// The speed now, per second; `None` until there are two samples.
    pub fn speed(&self) -> Option<f64> {
        self.speed_over(SPEED_WINDOW)
    }

    /// The time `left` more takes at the speed of the last few seconds.
    pub fn remaining(&self, left: u64) -> Option<Duration> {
        let speed = self.speed_over(ESTIMATE_WINDOW)?;
        #[expect(clippy::cast_precision_loss, reason = "amounts far below the precision limit")]
        (speed > 0.0).then(|| Duration::from_secs_f64(left as f64 / speed))
    }

    /// The average speed of each piece of the progress, `None` where it
    /// has not been yet.
    pub fn pieces(&self) -> impl Iterator<Item = Option<f64>> + '_ {
        self.buckets.iter().map(|&(sum, count)| (count > 0).then(|| sum / f64::from(count)))
    }

    /// Per second over about `window` back: from the newest sample to the
    /// oldest one at most that far back, or the one just before it.
    fn speed_over(&self, window: Duration) -> Option<f64> {
        let &(now, done) = self.samples.back()?;
        let &(then, before) = self
            .samples
            .iter()
            .rev()
            .skip(1)
            .find(|&&(time, _)| now - time >= window)
            .or_else(|| self.samples.front())?;
        let seconds = (now - then).as_secs_f64();
        #[expect(clippy::cast_precision_loss, reason = "amounts far below the precision limit")]
        (seconds > 0.0).then(|| done.saturating_sub(before) as f64 / seconds)
    }
}

/// The graph: a drawing area showing a [`SpeedMeter`] and the progress,
/// with a text in its corner (how much of how much is done).
pub struct SpeedGraph {
    root: gtk::Box,
    area: gtk::DrawingArea,
    /// The speed now, at the right end of its line, as in Windows.
    speed_text: gtk::Label,
    /// How much of how much is done, under the graph.
    text: gtk::Label,
    state: Rc<RefCell<GraphState>>,
}

#[derive(Default)]
struct GraphState {
    meter: SpeedMeter,
    fraction: f64,
    /// Where each file after the first started, a fraction of the whole,
    /// in order: a dashed line each (Jirka). Files done between two
    /// looks of the window are not seen, but where the one seen before
    /// ended is known.
    file_starts: Vec<f64>,
    /// The file seen last: where it starts and ends.
    file: Option<(f64, f64)>,
}

impl GraphState {
    /// The speed at the top of the graph: the fastest piece or now.
    fn top(&self) -> f64 {
        self.meter.pieces().flatten().chain(self.meter.speed()).fold(0.0, f64::max)
    }
}

/// How high a speed is drawn, from the top of a graph `height` high:
/// the fastest at nine tenths.
fn y_of(speed: f64, top: f64, height: f64) -> f64 {
    height - (speed / top * 0.9 * height)
}

impl SpeedGraph {
    pub fn new() -> Self {
        let area = gtk::DrawingArea::builder().content_height(HEIGHT).hexpand(true).build();
        area.add_css_class("dc-speed-graph");
        let state = Rc::new(RefCell::new(GraphState::default()));
        let drawn = Rc::clone(&state);
        area.set_draw_func(move |area, cairo, width, height| {
            draw(area, cairo, f64::from(width), f64::from(height), &drawn.borrow());
        });
        let speed_text = gtk::Label::builder()
            .halign(gtk::Align::End)
            .valign(gtk::Align::Start)
            .margin_end(4)
            .css_classes(["dc-speed-graph-text"])
            .build();
        let overlay = gtk::Overlay::builder().child(&area).build();
        overlay.add_overlay(&speed_text);
        let text = gtk::Label::builder().halign(gtk::Align::End).css_classes(["dc-speed-graph-text"]).build();
        let root = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(2).build();
        root.append(&overlay);
        root.append(&text);
        Self { root, area, speed_text, text, state }
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.root
    }

    /// How much of how much is done, under the graph.
    pub fn set_text(&self, text: &str) {
        self.text.set_text(text);
    }

    /// The speed now, by its line; empty: no line (paused, starting).
    pub fn set_speed_text(&self, text: &str) {
        self.speed_text.set_text(text);
        let state = self.state.borrow();
        let speed = state.meter.speed().filter(|_| !text.is_empty());
        self.speed_text.set_visible(speed.is_some());
        if let Some(speed) = speed {
            // Under the line (Jirka), above it where there is no room under.
            let label = f64::from(self.speed_text.height().max(14));
            let height = f64::from(HEIGHT);
            let y = y_of(speed, state.top(), height);
            let top = if y + 1.0 + label <= height { y + 1.0 } else { y - label };
            #[expect(clippy::cast_possible_truncation, reason = "a position inside the graph")]
            self.speed_text.set_margin_top(top.clamp(0.0, height - label) as i32);
        }
    }

    /// Starts anew, for another operation.
    pub fn reset(&self) {
        *self.state.borrow_mut() = GraphState::default();
        self.area.queue_draw();
    }

    /// Takes the state of the operation now, see [`SpeedMeter::record`];
    /// `file`: where the file being copied starts and ends, as fractions.
    pub fn record(&self, done: u64, fraction: f64, paused: bool, file: Option<(f64, f64)>) {
        let mut state = self.state.borrow_mut();
        state.meter.record(Instant::now(), done, fraction, paused);
        state.fraction = fraction;
        if let Some((start, end)) = file
            && state.file.is_none_or(|(before, _)| start > before)
        {
            let ended = state.file.map(|(_, ended)| ended);
            for start in ended.into_iter().chain([start]) {
                if start > 0.0 && state.file_starts.last().is_none_or(|&last| start > last) {
                    state.file_starts.push(start);
                }
            }
            state.file = Some((start, end));
        }
        drop(state);
        self.area.queue_draw();
    }

    pub fn speed(&self) -> Option<f64> {
        self.state.borrow().meter.speed()
    }

    pub fn remaining(&self, left: u64) -> Option<Duration> {
        self.state.borrow().meter.remaining(left)
    }
}

/// The frame with a grid, the done part, the speeds over it as an area
/// with a line on top. Colors of the theme: the text color (`color` of
/// the area) and the accent (see `.dc-speed-graph` in `theme.rs`).
fn draw(area: &gtk::DrawingArea, cairo: &gtk::cairo::Context, width: f64, height: f64, state: &GraphState) {
    let accent = area.color();
    let set = |alpha: f32| {
        cairo.set_source_rgba(
            f64::from(accent.red()),
            f64::from(accent.green()),
            f64::from(accent.blue()),
            f64::from(accent.alpha() * alpha),
        );
    };
    // Cairo errors only on a broken surface: nothing to show then anyway.
    let _ = (|| -> Result<(), gtk::cairo::Error> {
        // The done part.
        set(0.25);
        cairo.rectangle(0.0, 0.0, width * state.fraction.clamp(0.0, 1.0), height);
        cairo.fill()?;

        // A grid of tenths across, quarters up.
        set(0.15);
        cairo.set_line_width(1.0);
        for tenth in 1..10 {
            let x = (width * f64::from(tenth) / 10.0).round() + 0.5;
            cairo.move_to(x, 0.0);
            cairo.line_to(x, height);
        }
        for quarter in 1..4 {
            let y = (height * f64::from(quarter) / 4.0).round() + 0.5;
            cairo.move_to(0.0, y);
            cairo.line_to(width, y);
        }
        cairo.stroke()?;

        let pieces: Vec<Option<f64>> = state.meter.pieces().collect();
        let top = state.top();
        let y_of = |speed: f64| y_of(speed, top, height);
        if top > 0.0 {
            #[expect(clippy::cast_precision_loss, reason = "a few hundred pieces")]
            let step = width / pieces.len() as f64;
            // Runs of pieces with a speed, each an area with a line on top.
            let mut index = 0;
            while index < pieces.len() {
                if pieces[index].is_none() {
                    index += 1;
                    continue;
                }
                let start = index;
                #[expect(clippy::cast_precision_loss, reason = "a few hundred pieces")]
                let x_of = |piece: usize| piece as f64 * step;
                cairo.move_to(x_of(start), height);
                while let Some(Some(speed)) = pieces.get(index) {
                    cairo.line_to(x_of(index), y_of(*speed));
                    cairo.line_to(x_of(index + 1), y_of(*speed));
                    index += 1;
                }
                cairo.line_to(x_of(index), height);
                cairo.close_path();
                set(0.55);
                cairo.fill_preserve()?;
                set(1.0);
                cairo.set_line_width(1.5);
                cairo.stroke()?;
            }
        }

        // In the text color (the one around the area).
        let text = area.parent().map_or_else(|| area.color(), |around| around.color());
        let set_text = |alpha: f32| {
            cairo.set_source_rgba(
                f64::from(text.red()),
                f64::from(text.green()),
                f64::from(text.blue()),
                f64::from(text.alpha() * alpha),
            );
        };

        // Where a next file started, dashed; none closer than
        // `FILE_LINES_APART` to the one before (Jirka).
        set_text(0.5);
        cairo.set_line_width(1.0);
        cairo.set_dash(&[3.0, 3.0], 0.0);
        let mut last_x = 0.0;
        for start in &state.file_starts {
            let x = (width * start).round() + 0.5;
            if x - last_x < FILE_LINES_APART {
                continue;
            }
            cairo.move_to(x, 0.0);
            cairo.line_to(x, height);
            last_x = x;
        }
        cairo.stroke()?;
        cairo.set_dash(&[], 0.0);

        // The speed now across all of it, as in Windows.
        if let Some(speed) = state.meter.speed().filter(|_| top > 0.0) {
            set_text(0.8);
            let y = y_of(speed).round() + 0.5;
            cairo.set_line_width(1.0);
            cairo.move_to(0.0, y);
            cairo.line_to(width, y);
            cairo.stroke()?;
        }

        // The frame.
        set(0.6);
        cairo.set_line_width(1.0);
        cairo.rectangle(0.5, 0.5, width - 1.0, height - 1.0);
        cairo.stroke()
    })();
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

    #[test]
    fn speed_of_the_last_second_not_the_average() {
        let mut meter = SpeedMeter::default();
        let start = Instant::now();
        // 100 per second for 10 s, then 10 per second.
        for second in 0..=10 {
            meter.record(start + SECOND * second, u64::from(second) * 100, 0.0, false);
        }
        assert_eq!(meter.speed(), Some(100.0));
        for second in 11..=12 {
            meter.record(start + SECOND * second, 1000 + u64::from(second - 10) * 10, 0.0, false);
        }
        assert_eq!(meter.speed(), Some(10.0));
    }

    #[test]
    fn remaining_from_the_last_seconds() {
        let mut meter = SpeedMeter::default();
        let start = Instant::now();
        for second in 0..=20 {
            meter.record(start + SECOND * second, u64::from(second) * 50, 0.0, false);
        }
        assert_eq!(meter.remaining(500), Some(Duration::from_secs(10)));
    }

    #[test]
    fn no_speed_from_one_sample_and_after_a_pause() {
        let mut meter = SpeedMeter::default();
        let start = Instant::now();
        meter.record(start, 0, 0.0, false);
        assert_eq!(meter.speed(), None);
        meter.record(start + SECOND, 100, 0.1, false);
        meter.record(start + SECOND * 2, 100, 0.1, true);
        assert_eq!(meter.speed(), None);
        assert_eq!(meter.remaining(100), None);
    }

    #[test]
    fn pieces_take_the_speed_where_the_progress_is_and_skipped_ones_too() {
        let mut meter = SpeedMeter::default();
        let start = Instant::now();
        meter.record(start, 0, 0.0, false);
        meter.record(start + SECOND, 100, 0.0, false);
        // A jump of the progress to a half: the pieces between get it too.
        meter.record(start + SECOND * 2, 300, 0.5, false);
        // Paused at a half: a dip there.
        meter.record(start + SECOND * 3, 300, 0.5, true);
        let pieces: Vec<Option<f64>> = meter.pieces().collect();
        assert_eq!(pieces[0], Some(100.0));
        assert_eq!(pieces[1], Some(200.0));
        assert_eq!(pieces[BUCKETS / 2 - 1], Some(200.0));
        assert_eq!(pieces[BUCKETS / 2], Some(100.0));
        assert_eq!(pieces[BUCKETS / 2 + 1], None);
    }
}

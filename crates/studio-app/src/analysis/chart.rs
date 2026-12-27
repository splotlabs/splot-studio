// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The part of the stream that the frame size chart shows.

/// The frames in view at the closest zoom.
const CLOSEST: f64 = 12.0;

/// The place and the zoom of the chart. Both have fractions of a frame, so
/// that a slow scroll moves the bars smoothly.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ChartView {
    first: f64,
    /// `None` shows all frames, also those that the scan still finds.
    span: Option<f64>,
}

/// How the user moves the chart.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ChartInput {
    /// Move by this part of the view.
    Scroll(f32),
    /// Start the view at this part of the stream.
    ScrollTo(f32),
    /// Show this many times fewer frames.
    Zoom {
        /// Above 1 to see fewer and wider frames.
        factor: f32,
        /// The part of the view that stays in place. `None` keeps the
        /// selected frame in place, or the middle.
        at: Option<f32>,
    },
    /// Show all frames.
    All,
}

#[allow(clippy::cast_precision_loss)]
impl ChartView {
    /// The number of frames in view, of `total`.
    #[must_use]
    pub fn span(self, total: u64) -> f64 {
        let total = total as f64;
        self.span.map_or(total, |span| span.min(total)).max(1.0)
    }

    /// The left edge of the view, in frames.
    #[must_use]
    pub fn first(self, total: u64) -> f64 {
        self.first
            .clamp(0.0, (total as f64 - self.span(total)).max(0.0))
    }

    /// Whether the closest zoom is not reached.
    #[must_use]
    pub fn can_zoom_in(self, total: u64) -> bool {
        self.span(total) > CLOSEST
    }

    pub(crate) fn apply(&mut self, input: ChartInput, total: u64, selected: Option<u64>) {
        let (first, span) = (self.first(total), self.span(total));
        match input {
            ChartInput::Scroll(part) => self.first = f64::from(part).mul_add(span, first),
            ChartInput::ScrollTo(part) => self.first = f64::from(part) * total as f64,
            ChartInput::Zoom { factor, at } => {
                let at = at.map_or_else(
                    || {
                        selected
                            .map(|frame| (frame as f64 + 0.5 - first) / span)
                            .filter(|at| (0.0..=1.0).contains(at))
                            .unwrap_or(0.5)
                    },
                    f64::from,
                );
                let near = (span / f64::from(factor).max(f64::MIN_POSITIVE)).max(CLOSEST);
                self.span = (near < total as f64).then_some(near);
                self.first = at.mul_add(span - self.span(total), first);
            }
            ChartInput::All => *self = Self::default(),
        }
        self.first = self.first(total);
    }

    /// Scrolls the least that shows the whole of `frame`.
    pub(super) fn reveal(&mut self, frame: u64, total: u64) {
        let (first, span) = (self.first(total), self.span(total));
        self.first = first.clamp((frame as f64 + 1.0 - span).min(frame as f64), frame as f64);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: f64, b: f64) -> bool {
        (a - b).abs() < 0.01
    }

    #[test]
    fn a_zoom_keeps_the_frame_under_the_pointer_and_a_scroll_stops_at_the_ends() {
        let mut view = ChartView::default();
        assert!(near(view.span(1_000), 1_000.0) && near(view.first(1_000), 0.0));
        let zoom = |factor| ChartInput::Zoom {
            factor,
            at: Some(0.25),
        };
        for factor in [2.0, 1.7, 1.3] {
            view.apply(zoom(factor), 1_000, None);
            let under = view.span(1_000).mul_add(0.25, view.first(1_000));
            assert!(near(under, 250.0), "{under}");
        }
        view.apply(zoom(1e6), 1_000, None);
        assert!(near(view.span(1_000), CLOSEST));
        let before = view.first(1_000);
        view.apply(ChartInput::Scroll(0.125), 1_000, None);
        assert!(near(view.first(1_000), before + 1.5));
        view.apply(ChartInput::Scroll(1e6), 1_000, None);
        assert!(near(view.first(1_000), 1_000.0 - CLOSEST));
        view.apply(ChartInput::ScrollTo(-1.0), 1_000, None);
        assert!(near(view.first(1_000), 0.0));
        // The full stream stays in view while the scan finds more frames.
        view.apply(zoom(1e-6), 1_000, None);
        assert!(near(view.span(2_000), 2_000.0));
    }

    #[test]
    fn a_selection_scrolls_the_least_and_the_buttons_zoom_around_it() {
        let mut view = ChartView::default();
        let zoom = ChartInput::Zoom {
            factor: 10.0,
            at: None,
        };
        view.apply(zoom, 1_000, Some(800));
        let place = |view: ChartView| (800.5 - view.first(1_000)) / view.span(1_000);
        assert!(near(view.span(1_000), 100.0) && near(place(view), 0.8005));
        let still = view;
        view.reveal(750, 1_000);
        assert_eq!(view, still, "a frame in view does not move the chart");
        view.reveal(700, 1_000);
        assert!(near(view.first(1_000), 700.0));
        view.reveal(900, 1_000);
        assert!(near(view.first(1_000), 801.0));
        // A selection out of view is not the centre of a zoom.
        view.apply(
            ChartInput::Zoom {
                factor: 2.0,
                at: None,
            },
            1_000,
            Some(5),
        );
        assert!(near(view.first(1_000), 826.0));
    }
}

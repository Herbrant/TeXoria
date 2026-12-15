//! The page bar's geometry: where its thumb is for a scroll position, the scroll position for
//! a place of the thumb, and where its page ticks go. All in pixels, the track's top being 0.

/// The thumb is never shorter than this, so that it can be grabbed in a long document.
pub(super) const MIN_THUMB: f32 = 32.0;
/// Ticks closer than this are not drawn: they would make a grey band.
pub(super) const MIN_TICK_GAP: f32 = 6.0;

/// A track of `height` for `content` scrolled in a `viewport` (both heights).
#[derive(Debug, Clone, Copy)]
pub(super) struct Track {
    pub height: f32,
    pub content: f32,
    pub viewport: f32,
}

impl Track {
    /// How far the content can scroll.
    fn range(&self) -> f32 {
        self.content - self.viewport
    }

    /// The thumb's start and length for the content scrolled `top` down; `None` if the content
    /// fits, or there is no track.
    pub(super) fn thumb(&self, top: f32) -> Option<(f32, f32)> {
        if self.range() <= 0.0 || self.height <= 0.0 {
            return None;
        }
        let len = (self.height * self.viewport / self.content)
            .max(MIN_THUMB)
            .min(self.height);
        let start = (self.height - len) * (top / self.range()).clamp(0.0, 1.0);
        Some((start, len))
    }

    /// How far down to scroll for the thumb to start at `start`.
    pub(super) fn top_for(&self, start: f32) -> f32 {
        let Some((_, len)) = self.thumb(0.0) else {
            return 0.0;
        };
        let free = self.height - len;
        if free <= 0.0 {
            return 0.0;
        }
        (start / free).clamp(0.0, 1.0) * self.range()
    }

    /// Where to draw a tick for each page starting at `page_tops` (content pixels), the first
    /// one aside; none if they would be closer than [`MIN_TICK_GAP`].
    pub(super) fn ticks(&self, page_tops: impl IntoIterator<Item = f32>) -> Vec<f32> {
        if self.content <= 0.0 {
            return Vec::new();
        }
        let ticks: Vec<f32> = page_tops
            .into_iter()
            .skip(1)
            .map(|top| self.height * top / self.content)
            .collect();
        let pages = ticks.len() + 1;
        if self.height / (pages as f32) < MIN_TICK_GAP {
            return Vec::new();
        }
        ticks
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const TRACK: Track = Track {
        height: 500.0,
        content: 5000.0,
        viewport: 500.0,
    };

    #[test]
    fn the_thumb_shows_the_viewport() {
        // A tenth of the content in view: a tenth of the track.
        assert_eq!(TRACK.thumb(0.0), Some((0.0, 50.0)));
        assert_eq!(TRACK.thumb(4500.0), Some((450.0, 50.0)));
        assert_eq!(TRACK.thumb(2250.0), Some((225.0, 50.0)));
        // Beyond the ends (a reload's bounce), it stays on the track.
        assert_eq!(TRACK.thumb(-10.0), Some((0.0, 50.0)));
        assert_eq!(TRACK.thumb(9000.0), Some((450.0, 50.0)));
    }

    #[test]
    fn the_thumb_can_always_be_grabbed() {
        let long = Track {
            content: 500_000.0,
            ..TRACK
        };
        assert_eq!(long.thumb(0.0), Some((0.0, MIN_THUMB)));
        assert_eq!(long.thumb(499_500.0), Some((500.0 - MIN_THUMB, MIN_THUMB)));
        // A track shorter than the minimum: the thumb fills it.
        let short = Track {
            height: 20.0,
            ..long
        };
        assert_eq!(short.thumb(1000.0), Some((0.0, 20.0)));
        assert_eq!(short.top_for(5.0), 0.0);
    }

    #[test]
    fn no_thumb_when_everything_is_in_view() {
        let fits = Track {
            content: 400.0,
            ..TRACK
        };
        assert_eq!(fits.thumb(0.0), None);
        assert_eq!(fits.top_for(100.0), 0.0);
        let hidden = Track {
            height: 0.0,
            ..TRACK
        };
        assert_eq!(hidden.thumb(0.0), None);
    }

    #[test]
    fn the_thumb_moves_the_content() {
        assert_eq!(TRACK.top_for(0.0), 0.0);
        assert_eq!(TRACK.top_for(225.0), 2250.0);
        assert_eq!(TRACK.top_for(450.0), 4500.0);
        // Dragged past the ends.
        assert_eq!(TRACK.top_for(-80.0), 0.0);
        assert_eq!(TRACK.top_for(800.0), 4500.0);
    }

    #[test]
    fn ticks_mark_the_pages_when_there_is_room() {
        let tops = [28.0, 1028.0, 2028.0, 3028.0, 4028.0];
        assert_eq!(TRACK.ticks(tops), [102.8, 202.8, 302.8, 402.8]);
        assert_eq!(TRACK.ticks([28.0]), Vec::<f32>::new());
        let dense = (0..200).map(|p| 28.0 + p as f32 * 25.0);
        assert_eq!(TRACK.ticks(dense), Vec::<f32>::new());
    }

    proptest! {
        #[test]
        fn top_for_undoes_thumb(
            height in 40.0f32..2000.0,
            viewport in 50.0f32..2000.0,
            more in 1.0f32..200_000.0,
            at in 0.0f32..1.0,
        ) {
            let track = Track { height, content: viewport + more, viewport };
            let top = more * at;
            let (start, len) = track.thumb(top).unwrap();
            prop_assert!(start >= 0.0 && start + len <= height + 0.01);
            let back = track.top_for(start);
            // Exact unless the thumb fills the track (nothing to move).
            if height - len > 1.0 {
                prop_assert!((back - top).abs() <= more * 1e-3 + 0.01, "{back} vs {top}");
            }
        }
    }
}

//! The bracket next to the cursor and the one matching it, framed (`tex_syntax::brackets`).

use std::ops::Range;

use gpui_kit::component::input::{
    EditorState, RangeDecoration, RangeDecorationCollection, RangeDecorationStyle,
};
use gpui_kit::*;

/// The frames of a buffer's editor.
pub struct BracketMatch {
    collection: RangeDecorationCollection,
    /// The pair framed now.
    pub shown: Option<(Range<usize>, Range<usize>)>,
    /// The cursor `shown` was found for (`None`: no pair was looked for).
    at: Option<usize>,
    /// The text changed since: the frames moved with it, `shown` may be stale.
    edited: bool,
    /// The frames' color (it follows the theme).
    color: Hsla,
}

impl BracketMatch {
    pub fn new(editor: &Entity<EditorState>, cx: &mut App) -> Self {
        let collection = editor.update(cx, |state, cx| {
            state.create_range_decorations_collection(vec![], cx)
        });
        Self {
            collection,
            shown: None,
            at: None,
            edited: false,
            color: Hsla::default(),
        }
    }

    /// The text changed: look again on the next update.
    pub fn invalidate(&mut self) {
        self.edited = true;
    }

    /// Frame the pair at the editor's cursor, or none if `!enabled` or text is selected (the
    /// selection is shown already).
    pub fn update(
        &mut self,
        editor: &Entity<EditorState>,
        enabled: bool,
        color: Hsla,
        cx: &mut App,
    ) {
        let state = editor.read(cx);
        let cursor = (enabled && state.selected_range().is_empty()).then(|| state.cursor());
        let recolor = color != self.color;
        if !self.edited && !recolor && cursor == self.at {
            return;
        }
        let pair = cursor
            .and_then(|at| tex_syntax::brackets::matching_pair(&state.text().to_string(), at));
        self.at = cursor;
        self.color = color;
        if !std::mem::take(&mut self.edited) && !recolor && pair == self.shown {
            return;
        }
        let decorations = pair
            .iter()
            .flat_map(|(a, b)| [a, b])
            .map(|r| {
                RangeDecoration::new(r.clone())
                    .with_style(RangeDecorationStyle::Frame)
                    .with_color(color)
            })
            .collect();
        self.collection.set(decorations, cx);
        self.shown = pair;
    }
}

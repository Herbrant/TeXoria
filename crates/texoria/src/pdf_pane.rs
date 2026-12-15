//! The PDF preview: continuous scrolling, zoom, flicker-free reloads and
//! SyncTeX forward/inverse search.
//!
//! Only pages near the viewport get elements and bitmaps. On reload the
//! previous bitmaps stay on screen until the new ones are rasterized, so the
//! preview never flashes blank while you type.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{
    ActiveTheme, Icon, Selectable as _, Sizable, button::Button, button::ButtonVariants, h_flex,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pdf_view::{
    Bitmap, Event as RenderEvent, Hit, Link, LinkTarget, PageSize, Query, RenderKey, Renderer,
    TextChar,
};
use synctex::{Rect, SyncTex};

use crate::assets::Glyph;
use crate::tasks::Background as _;
use crate::ui;

mod scrubber;
use scrubber::Track;

const MARGIN: f32 = 28.0;
const GAP: f32 = 18.0;
const MIN_ZOOM: f32 = 0.25;
const MAX_ZOOM: f32 = 6.0;
/// Pages around the viewport kept rasterized (and their bitmaps retained).
const RENDER_AHEAD: usize = 1;
const KEEP_AROUND: usize = 6;
/// At most this many bytes of bitmaps kept for the pages around (a page is 8 MB at 100% on a
/// Retina display, and its bitmap is also in the GPU's memory). The pages visible and those
/// rasterized ahead are kept whatever their size.
const KEEP_BYTES: usize = 64 << 20;
/// How long the scale must stay put (a live resize changes it on every frame)
/// before the pages are rasterized at it.
const SCALE_SETTLE: Duration = Duration::from_millis(150);
/// How far the pages move for a wheel or trackpad movement, relative to the movement.
const SCROLL_SPEED: f32 = 1.5;
/// The page bar's width (with its border), and the room above and below its track.
const PAGE_BAR: f32 = 14.0;
const PAGE_BAR_PAD: f32 = 4.0;

actions!(
    pdf,
    [
        NextPage,
        PreviousPage,
        FirstPage,
        LastPage,
        GoToPage,
        FitPage,
        FindInPdf,
        CloseFind,
        CopyText
    ]
);

#[derive(Debug, Clone, Copy, PartialEq)]
enum Zoom {
    FitWidth,
    /// The whole page in the pane.
    FitPage,
    Fixed(f32),
}

pub enum PdfPaneEvent {
    /// The user cmd/ctrl-clicked a point that maps back to the source.
    InverseSearch { file: PathBuf, line: u32 },
    /// Save a copy of the PDF somewhere.
    Export,
    /// Move the preview to a window of its own, or back.
    ToggleWindow,
}

struct Shown {
    key: RenderKey,
    image: Arc<RenderImage>,
    /// The bitmap's size in bytes.
    bytes: usize,
}

/// A place in the document: a page, and how far down it (its height being 1).
#[derive(Debug, Clone, Copy, PartialEq)]
struct Place {
    page: usize,
    down: f32,
}

/// A place kept while the pane moves to another window, and how far the
/// pane was last scrolled to show it.
#[derive(Debug, Clone, Copy)]
struct KeptPlace {
    place: Place,
    at: Option<Pixels>,
}

/// Text selected by dragging on a page, between two points (PDF points).
struct Selection {
    page: usize,
    anchor: (f32, f32),
    head: (f32, f32),
    dragging: bool,
}

/// The find bar: its field and what it found.
struct Find {
    input: Entity<InputState>,
    match_case: bool,
    hits: Vec<Hit>,
    current: Option<usize>,
    /// Of the search whose hits are awaited.
    id: u64,
    searching: bool,
    /// The text searched last.
    searched: String,
    /// Whether the awaited hits are a new search, revealed when they come
    /// (else the same search in a new document: the reader stays put).
    reveal: bool,
    _subscription: Subscription,
    _debounce: Task<()>,
}

struct Highlight {
    page: usize,
    rects: Vec<Rect>,
    id: usize,
}

pub struct PdfPane {
    renderer: Option<Renderer>,
    error: Option<SharedString>,
    /// Bumped on every `load`.
    generation: u64,
    /// Generation of the document the renderer actually holds: a reload
    /// that fails to open keeps the previous one.
    doc_generation: u64,
    pages: Vec<PageSize>,
    shown: HashMap<usize, Shown>,
    synctex: Option<Arc<SyncTex>>,
    /// SyncTeX data for an in-flight load, adopted together with its PDF.
    pending_synctex: Option<Arc<SyncTex>>,
    zoom: Zoom,
    scroll: ScrollHandle,
    viewport: Size<Pixels>,
    /// Device pixels per pixel of the window's display, as of the last frame.
    scale_factor: f32,
    /// The scale the pages are rasterized at, in device pixels per point
    /// (thousandths), and when the wanted one last changed.
    scale_milli: u32,
    scale_changed: Option<Instant>,
    _scale_settle: Task<()>,
    highlight: Option<Highlight>,
    highlight_seq: usize,
    dark: bool,
    to_drop: Vec<Arc<RenderImage>>,
    last_request: Vec<RenderKey>,
    /// Scroll position to restore once the new layout is known.
    pending_scroll: Option<Point<Pixels>>,
    /// Taken on a click, so that ⌘= and ⌘- zoom the PDF instead of resizing
    /// the editor's text.
    focus: FocusHandle,
    /// The links of the pages asked for so far (they are asked once).
    links: HashMap<usize, Vec<Link>>,
    asked_links: HashSet<usize>,
    find: Option<Find>,
    find_seq: u64,
    /// The characters of the pages asked for so far (to select text).
    texts: HashMap<usize, Vec<TextChar>>,
    asked_text: HashSet<usize>,
    selection: Option<Selection>,
    /// Shown in a window of its own rather than next to the editor.
    detached: bool,
    /// Where the top of the viewport was before moving to another window,
    /// scrolled to again whenever the viewport changes (the new window's
    /// size comes in a few frames, and its width changes the zoom) until
    /// the reader scrolls.
    keep_place: Option<KeptPlace>,
    /// Snapshots and texts asked for by the agents' tools.
    snapshots: HashMap<u64, smol::channel::Sender<Option<Bitmap>>>,
    texts_wanted: HashMap<u64, smol::channel::Sender<Option<String>>>,
    query_seq: u64,
    /// The "go to page" field of the toolbar, while it is open.
    page_input: Option<Entity<InputState>>,
    _page_input: Option<Subscription>,
    /// Whether the page bar is shown beside the pages ([`PdfPane::set_page_bar`]).
    page_bar: bool,
    /// Whether the last frame had the page bar: the pages' room is known a frame later.
    page_bar_drawn: bool,
    /// While the page bar's thumb is dragged: where it was grabbed, in pixels from its start.
    scrub: Option<f32>,
    _events: Task<()>,
    /// The renderer's events, which tests hand over themselves ([`PdfPane::pump`]): GPUI's
    /// test scheduler must not be woken by the renderer's thread.
    #[cfg(test)]
    rx: smol::channel::Receiver<RenderEvent>,
    _highlight_timer: Task<()>,
}

impl EventEmitter<PdfPaneEvent> for PdfPane {}

impl PdfPane {
    pub fn new(library_dirs: Vec<PathBuf>, cx: &mut Context<Self>) -> Self {
        let (tx, rx) = smol::channel::unbounded::<RenderEvent>();
        let (renderer, error) = match Renderer::new(library_dirs, move |e| {
            let _ = tx.send_blocking(e);
        }) {
            Ok(r) => (Some(r), None),
            Err(e) => {
                log::error!("{e}");
                (
                    None,
                    Some(SharedString::from(format!("PDF preview unavailable: {e}"))),
                )
            }
        };
        #[cfg(not(test))]
        let events = cx.forward(rx, |this, event, cx| this.on_render_event(event, cx));
        #[cfg(test)]
        let events = Task::ready(());
        PdfPane {
            renderer,
            error,
            generation: 0,
            doc_generation: 0,
            pages: Vec::new(),
            shown: HashMap::new(),
            synctex: None,
            pending_synctex: None,
            zoom: Zoom::FitWidth,
            scroll: ScrollHandle::new(),
            viewport: Size::default(),
            scale_factor: 1.0,
            scale_milli: 0,
            scale_changed: None,
            _scale_settle: Task::ready(()),
            highlight: None,
            highlight_seq: 0,
            dark: false,
            to_drop: Vec::new(),
            last_request: Vec::new(),
            pending_scroll: None,
            focus: cx.focus_handle(),
            links: HashMap::new(),
            asked_links: HashSet::new(),
            find: None,
            find_seq: 0,
            texts: HashMap::new(),
            asked_text: HashSet::new(),
            selection: None,
            detached: false,
            keep_place: None,
            snapshots: HashMap::new(),
            texts_wanted: HashMap::new(),
            query_seq: 0,
            page_input: None,
            _page_input: None,
            page_bar: false,
            page_bar_drawn: false,
            scrub: None,
            _events: events,
            #[cfg(test)]
            rx,
            _highlight_timer: Task::ready(()),
        }
    }

    /// Load (or reload) a PDF and its SyncTeX data from disk.
    pub fn load(&mut self, pdf: PathBuf, synctex: Option<PathBuf>, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        cx.background_then(
            move || {
                let bytes = std::fs::read(&pdf);
                let st = synctex.and_then(|p| SyncTex::open(&p).ok()).map(Arc::new);
                (bytes, st)
            },
            move |this, loaded, cx| {
                // A newer load superseded this one while it was reading.
                if this.generation != generation {
                    return;
                }
                match loaded {
                    (Ok(bytes), st) => {
                        this.pending_synctex = st;
                        if let Some(r) = &this.renderer {
                            r.load(generation, bytes);
                        }
                    }
                    (Err(e), _) => log::warn!("reading PDF: {e}"),
                }
                cx.notify();
            },
        )
        .detach();
    }

    /// Apply the renderer's events received so far.
    #[cfg(test)]
    pub(crate) fn pump(&mut self, cx: &mut Context<Self>) {
        while let Ok(event) = self.rx.try_recv() {
            self.on_render_event(event, cx);
        }
    }

    fn on_render_event(&mut self, event: RenderEvent, cx: &mut Context<Self>) {
        match event {
            RenderEvent::Loaded { generation, pages } => {
                if generation != self.generation {
                    return;
                }
                // Keep the reading position across reloads.
                if !self.pages.is_empty() {
                    self.pending_scroll = Some(self.scroll.offset());
                }
                self.doc_generation = generation;
                self.links.clear();
                self.asked_links.clear();
                self.texts.clear();
                self.asked_text.clear();
                self.selection = None;
                // Hits move with the text.
                self.search_again(cx);
                self.synctex = self.pending_synctex.take();
                self.pages = pages;
                self.error = None;
                self.last_request.clear();
                // Bitmaps for pages that no longer exist must go.
                let n = self.pages.len();
                let gone: Vec<usize> = self.shown.keys().copied().filter(|p| *p >= n).collect();
                for p in gone {
                    if let Some(s) = self.shown.remove(&p) {
                        self.to_drop.push(s.image);
                    }
                }
            }
            RenderEvent::LoadFailed { generation, error } => {
                if generation == self.generation {
                    log::warn!("opening PDF: {error}");
                    if self.pages.is_empty() {
                        self.error = Some(format!("Could not open PDF: {error}").into());
                    }
                    // The renderer dropped queued requests when the load
                    // arrived; ask again for the still-loaded document.
                    self.last_request.clear();
                }
            }
            RenderEvent::Rendered { key, bitmap } => {
                if key.page >= self.pages.len() {
                    return;
                }
                let newer = self.shown.get(&key.page).is_none_or(|s| {
                    key.generation > s.key.generation
                        || (key.generation == s.key.generation && key != s.key)
                });
                if !newer {
                    return;
                }
                let bytes = bitmap.bgra.len();
                if let Some(image) = to_render_image(bitmap)
                    && let Some(old) = self.shown.insert(key.page, Shown { key, image, bytes })
                {
                    self.to_drop.push(old.image);
                }
            }
            RenderEvent::Links {
                generation,
                page,
                links,
            } => {
                if generation == self.doc_generation {
                    self.links.insert(page, links);
                }
            }
            RenderEvent::Found { id, hits, .. } => {
                if let Some(f) = self.find.as_mut().filter(|f| f.id == id) {
                    f.searching = false;
                    f.hits = hits;
                    let (reveal, current) = (f.reveal, f.current);
                    // The first hit from where the reader is.
                    let here = self.current_page();
                    let f = self.find.as_mut().unwrap();
                    let first = f
                        .hits
                        .iter()
                        .position(|h| h.page >= here)
                        .or((!f.hits.is_empty()).then_some(0));
                    if reveal {
                        f.current = first;
                        self.reveal_hit(cx);
                    } else {
                        // A rebuild: the same hit, without scrolling to it.
                        f.current = current.filter(|c| *c < f.hits.len()).or(first);
                    }
                }
            }
            RenderEvent::PageText {
                generation,
                page,
                chars,
            } => {
                if generation == self.doc_generation {
                    self.texts.insert(page, chars);
                }
            }
            RenderEvent::Snapshot { id, bitmap } => {
                if let Some(tx) = self.snapshots.remove(&id) {
                    let _ = tx.try_send(bitmap);
                }
                return;
            }
            RenderEvent::Text { id, text } => {
                if let Some(tx) = self.texts_wanted.remove(&id) {
                    let _ = tx.try_send(text);
                }
                return;
            }
        }
        cx.notify();
    }

    pub fn set_dark(&mut self, dark: bool, cx: &mut Context<Self>) {
        if self.dark != dark {
            self.dark = dark;
            self.last_request.clear();
            cx.notify();
        }
    }

    // ── Geometry ─────────────────────────────────────────────────────────

    fn geometry(&self) -> Geometry<'_> {
        Geometry {
            pages: &self.pages,
            viewport: self.viewport,
            zoom: self.zoom,
            scale_factor: self.scale_factor,
        }
    }

    fn zoom_factor(&self) -> f32 {
        self.geometry().zoom_factor()
    }

    /// Page rectangles in content coordinates (pixels), plus content size.
    fn layout(&self, zoom: f32) -> (Vec<Bounds<Pixels>>, Size<Pixels>) {
        self.geometry().layout(zoom)
    }

    fn set_zoom(&mut self, zoom: Zoom, anchor: Option<Point<Pixels>>, cx: &mut Context<Self>) {
        let old = self.zoom_factor();
        self.zoom = match zoom {
            Zoom::Fixed(z) => Zoom::Fixed(z.clamp(MIN_ZOOM, MAX_ZOOM)),
            z => z,
        };
        let new = self.zoom_factor();
        // Keep the content point under the anchor (or the viewport center)
        // fixed while zooming.
        let anchor = anchor.unwrap_or(point(self.viewport.width / 2.0, self.viewport.height / 2.0));
        let offset = self.scroll.offset();
        let ratio = new / old;
        let cx_ = (anchor.x - offset.x) * ratio - anchor.x;
        let cy_ = (anchor.y - offset.y) * ratio - anchor.y;
        self.pending_scroll = Some(point(-cx_, -cy_));
        cx.notify();
    }

    pub fn zoom_in(&mut self, cx: &mut Context<Self>) {
        let z = self.zoom_factor() * 1.2;
        self.set_zoom(Zoom::Fixed(z), None, cx);
    }

    pub fn zoom_out(&mut self, cx: &mut Context<Self>) {
        let z = self.zoom_factor() / 1.2;
        self.set_zoom(Zoom::Fixed(z), None, cx);
    }

    pub fn zoom_to_fit(&mut self, cx: &mut Context<Self>) {
        self.set_zoom(Zoom::FitWidth, None, cx);
    }

    pub fn fit_page(&mut self, cx: &mut Context<Self>) {
        self.set_zoom(Zoom::FitPage, None, cx);
        let page = self.current_page();
        self.go_to(page, None, cx);
    }

    // ── Pages ────────────────────────────────────────────────────────────

    /// The page in the middle of the viewport (0-based).
    pub fn current_page(&self) -> usize {
        self.geometry().current_page(-self.scroll.offset().y)
    }

    /// Scroll to `page` (0-based), at `y` points from its top if given.
    pub fn go_to(&mut self, page: usize, y: Option<f32>, cx: &mut Context<Self>) {
        let zoom = self.zoom_factor();
        let (rects, _) = self.layout(zoom);
        let Some(r) = rects.get(page.min(rects.len().saturating_sub(1))) else {
            return;
        };
        let top = match y {
            Some(y) => r.origin.y + px(y * zoom) - px(MARGIN),
            None => r.origin.y - px(MARGIN),
        };
        let offset = self.scroll.offset();
        self.pending_scroll = Some(point(offset.x, -top.max(px(0.))));
        cx.notify();
    }

    fn step_page(&mut self, delta: isize, cx: &mut Context<Self>) {
        let page = (self.current_page() as isize + delta).max(0) as usize;
        self.go_to(page, None, cx);
    }

    // ── Find ─────────────────────────────────────────────────────────────

    /// Show the find bar (⌘F in the preview) with its text selected.
    pub fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.find.is_none() {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("Find in PDF"));
            let subscription =
                cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, _, cx| match ev {
                    // Enter, for one, changes nothing.
                    InputEvent::Change
                        if this
                            .find
                            .as_ref()
                            .is_some_and(|f| *f.input.read(cx).value() != *f.searched) =>
                    {
                        this.search(Duration::from_millis(250), cx)
                    }
                    InputEvent::PressEnter { shift, .. } => {
                        this.next_hit(if *shift { -1 } else { 1 }, cx)
                    }
                    _ => {}
                });
            self.find = Some(Find {
                input,
                match_case: false,
                hits: Vec::new(),
                current: None,
                id: 0,
                searching: false,
                _subscription: subscription,
                searched: String::new(),
                reveal: true,
                _debounce: Task::ready(()),
            });
        }
        if let Some(f) = &self.find {
            f.input.update(cx, |i, cx| {
                i.focus(window, cx);
                i.select_all(window, cx);
            });
        }
        cx.notify();
    }

    fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.find.take().is_some() {
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    /// Search for the find bar's text after `delay`.
    fn search(&mut self, delay: Duration, cx: &mut Context<Self>) {
        self.search_with(delay, true, cx);
    }

    /// The same search in a new document.
    fn search_again(&mut self, cx: &mut Context<Self>) {
        self.search_with(Duration::ZERO, false, cx);
    }

    fn search_with(&mut self, delay: Duration, reveal: bool, cx: &mut Context<Self>) {
        let Some(f) = &mut self.find else {
            return;
        };
        self.find_seq += 1;
        let id = self.find_seq;
        f.id = id;
        f.reveal = reveal;
        let text = f.input.read(cx).value().to_string();
        f.searched = text.clone();
        let match_case = f.match_case;
        if text.trim().is_empty() {
            f.hits.clear();
            f.current = None;
            f.searching = false;
            cx.notify();
            return;
        }
        f.searching = true;
        f._debounce = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            this.update(cx, |this, _| {
                if let Some(r) = &this.renderer {
                    r.query(Query::Search {
                        id,
                        text,
                        match_case,
                        whole_word: false,
                    });
                }
            })
            .ok();
        });
        cx.notify();
    }

    fn next_hit(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(f) = &mut self.find else {
            return;
        };
        let n = f.hits.len() as isize;
        if n == 0 {
            return;
        }
        f.current = Some(f.current.map_or(0, |c| (c as isize + delta).rem_euclid(n)) as usize);
        self.reveal_hit(cx);
    }

    /// Scroll the current hit into view, a third of the way down.
    fn reveal_hit(&mut self, cx: &mut Context<Self>) {
        let Some(hit) = self
            .find
            .as_ref()
            .and_then(|f| f.hits.get(f.current?))
            .cloned()
        else {
            cx.notify();
            return;
        };
        let y = hit.rects.first().map_or(0.0, |r| r.y);
        let above = f32::from(self.viewport.height) * 0.33 / self.zoom_factor();
        self.go_to(hit.page, Some((y - above).max(0.0)), cx);
    }

    fn render_find(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let f = self.find.as_ref()?;
        let count: SharedString = if f.searching {
            "…".into()
        } else if f.input.read(cx).value().is_empty() {
            "".into()
        } else if f.hits.is_empty() {
            "No results".into()
        } else {
            format!("{} of {}", f.current.map_or(0, |c| c + 1), f.hits.len()).into()
        };
        Some(
            floating_bar(cx)
                .top(px(10.))
                .right(px(14.) + self.page_bar_width())
                .gap_1()
                .p_1()
                .child(
                    div()
                        .w(px(200.))
                        .debug_selector(|| "pdf-find-input".into())
                        .child(Input::new(&f.input).small()),
                )
                .child(div().min_w(px(56.)).child(count))
                .child(
                    Button::new("pdf-find-case")
                        .ghost()
                        .xsmall()
                        .icon(Glyph::CaseSensitive)
                        .tooltip("Match Case")
                        .selected(f.match_case)
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(f) = &mut this.find {
                                f.match_case = !f.match_case;
                            }
                            this.search(Duration::ZERO, cx);
                        })),
                )
                .child(
                    Button::new("pdf-find-prev")
                        .ghost()
                        .xsmall()
                        .icon(Glyph::PrevChange)
                        .tooltip("Previous (⇧↵)")
                        .on_click(cx.listener(|this, _, _, cx| this.next_hit(-1, cx))),
                )
                .child(
                    Button::new("pdf-find-next")
                        .ghost()
                        .xsmall()
                        .icon(Glyph::NextChange)
                        .tooltip("Next (↵)")
                        .on_click(cx.listener(|this, _, _, cx| this.next_hit(1, cx))),
                )
                .child(
                    Button::new("pdf-find-close")
                        .ghost()
                        .xsmall()
                        .icon(Glyph::Close)
                        .on_click(cx.listener(|this, _, window, cx| this.close_find(window, cx))),
                ),
        )
    }

    /// Open the toolbar's "go to page" field.
    pub fn prompt_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pages.is_empty() {
            return;
        }
        let current = (self.current_page() + 1).to_string();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(current));
        input.update(cx, |i, cx| {
            i.focus(window, cx);
            i.select_all(window, cx);
        });
        self._page_input = Some(cx.subscribe_in(
            &input,
            window,
            |this, input, ev: &InputEvent, window, cx| match ev {
                InputEvent::PressEnter { .. } => {
                    let n = input.read(cx).value().trim().parse::<usize>().ok();
                    this.close_page_input(window, cx);
                    if let Some(n) = n {
                        this.go_to(n.saturating_sub(1), None, cx);
                    }
                }
                InputEvent::Blur => this.close_page_input(window, cx),
                _ => {}
            },
        ));
        self.page_input = Some(input);
        cx.notify();
    }

    fn close_page_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.page_input.take().is_some() {
            self._page_input = None;
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    // ── SyncTeX ──────────────────────────────────────────────────────────

    /// Source → PDF: scroll to and briefly highlight `line` of `file`.
    pub fn forward_search(&mut self, file: &Path, line: u32, cx: &mut Context<Self>) -> bool {
        let Some(loc) = self.synctex.as_ref().and_then(|s| s.forward(file, line)) else {
            return false;
        };
        let zoom = self.zoom_factor();
        let (rects, content) = self.layout(zoom);
        let Some(page) = rects.get(loc.page) else {
            return false;
        };
        let first = loc.rects[0];
        let target_y = page.origin.y + px(first.y * zoom) - self.viewport.height * 0.35;
        let max_y = (content.height - self.viewport.height).max(px(0.));
        let offset = self.scroll.offset();
        self.pending_scroll = Some(point(offset.x, -target_y.clamp(px(0.), max_y)));

        self.highlight_seq += 1;
        self.highlight = Some(Highlight {
            page: loc.page,
            rects: loc.rects,
            id: self.highlight_seq,
        });
        let id = self.highlight_seq;
        self._highlight_timer = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1800))
                .await;
            this.update(cx, |this, cx| {
                if this.highlight.as_ref().is_some_and(|h| h.id == id) {
                    this.highlight = None;
                    cx.notify();
                }
            })
            .ok();
        });
        cx.notify();
        true
    }

    /// The page under a window position, and the position in its points;
    /// `page` forces that page (a drag that left it).
    fn page_point(
        &self,
        position: Point<Pixels>,
        page: Option<usize>,
    ) -> Option<(usize, f32, f32)> {
        let p = position - self.scroll.bounds().origin - self.scroll.offset();
        self.geometry().page_point(p, page)
    }

    /// The characters selected, as a range of the page's text.
    fn selected_range(&self) -> Option<(usize, std::ops::Range<usize>)> {
        let s = self.selection.as_ref()?;
        let chars = self.texts.get(&s.page)?;
        let a = pdf_view::nearest_char(chars, s.anchor.0, s.anchor.1)?;
        let b = pdf_view::nearest_char(chars, s.head.0, s.head.1)?;
        Some((s.page, a.min(b)..a.max(b) + 1))
    }

    fn copy_text(&mut self, cx: &mut Context<Self>) {
        let Some((page, range)) = self.selected_range() else {
            return;
        };
        let text = pdf_view::text_of(&self.texts[&page], range);
        if !text.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn on_mouse_move(&mut self, ev: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = self.selection.as_ref().filter(|s| s.dragging) else {
            return;
        };
        if ev.pressed_button != Some(MouseButton::Left) {
            return;
        }
        if let Some((_, x, y)) = self.page_point(ev.position, Some(s.page)) {
            let s = self.selection.as_mut().unwrap();
            s.head = (x, y);
            cx.notify();
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(s) = &mut self.selection {
            s.dragging = false;
            // A click, not a drag: nothing selected.
            if s.anchor == s.head {
                self.selection = None;
            }
            cx.notify();
        }
    }

    /// The wheel or the trackpad: zoom with ⌘ (or ctrl), else scroll. GPUI's own scrolling
    /// moves along an event's larger component only: a trackpad's events are never quite
    /// vertical, and one leaning sideways was lost (pages that fit the width cannot move
    /// sideways), which made the scrolling stutter. Here both components move the pages.
    fn on_scroll_wheel(
        &mut self,
        ev: &ScrollWheelEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        if ev.modifiers.secondary() || ev.modifiers.control {
            let dy = f32::from(ev.delta.pixel_delta(px(16.)).y);
            let factor = (1.0 + dy / 400.0).clamp(0.8, 1.25);
            let origin = self.scroll.bounds().origin;
            let z = self.zoom_factor() * factor;
            self.set_zoom(Zoom::Fixed(z), Some(ev.position - origin), cx);
            return;
        }
        let delta = ev.delta.pixel_delta(window.line_height()) * SCROLL_SPEED;
        let (offset, max) = (self.scroll.offset(), self.scroll.max_offset());
        let moved = point(
            (offset.x + delta.x).clamp(-max.x, px(0.)),
            (offset.y + delta.y).clamp(-max.y, px(0.)),
        );
        if moved != offset {
            self.scroll.set_offset(moved);
            cx.notify();
        }
    }

    fn on_mouse_down(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // Before an inverse search, which moves the focus to the editor.
        window.focus(&self.focus, cx);
        if !ev.modifiers.secondary() && ev.click_count < 2 {
            // Start selecting text.
            self.selection = self
                .page_point(ev.position, None)
                .map(|(page, x, y)| Selection {
                    page,
                    anchor: (x, y),
                    head: (x, y),
                    dragging: true,
                });
            if let Some(page) = self.selection.as_ref().map(|s| s.page)
                && self.asked_text.insert(page)
                && let Some(r) = &self.renderer
            {
                r.query(Query::PageText { page });
            }
            cx.notify();
            return;
        }
        let Some(st) = self.synctex.clone() else {
            return;
        };
        let Some((page, x, y)) = self.page_point(ev.position, None) else {
            return;
        };
        if let Some(loc) = st.inverse(page, x, y) {
            cx.emit(PdfPaneEvent::InverseSearch {
                file: loc.file,
                line: loc.line,
            });
        }
    }

    // ── Page bar ─────────────────────────────────────────────────────────

    /// Show or hide the page bar beside the pages, a scrollbar to move quickly through them.
    pub fn set_page_bar(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.page_bar != on {
            self.page_bar = on;
            self.scrub = None;
            cx.notify();
        }
    }

    /// The room the page bar takes on the right.
    fn page_bar_width(&self) -> Pixels {
        if self.page_bar { px(PAGE_BAR) } else { px(0.) }
    }

    /// The page bar's track for pages taking `content`, and the window's y of its top.
    fn page_track(&self, content: Size<Pixels>) -> (Track, Pixels) {
        let viewport = f32::from(self.viewport.height);
        let track = Track {
            height: viewport - 2.0 * PAGE_BAR_PAD,
            content: f32::from(content.height),
            viewport,
        };
        (track, self.scroll.bounds().origin.y + px(PAGE_BAR_PAD))
    }

    /// A press on the page bar: grab the thumb, or bring it under the pointer.
    fn on_page_bar_down(
        &mut self,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // So that the keys go on zooming and paging the PDF.
        window.focus(&self.focus, cx);
        cx.stop_propagation();
        let (_, content) = self.layout(self.zoom_factor());
        let (track, origin) = self.page_track(content);
        let Some((start, len)) = track.thumb(-f32::from(self.scroll.offset().y)) else {
            return;
        };
        let y = f32::from(ev.position.y - origin);
        let grab = if (start..=start + len).contains(&y) {
            y - start
        } else {
            len / 2.0
        };
        self.scrub = Some(grab);
        self.scrub_to(ev.position.y, cx);
    }

    /// Move the pages for the thumb dragged to the window's `y`.
    fn scrub_to(&mut self, y: Pixels, cx: &mut Context<Self>) {
        let Some(grab) = self.scrub else {
            return;
        };
        let (_, content) = self.layout(self.zoom_factor());
        let (track, origin) = self.page_track(content);
        let top = track.top_for(f32::from(y - origin) - grab);
        let offset = self.scroll.offset();
        self.scroll.set_offset(point(offset.x, px(-top)));
        // The page shown next to the thumb, too.
        cx.notify();
    }

    fn end_scrub(&mut self, cx: &mut Context<Self>) {
        if self.scrub.take().is_some() {
            cx.notify();
        }
    }

    /// The page bar: a track with the pages' ticks and a thumb for the viewport. Dragging the
    /// thumb goes on wherever the pointer goes, so the pointer is followed in the whole window
    /// (an element only hears the moves over it), and from the frame drawn before the press.
    fn render_page_bar(
        &self,
        rects: &[Bounds<Pixels>],
        content: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let (track, _) = self.page_track(content);
        let thumb = track.thumb(-f32::from(self.scroll.offset().y));
        let ticks = track.ticks(rects.iter().map(|r| f32::from(r.origin.y)));
        let dragging = self.scrub.is_some();
        let (thumb_color, thumb_hover, tick_color) = (
            theme.scrollbar_thumb,
            theme.scrollbar_thumb_hover,
            theme.border,
        );
        let pane = cx.entity().downgrade();
        div()
            .id("pdf-page-bar")
            .relative()
            .flex_none()
            .w(px(PAGE_BAR))
            .h_full()
            .border_l_1()
            .border_color(theme.border)
            .bg(theme.muted)
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_page_bar_down))
            .on_scroll_wheel(cx.listener(Self::on_scroll_wheel))
            .children(ticks.into_iter().map(move |y| {
                div()
                    .absolute()
                    .left(px(4.))
                    .right(px(4.))
                    .top(px(PAGE_BAR_PAD + y))
                    .h(px(1.))
                    .bg(tick_color)
            }))
            .children(thumb.map(|(start, len)| {
                div()
                    .absolute()
                    .left(px(3.))
                    .right(px(3.))
                    .top(px(PAGE_BAR_PAD + start))
                    .h(px(len))
                    .rounded(px(3.))
                    .bg(if dragging { thumb_hover } else { thumb_color })
                    .hover(move |s| s.bg(thumb_hover))
            }))
            .child(
                canvas(
                    |_, _, _| (),
                    move |_, _, window, _| {
                        window.on_mouse_event({
                            let pane = pane.clone();
                            move |ev: &MouseMoveEvent, phase, _, cx| {
                                if phase != DispatchPhase::Bubble {
                                    return;
                                }
                                let _ = pane.update(cx, |p, cx| {
                                    match (p.scrub, ev.pressed_button) {
                                        (None, _) => {}
                                        (Some(_), Some(MouseButton::Left)) => {
                                            p.scrub_to(ev.position.y, cx)
                                        }
                                        // Released outside the window.
                                        (Some(_), _) => p.end_scrub(cx),
                                    }
                                });
                            }
                        });
                        window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                            if phase == DispatchPhase::Bubble {
                                let _ = pane.update(cx, |p, cx| p.end_scrub(cx));
                            }
                        });
                    },
                )
                .absolute()
                .size_full(),
            )
    }

    /// While the thumb is dragged, the page it shows, next to it.
    fn render_scrub_label(
        &self,
        content: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        self.scrub?;
        let (track, _) = self.page_track(content);
        let (start, len) = track.thumb(-f32::from(self.scroll.offset().y))?;
        const HEIGHT: f32 = 24.0;
        Some(
            floating_bar(cx)
                .debug_selector(|| "pdf-scrub-label".into())
                .right(px(PAGE_BAR + 6.))
                .top(px(PAGE_BAR_PAD + start + len / 2.0 - HEIGHT / 2.0))
                .h(px(HEIGHT))
                .px_2()
                .child(format!(
                    "{} / {}",
                    self.current_page() + 1,
                    self.pages.len()
                )),
        )
    }

    // ── Rendering ────────────────────────────────────────────────────────

    /// Ask the renderer for whatever visible pages lack a sharp bitmap at
    /// `scale_milli`.
    fn request_bitmaps(&mut self, visible: &[usize], scale_milli: u32, cx: &mut Context<Self>) {
        if self.renderer.is_none() {
            return;
        }
        let scale_milli = self.settled_scale(scale_milli, cx);
        let mut wanted: Vec<RenderKey> = Vec::new();
        for page in render_order(visible, self.pages.len()) {
            let key = RenderKey {
                generation: self.doc_generation,
                page,
                scale_milli,
                dark: self.dark,
            };
            if self.shown.get(&page).is_none_or(|s| s.key != key) {
                wanted.push(key);
            }
        }
        if wanted != self.last_request
            && let Some(renderer) = &self.renderer
        {
            renderer.request(wanted.clone());
            self.last_request = wanted;
        }
    }

    /// The scale to rasterize at for `wanted`: at once after a pause, but
    /// while it keeps changing the pages stay at the last one (stretched)
    /// until it settles.
    fn settled_scale(&mut self, wanted: u32, cx: &mut Context<Self>) -> u32 {
        if wanted == self.scale_milli {
            return wanted;
        }
        let now = cx.background_executor().now();
        let changing = self
            .scale_changed
            .is_some_and(|t| now.saturating_duration_since(t) < SCALE_SETTLE);
        self.scale_changed = Some(now);
        if changing {
            self._scale_settle = cx.spawn(async move |this, cx| {
                cx.background_executor().timer(SCALE_SETTLE).await;
                this.update(cx, |_, cx| cx.notify()).ok();
            });
        } else {
            self.scale_milli = wanted;
        }
        self.scale_milli
    }

    // ── For the agents ───────────────────────────────────────────────────

    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    /// A bitmap of `page` (0-based) at `scale` pixels per point.
    pub fn snapshot(&mut self, page: usize, scale: f32) -> smol::channel::Receiver<Option<Bitmap>> {
        let (tx, rx) = smol::channel::bounded(1);
        match &self.renderer {
            Some(r) => {
                self.query_seq += 1;
                self.snapshots.insert(self.query_seq, tx);
                r.query(Query::Snapshot {
                    id: self.query_seq,
                    page,
                    scale,
                });
            }
            None => {
                let _ = tx.try_send(None);
            }
        }
        rx
    }

    /// The text of `page` (0-based), or of every page.
    pub fn text(&mut self, page: Option<usize>) -> smol::channel::Receiver<Option<String>> {
        let (tx, rx) = smol::channel::bounded(1);
        match &self.renderer {
            Some(r) => {
                self.query_seq += 1;
                self.texts_wanted.insert(self.query_seq, tx);
                r.query(Query::Text {
                    id: self.query_seq,
                    page,
                });
            }
            None => {
                let _ = tx.try_send(None);
            }
        }
        rx
    }

    // ── Windows ──────────────────────────────────────────────────────────

    /// Whether the pane is shown in a window of its own.
    pub fn set_detached(&mut self, detached: bool, cx: &mut Context<Self>) {
        self.detached = detached;
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn is_detached(&self) -> bool {
        self.detached
    }

    #[cfg(test)]
    pub(crate) fn has_page_bar(&self) -> bool {
        self.page_bar
    }

    #[cfg(test)]
    pub(crate) fn zoom(&self) -> f32 {
        self.zoom_factor()
    }

    /// The find bar's field, if it is open.
    #[cfg(test)]
    pub(crate) fn find_input(&self) -> Option<Entity<InputState>> {
        self.find.as_ref().map(|f| f.input.clone())
    }

    /// Get ready to be drawn in another window. Returns the bitmaps drawn so
    /// far, for the old window to free (the new one uploads them again); the
    /// find bar and the page field close, since their fields belong to the
    /// old window, and the reader's place is kept for the new one's layout.
    pub fn leave_window(&mut self, cx: &mut Context<Self>) -> Vec<Arc<RenderImage>> {
        // Not laid out since the last move: the place is still the one kept.
        if self.viewport.width > px(0.) {
            self.keep_place = (self.geometry().place_at(-self.scroll.offset().y))
                .map(|place| KeptPlace { place, at: None });
        }
        self.find = None;
        self.page_input = None;
        self._page_input = None;
        self.scrub = None;
        self.viewport = Size::default();
        self.last_request.clear();
        cx.notify();
        let mut images = std::mem::take(&mut self.to_drop);
        images.extend(self.shown.values().map(|s| s.image.clone()));
        images
    }

    /// Ask for the links of the visible pages not asked yet.
    fn request_links(&mut self, visible: &[usize]) {
        let Some(renderer) = &self.renderer else {
            return;
        };
        for &page in visible {
            if self.asked_links.insert(page) {
                renderer.query(Query::Links { page });
            }
        }
    }

    /// Follow a link: to a place of the document, or a web page or email
    /// address (never a file or a program).
    fn follow(&mut self, target: &LinkTarget, cx: &mut Context<Self>) {
        match target {
            LinkTarget::Page { page, y } => {
                // A little above the target, which is usually a heading's baseline.
                self.go_to(*page, y.map(|y| (y - 24.0).max(0.0)), cx)
            }
            LinkTarget::Uri(uri) => {
                let lower = uri.to_ascii_lowercase();
                if ["http://", "https://", "mailto:"]
                    .iter()
                    .any(|p| lower.starts_with(p))
                {
                    cx.open_url(uri);
                } else {
                    log::info!("not following the link {uri}");
                }
            }
        }
    }

    fn evict_far_pages(&mut self, visible: &[usize]) {
        let shown = self.shown.iter().map(|(p, s)| (*p, s.bytes));
        for p in far_pages(shown, visible, KEEP_BYTES) {
            if let Some(s) = self.shown.remove(&p) {
                self.to_drop.push(s.image);
            }
        }
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let zoom_pct = (self.zoom_factor() * 100.0).round() as i32;
        let pages = self.pages.len();
        let page: AnyElement = match &self.page_input {
            Some(input) => div()
                .w(px(56.))
                .debug_selector(|| "pdf-page-input".into())
                .child(Input::new(input).xsmall())
                .into_any_element(),
            None => Button::new("pdf-page")
                .ghost()
                .label(format!("{} / {pages}", self.current_page() + 1))
                .tooltip("Go to page…")
                .on_click(cx.listener(|this, _, window, cx| this.prompt_page(window, cx)))
                .into_any_element(),
        };
        floating_bar(cx)
            .bottom(px(14.))
            .right(px(14.) + self.page_bar_width())
            .gap_0p5()
            .p_0p5()
            .child(page)
            .child(
                ui::icon_button(
                    "pdf-window",
                    if self.detached {
                        Glyph::PanelRight
                    } else {
                        Glyph::Window
                    },
                    if self.detached {
                        "Back to the main window (⇧⌘↵)"
                    } else {
                        "Open in a separate window (⇧⌘↵)"
                    },
                )
                .on_click(cx.listener(|_, _, _, cx| cx.emit(PdfPaneEvent::ToggleWindow))),
            )
            .child(
                ui::icon_button("pdf-export", Glyph::Export, "Export PDF… (⇧⌘S)")
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(PdfPaneEvent::Export))),
            )
            .child(
                Button::new("zoom-out")
                    .ghost()
                    .icon(Glyph::ZoomOut)
                    .on_click(cx.listener(|this, _, _, cx| this.zoom_out(cx))),
            )
            .child(
                Button::new("zoom-fit")
                    .ghost()
                    .label(format!("{zoom_pct}%"))
                    .tooltip(if self.zoom == Zoom::FitWidth {
                        "Fit page"
                    } else {
                        "Fit width"
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.zoom == Zoom::FitWidth {
                            this.fit_page(cx)
                        } else {
                            this.zoom_to_fit(cx)
                        }
                    })),
            )
            .child(
                Button::new("zoom-in")
                    .ghost()
                    .icon(Glyph::ZoomIn)
                    .on_click(cx.listener(|this, _, _, cx| this.zoom_in(cx))),
            )
    }
}

impl Focusable for PdfPane {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for PdfPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        for image in self.to_drop.drain(..) {
            let _ = window.drop_image(image);
        }

        // The viewport is only known after layout; re-render once it changes.
        let bounds = self.scroll.bounds().size;
        let resized = bounds != self.viewport && bounds.width > px(0.);
        if resized {
            self.viewport = bounds;
            self.last_request.clear();
            window.request_animation_frame();
        } else if self.viewport.width <= px(0.) && !self.pages.is_empty() {
            // The first pages, before the scroll area was ever laid out: no
            // page is visible yet, and nothing else may draw the pane again.
            window.request_animation_frame();
        }

        let theme = cx.theme();
        let canvas_bg = theme.muted;
        let empty = |msg: SharedString| {
            v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_3()
                .bg(canvas_bg)
                .text_color(theme.muted_foreground)
                .text_sm()
                .child(
                    Icon::new(Glyph::Book)
                        .size_8()
                        .text_color(theme.muted_foreground.opacity(0.5)),
                )
                .child(msg)
                .into_any_element()
        };
        if self.pages.is_empty() {
            let msg = self
                .error
                .clone()
                .unwrap_or_else(|| "The preview appears after the first build.".into());
            // Focusable even so: in its own window, the keys typed there
            // reach that window's actions.
            return div()
                .id("pdf-pane")
                .track_focus(&self.focus)
                .size_full()
                .child(empty(msg))
                .into_any_element();
        }

        if self.page_bar != self.page_bar_drawn {
            // Shown or hidden: the pages' room changes once laid out.
            self.page_bar_drawn = self.page_bar;
            window.request_animation_frame();
        }

        self.scale_factor = window.scale_factor();
        let zoom = self.zoom_factor();
        let (rects, content) = self.layout(zoom);

        // In a new window, back to where the reader was, as its size comes
        // in. Scrolling (or anything else moving the pages) ends it.
        if let Some(kept) = self.keep_place {
            let offset = self.scroll.offset();
            if self.pending_scroll.is_some() || kept.at.is_some_and(|y| y != offset.y) {
                self.keep_place = None;
            } else if self.viewport.width > px(0.)
                && (resized || kept.at.is_none())
                && let Some(top) = self.geometry().top_of(kept.place)
            {
                let max_y = (content.height - self.viewport.height).max(px(0.));
                let y = -top.clamp(px(0.), max_y);
                self.keep_place = Some(KeptPlace {
                    at: Some(y),
                    ..kept
                });
                self.pending_scroll = Some(point(offset.x, y));
            }
        }

        if let Some(offset) = self.pending_scroll.take() {
            let max_x = (content.width - self.viewport.width).max(px(0.));
            let max_y = (content.height - self.viewport.height).max(px(0.));
            self.scroll.set_offset(point(
                offset.x.clamp(-max_x, px(0.)),
                offset.y.clamp(-max_y, px(0.)),
            ));
        }

        let offset = self.scroll.offset();
        let view_top = -offset.y;
        let view_bottom = view_top + self.viewport.height.max(px(1.));
        let visible: Vec<usize> = rects
            .iter()
            .enumerate()
            .filter(|(_, r)| r.bottom() >= view_top && r.top() <= view_bottom)
            .map(|(i, _)| i)
            .collect();
        self.request_bitmaps(&visible, scale_milli(zoom, self.scale_factor), cx);
        self.request_links(&visible);
        self.evict_far_pages(&visible);

        let theme = cx.theme();
        let highlight_color = theme.primary.opacity(0.28);
        let selection_color = theme.selection;
        let selected = self.selected_range();
        let current_hit = theme.warning.opacity(0.55);
        let other_hit = theme.warning.opacity(0.25);
        let shadow_page = theme.is_dark();
        let pages = rects.iter().enumerate().filter_map(|(i, r)| {
            // Elements only for pages near the viewport.
            let near = r.bottom() >= view_top - self.viewport.height
                && r.top() <= view_bottom + self.viewport.height;
            if !near {
                return None;
            }
            let paper = if self.dark {
                rgb(0x202020)
            } else {
                rgb(0xffffff)
            };
            let mut page = div()
                .absolute()
                .left(r.origin.x)
                .top(r.origin.y)
                .w(r.size.width)
                .h(r.size.height)
                .bg(paper)
                .rounded(px(2.))
                .overflow_hidden()
                .when(!shadow_page, |d| d.shadow_md())
                // An outline drawn outside the page: a border would take its width from the
                // bitmap, which would then be resampled (grainy).
                .when(shadow_page, |d| {
                    d.shadow(vec![
                        BoxShadow::new(px(0.), px(0.), theme.border).spread_radius(px(1.)),
                    ])
                });
            if let Some(shown) = self.shown.get(&i) {
                page = page.child(
                    img(shown.image.clone())
                        .size_full()
                        .object_fit(ObjectFit::Fill),
                );
            }
            for (k, link) in self.links.get(&i).into_iter().flatten().enumerate() {
                let target = link.target.clone();
                let r = link.rect;
                page = page.child(
                    div()
                        .id(ElementId::NamedInteger(
                            "pdf-link".into(),
                            (i * 10_000 + k) as u64,
                        ))
                        .absolute()
                        .left(px(r.x * zoom))
                        .top(px(r.y * zoom))
                        .w(px(r.width * zoom))
                        .h(px(r.height * zoom))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                            // ⌘-click and double click stay inverse search.
                            if !ev.modifiers().secondary() && ev.click_count() < 2 {
                                this.follow(&target, cx);
                            }
                        })),
                );
            }
            if let Some((_, range)) = selected.as_ref().filter(|(p, _)| *p == i)
                && let Some(chars) = self.texts.get(&i)
            {
                for c in &chars[range.clone()] {
                    let r = c.rect;
                    if r.width <= 0.0 || r.height <= 0.0 {
                        continue;
                    }
                    page = page.child(
                        div()
                            .absolute()
                            .left(px(r.x * zoom))
                            .top(px(r.y * zoom))
                            .w(px(r.width * zoom))
                            .h(px(r.height * zoom))
                            .bg(selection_color),
                    );
                }
            }
            if let Some(f) = &self.find {
                for (k, hit) in f.hits.iter().enumerate().filter(|(_, h)| h.page == i) {
                    let color = if f.current == Some(k) {
                        current_hit
                    } else {
                        other_hit
                    };
                    for r in &hit.rects {
                        page = page.child(
                            div()
                                .absolute()
                                .left(px(r.x * zoom - 1.0))
                                .top(px(r.y * zoom - 1.0))
                                .w(px(r.width * zoom + 2.0))
                                .h(px(r.height * zoom + 2.0))
                                .rounded(px(2.))
                                .bg(color),
                        );
                    }
                }
            }
            if let Some(h) = self.highlight.as_ref().filter(|h| h.page == i) {
                for (k, rect) in h.rects.iter().enumerate() {
                    page = page.child(
                        div()
                            .absolute()
                            .left(px(rect.x * zoom - 3.0))
                            .top(px(rect.y * zoom - 2.0))
                            .w(px(rect.width * zoom + 6.0))
                            .h(px(rect.height * zoom + 4.0))
                            .rounded(px(3.))
                            .bg(highlight_color)
                            .with_animation(
                                ElementId::NamedInteger(
                                    "synctex-hl".into(),
                                    (h.id * 1000 + k) as u64,
                                ),
                                Animation::new(Duration::from_millis(1600))
                                    .with_easing(ease_in_out),
                                |el, t| {
                                    el.opacity(if t < 0.5 { 1.0 } else { 1.0 - (t - 0.5) * 2.0 })
                                },
                            ),
                    );
                }
            }
            Some(page)
        });

        div()
            .id("pdf-pane")
            .key_context("PdfPane")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &NextPage, _, cx| this.step_page(1, cx)))
            .on_action(cx.listener(|this, _: &PreviousPage, _, cx| this.step_page(-1, cx)))
            .on_action(cx.listener(|this, _: &FirstPage, _, cx| this.go_to(0, None, cx)))
            .on_action(cx.listener(|this, _: &LastPage, _, cx| this.go_to(usize::MAX, None, cx)))
            .on_action(cx.listener(|this, _: &GoToPage, window, cx| this.prompt_page(window, cx)))
            .on_action(cx.listener(|this, _: &FitPage, _, cx| this.fit_page(cx)))
            .on_action(cx.listener(|this, _: &FindInPdf, window, cx| this.open_find(window, cx)))
            .on_action(cx.listener(|this, _: &CloseFind, window, cx| {
                if this.find.is_some() {
                    this.close_find(window, cx)
                } else {
                    this.selection = None;
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &CopyText, _, cx| this.copy_text(cx)))
            .relative()
            .size_full()
            .flex()
            .flex_row()
            .bg(canvas_bg)
            .child(
                div()
                    .id("pdf-scroll")
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_scroll()
                    .track_scroll(&self.scroll)
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
                    .on_mouse_move(cx.listener(Self::on_mouse_move))
                    .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
                    .on_pinch(cx.listener(|this, ev: &PinchEvent, _, cx| {
                        let origin = this.scroll.bounds().origin;
                        let z = this.zoom_factor() * (1.0 + ev.delta);
                        this.set_zoom(Zoom::Fixed(z), Some(ev.position - origin), cx);
                    }))
                    .child(
                        div()
                            .relative()
                            .w(content.width)
                            .h(content.height)
                            // Under the pointer wherever it is in the pane, so that the wheel
                            // reaches `on_scroll_wheel` rather than the scroll area's own
                            // handling.
                            .min_h(self.viewport.height)
                            .on_scroll_wheel(cx.listener(Self::on_scroll_wheel))
                            .children(pages),
                    ),
            )
            .when(self.page_bar, |pane| {
                pane.child(self.render_page_bar(&rects, content, cx))
                    .children(self.render_scrub_label(content, cx))
            })
            .child(self.render_toolbar(cx))
            .children(self.render_find(cx))
            .into_any_element()
    }
}

/// Where the pages are, for a zoom and a viewport.
struct Geometry<'a> {
    pages: &'a [PageSize],
    viewport: Size<Pixels>,
    zoom: Zoom,
    /// The display's device pixels per pixel.
    scale_factor: f32,
}

impl Geometry<'_> {
    fn zoom_factor(&self) -> f32 {
        match self.zoom {
            Zoom::Fixed(z) => z,
            Zoom::FitPage => {
                let widest = self.pages.iter().map(|p| p.width).fold(0.0, f32::max);
                let tallest = self.pages.iter().map(|p| p.height).fold(0.0, f32::max);
                if widest <= 0.0 || tallest <= 0.0 || self.viewport.height <= px(0.) {
                    return 1.0;
                }
                let w = (f32::from(self.viewport.width) - 2.0 * MARGIN) / widest;
                let h = (f32::from(self.viewport.height) - 2.0 * MARGIN) / tallest;
                w.min(h).clamp(MIN_ZOOM, MAX_ZOOM)
            }
            Zoom::FitWidth => {
                let widest = self.pages.iter().map(|p| p.width).fold(0.0, f32::max);
                if widest <= 0.0 || self.viewport.width <= px(0.) {
                    return 1.0;
                }
                ((f32::from(self.viewport.width) - 2.0 * MARGIN) / widest).clamp(MIN_ZOOM, MAX_ZOOM)
            }
        }
    }

    /// Page rectangles in content coordinates (pixels), plus content size.
    fn layout(&self, zoom: f32) -> (Vec<Bounds<Pixels>>, Size<Pixels>) {
        let side = |pt| page_side(pt, zoom, self.scale_factor);
        let widest = self.pages.iter().map(|p| side(p.width)).fold(0.0, f32::max);
        let content_w = (widest + 2.0 * MARGIN).max(f32::from(self.viewport.width));
        let mut y = MARGIN;
        let rects = self
            .pages
            .iter()
            .map(|p| {
                let (w, h) = (side(p.width), side(p.height));
                let r = Bounds::new(point(px((content_w - w) / 2.0), px(y)), size(px(w), px(h)));
                y += h + GAP;
                r
            })
            .collect();
        (rects, size(px(content_w), px(y - GAP + MARGIN)))
    }

    /// The place `top` pixels down the content.
    fn place_at(&self, top: Pixels) -> Option<Place> {
        let (rects, _) = self.layout(self.zoom_factor());
        let page = rects
            .iter()
            .position(|r| r.bottom() + px(GAP) > top)
            .unwrap_or(rects.len().checked_sub(1)?);
        let r = rects[page];
        let down = f32::from(top - r.origin.y) / f32::from(r.size.height).max(1.0);
        Some(Place { page, down })
    }

    /// How many pixels down the content `place` is.
    fn top_of(&self, place: Place) -> Option<Pixels> {
        let (rects, _) = self.layout(self.zoom_factor());
        let r = rects.get(place.page)?;
        Some(r.origin.y + r.size.height * place.down)
    }

    /// The page in the middle of the viewport (0-based), scrolled `top` down.
    fn current_page(&self, top: Pixels) -> usize {
        let (rects, _) = self.layout(self.zoom_factor());
        let middle = top + self.viewport.height / 2.0;
        rects
            .iter()
            .position(|r| r.bottom() + px(GAP) >= middle)
            .unwrap_or(rects.len().saturating_sub(1))
    }

    /// The page at `p` (content coordinates), and `p` in its points; `page`
    /// forces that page.
    fn page_point(&self, p: Point<Pixels>, page: Option<usize>) -> Option<(usize, f32, f32)> {
        let zoom = self.zoom_factor();
        let (rects, _) = self.layout(zoom);
        let (i, r) = match page {
            Some(i) => (i, *rects.get(i)?),
            None => rects
                .iter()
                .copied()
                .enumerate()
                .find(|(_, r)| r.contains(&p))?,
        };
        let x = f32::from(p.x - r.origin.x) / zoom;
        let y = f32::from(p.y - r.origin.y) / zoom;
        Some((i, x, y))
    }
}

/// The pages to rasterize: the visible ones first, then those just outside.
fn render_order(visible: &[usize], pages: usize) -> Vec<usize> {
    let around = visible
        .first()
        .zip(visible.last())
        .map(|(f, l)| f.saturating_sub(RENDER_AHEAD)..(l + RENDER_AHEAD + 1).min(pages));
    visible
        .iter()
        .copied()
        .chain(
            around
                .into_iter()
                .flatten()
                .filter(|p| !visible.contains(p)),
        )
        .collect()
}

/// Of the pages `shown` (page, bytes of its bitmap), those to drop: too far from the
/// `visible` ones, then the farthest while the others take more than `budget` bytes.
fn far_pages(
    shown: impl Iterator<Item = (usize, usize)>,
    visible: &[usize],
    budget: usize,
) -> Vec<usize> {
    let (Some(&first), Some(&last)) = (visible.first(), visible.last()) else {
        return Vec::new();
    };
    let distance = |p: usize| first.saturating_sub(p).max(p.saturating_sub(last));
    let (mut far, mut kept): (Vec<_>, Vec<_>) =
        shown.partition(|&(p, _)| distance(p) > KEEP_AROUND);
    let mut total: usize = kept.iter().map(|&(_, bytes)| bytes).sum();
    kept.sort_by_key(|&(p, _)| std::cmp::Reverse(distance(p)));
    for &(p, bytes) in &kept {
        if total <= budget || distance(p) <= RENDER_AHEAD {
            break;
        }
        far.push((p, bytes));
        total -= bytes;
    }
    far.into_iter().map(|(p, _)| p).collect()
}

/// The device pixels per point of pages shown at `zoom` on a display of
/// `scale_factor`, in thousandths ([`RenderKey::scale_milli`]).
pub(crate) fn scale_milli(zoom: f32, scale_factor: f32) -> u32 {
    ((zoom * scale_factor * 1000.0).round() as u32).max(1)
}

/// The size in pixels of `pt` points of a page at `zoom`: whole device pixels, rounded as the
/// renderer sizes its bitmaps, so that a page's bitmap is drawn pixel for pixel (resampled,
/// small text turns grainy on a low-resolution display).
pub(crate) fn page_side(pt: f32, zoom: f32, scale_factor: f32) -> f32 {
    // As `RenderKey::scale`.
    let scale = scale_milli(zoom, scale_factor) as f32 / 1000.0;
    (pt * scale).round().max(1.0) / scale_factor
}

fn to_render_image(bitmap: Bitmap) -> Option<Arc<RenderImage>> {
    let buffer = image::RgbaImage::from_raw(bitmap.width, bitmap.height, bitmap.bgra)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
}

/// A row of controls floating over the pages. A press there must not reach them: the pane
/// would take the focus from a field and start a selection.
fn floating_bar(cx: &App) -> Div {
    let theme = cx.theme();
    h_flex()
        .absolute()
        .occlude()
        .rounded(theme.radius_lg)
        .bg(theme.popover)
        .border_1()
        .border_color(theme.border)
        .shadow_md()
        .text_xs()
        .text_color(theme.muted_foreground)
}

#[cfg(test)]
mod tests;

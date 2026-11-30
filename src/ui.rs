use crate::app_state::{
    annotation_file_for, load_annotations, load_reading_page, load_recent_files,
    new_highlight_annotation, parse_hex_color, reading_progress, save_annotations,
    save_reading_page,
    save_recent_files, unrotated_to_rendered, HighlightAnnotation, ThemeState, Translator,
};
use crate::backend::{DocumentEngine, NormRect, RenderedPage};
use crate::palette::{mix, tint_night, Palette};
use crate::backend::TocEntry;
use crate::ffi::safe_copy_file;
use futures::StreamExt;
use gpui::prelude::FluentBuilder;
use gpui::*;
use smallvec::smallvec;
use std::cell::Cell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

const PRESET_COLORS: [&str; 5] = ["#ffe082", "#80deea", "#81c784", "#ff8a65", "#ce93d8"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum FitMode {
    Free,
    FitWidth,
    FitPage,
}

/// A control the keyboard can reach with Tab, in the order Tab visits them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Control {
    Contents,
    ZoomOut,
    ZoomIn,
    Fit,
    Highlighter,
    Search,
    Night,
    Menu,
    Browse,
    Recent(usize),
}

/// The header button with id `id`, for drawing the focus outline on it.
fn control_for(id: &str) -> Option<Control> {
    Some(match id {
        "btn-toc" => Control::Contents,
        "btn-zoom-out" => Control::ZoomOut,
        "btn-zoom-in" => Control::ZoomIn,
        "btn-fit" => Control::Fit,
        "btn-tool-hl" => Control::Highlighter,
        "btn-search" => Control::Search,
        "btn-dark" => Control::Night,
        "btn-more" => Control::Menu,
        _ => return None,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActiveTool {
    Pan,
    Highlight,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActiveInput {
    None,
    Zoom,
    GoToPage,
    Search,
}

struct InlineInput {
    value: String,
    dirty: bool,
    hovered: bool,
    focus: FocusHandle,
}

impl InlineInput {
    fn new(value: impl Into<String>, cx: &mut App) -> Self {
        Self {
            value: value.into(),
            dirty: false,
            hovered: false,
            focus: cx.focus_handle(),
        }
    }

    fn handle_key(&mut self, event: &KeyDownEvent, numeric_only: bool, cx: &App) -> bool {
        let ks = &event.keystroke;
        if ks.modifiers.control && ks.key.eq_ignore_ascii_case("v") {
            if let Some(item) = cx.read_from_clipboard() {
                if let Some(text) = item.text() {
                    let clean: String = text
                        .chars()
                        .filter(|c| {
                            *c != '\n' && *c != '\r' && (!numeric_only || c.is_ascii_digit())
                        })
                        .collect();
                    if !clean.is_empty() {
                        self.value.push_str(&clean);
                        self.dirty = true;
                        return true;
                    }
                }
            }
            return false;
        }
        if ks.modifiers.control && ks.key.eq_ignore_ascii_case("u") {
            if !self.value.is_empty() {
                self.value.clear();
                self.dirty = true;
                return true;
            }
            return false;
        }

        match ks.key.as_str() {
            "backspace" => {
                if self.value.pop().is_some() {
                    self.dirty = true;
                    true
                } else {
                    false
                }
            }
            "space" if !numeric_only => {
                self.value.push(' ');
                self.dirty = true;
                true
            }
            _ => {
                if ks.modifiers.control || ks.modifiers.alt || ks.modifiers.platform {
                    return false;
                }
                let candidate = ks.key_char.as_deref().filter(|s| !s.is_empty());
                if let Some(s) = candidate {
                    let filtered: String = s
                        .chars()
                        .filter(|c| !c.is_control() && (!numeric_only || c.is_ascii_digit()))
                        .collect();
                    if !filtered.is_empty() {
                        self.value.push_str(&filtered);
                        self.dirty = true;
                        return true;
                    }
                } else if ks.key.len() == 1 {
                    let ch = ks.key.chars().next().unwrap();
                    if !ch.is_control() && (!numeric_only || ch.is_ascii_digit()) {
                        self.value.push(ch);
                        self.dirty = true;
                        return true;
                    }
                }
                false
            }
        }
    }
}

/// The table-of-contents entry the reader is in on `page`: the last entry
/// starting at or before it. Entries without a page are skipped.
fn chapter_at(toc: &[TocEntry], page: usize) -> Option<usize> {
    let mut best: Option<(usize, usize)> = None;
    for (i, entry) in toc.iter().enumerate() {
        if let Some(start) = entry.page.filter(|start| *start <= page) {
            if best.map_or(true, |(best_start, _)| start >= best_start) {
                best = Some((start, i));
            }
        }
    }
    best.map(|(_, i)| i)
}

/// Cover renders are this many pixels wide: sharp at the card's size on a
/// display scaled up to 2x.
const COVER_PIXELS: f64 = 200.0;

fn has_page_cover(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    matches!(ext.as_str(), "pdf" | "epub" | "cbz" | "cbr" | "cbt" | "cb7") && path.is_file()
}

/// A small cover for `path` on the start screen: an ebook's own cover image,
/// or the first page of anything else.
fn render_cover(path: &Path) -> Option<RenderedPage> {
    let is_epub = path
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("epub"));
    if is_epub {
        let width = COVER_PIXELS as u32;
        return crate::backend::epub::cover_image(path, width, width * 3 / 2);
    }
    let mut engine = DocumentEngine::new();
    if !engine.load(path) {
        return None;
    }
    let (width, _) = engine.page_size(0);
    let dpi = if width > 0.0 {
        (COVER_PIXELS * 72.0 / width).clamp(8.0, 72.0)
    } else {
        24.0
    };
    engine.render_page(0, dpi, false, 0)
}

/// A folder as people read it: the home directory shown as `~`.
fn display_folder(dir: &Path) -> String {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    match home.as_deref().and_then(|h| dir.strip_prefix(h).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Some(rest) => format!("~/{}", rest.display()),
        None => dir.display().to_string(),
    }
}

/// Panels, menus, and messages fade in: quick enough never to wait for, slow
/// enough that nothing pops.
fn fade_in() -> Animation {
    Animation::new(Duration::from_millis(140)).with_easing(ease_in_out)
}

fn rgb_alpha(hex: u32, alpha: f32) -> Rgba {
    let mut c = rgb(hex);
    c.a = alpha;
    c
}

fn rendered_to_gpui_image(page: RenderedPage) -> Option<Arc<RenderImage>> {
    let buf = image::ImageBuffer::<image::Rgba<u8>, Vec<u8>>::from_raw(
        page.width,
        page.height,
        page.bgra,
    )?;
    Some(Arc::new(RenderImage::new(smallvec![image::Frame::new(buf)])))
}

/// The label shown when the pointer rests on a control.
struct HoverLabel {
    text: SharedString,
    radius: f32,
    palette: Palette,
}

impl Render for HoverLabel {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(8.0))
            .py(px(4.0))
            .rounded(px(self.radius))
            .bg(rgb(self.palette.raised))
            .border_1()
            .border_color(rgb(self.palette.border))
            .text_xs()
            .text_color(rgb(self.palette.text))
            .child(self.text.clone())
    }
}

pub struct OmadocApp {
    engine: DocumentEngine,
    theme: ThemeState,
    tr: Translator,
    root_focus: FocusHandle,
    viewport_scroll: ScrollHandle,
    toc_scroll: ScrollHandle,
    viewport_bounds: Rc<Cell<Bounds<Pixels>>>,
    page_bounds: Rc<Cell<Bounds<Pixels>>>,

    // Document view state
    current_page: usize,
    zoom: f64,
    dark_mode: bool,
    rotation: i32,
    fit_mode: FitMode,
    active_tool: ActiveTool,
    active_color: String,
    toc_visible: bool,
    help_visible: bool,
    menu_open: bool,
    search_visible: bool,

    // Search & Annotations & Recents
    search_query: String,
    search_results: Vec<usize>,
    search_index: Option<usize>,
    cached_search_page: Option<(usize, String, Vec<NormRect>)>,
    annotations: Vec<HighlightAnnotation>,
    hovered_highlight_id: Option<String>,
    recent_files: Vec<PathBuf>,

    // Drag highlight state (in pixels relative to page_bounds)
    is_drawing: bool,
    drag_start: Point<Pixels>,
    drag_current: Point<Pixels>,

    // Inputs
    zoom_input: InlineInput,
    goto_input: InlineInput,
    search_input: InlineInput,
    active_input: ActiveInput,

    // Single-page render cache + deferred GPU drop queue (keeps RAM minimal!)
    // Page, dpi, rotation, and the night-mode colors (None in day mode).
    rendered_key: Option<(usize, i32, i32, Option<(u32, u32)>)>,
    rendered_image: Option<Arc<RenderImage>>,
    retired_images: Vec<Arc<RenderImage>>,

    // Toast notification
    toast: Option<(String, bool, Instant)>,
    // Counts messages, so each new one gets its own fade-in.
    toast_serial: usize,
    // Wakes the window when the toast is due to disappear; without it the
    // toast would stay until something else happened to redraw.
    toast_timer: Option<Task<()>>,
    // Scrolling past the end of a page, accumulated until it turns the page.
    overscroll: f32,
    window_title: String,
    // Focus mode hides everything but the page.
    focus_mode: bool,
    // The control Tab has moved to, outlined until the mouse is used.
    keyboard_focus: Option<Control>,
    // The start screen: a small render of each recent document's first page,
    // and the page each was left at (with its page count).
    covers: HashMap<PathBuf, Arc<RenderImage>>,
    covers_requested: bool,
    _covers_task: Option<Task<()>>,
    recent_progress: Vec<Option<(usize, usize)>>,

    _theme_task: Task<()>,
}

impl OmadocApp {
    pub fn new(initial_file: Option<PathBuf>, cx: &mut Context<Self>) -> Self {
        let theme = ThemeState::load_live();
        let tr = Translator::load();
        let recent_files = load_recent_files();
        let root_focus = cx.focus_handle();

        let zoom_input = InlineInput::new("100", cx);
        let goto_input = InlineInput::new("1", cx);
        let search_input = InlineInput::new("", cx);

        // Follow the theme, the language, and Hyprland's rounding by reacting
        // to their change events rather than polling. The watchers run on
        // threads of their own and stop once this window's receiver is gone.
        let (changed_tx, mut changed_rx) = futures::channel::mpsc::unbounded::<()>();
        crate::omarchy::watch_desktop(move || changed_tx.unbounded_send(()).is_ok());
        let theme_task = cx.spawn(async move |this, cx| {
            while changed_rx.next().await.is_some() {
                let (live_theme, live_tr) = cx
                    .background_executor()
                    .spawn(async { (ThemeState::load_live(), Translator::load()) })
                    .await;
                let res = this.update(cx, |app, cx| {
                    let theme_changed = app.theme.accent != live_theme.accent
                        || app.theme.palette != live_theme.palette
                        || (app.theme.radius - live_theme.radius).abs() > 0.1;
                    let language_changed = app.tr.language() != live_tr.language();
                    if theme_changed {
                        app.theme = live_theme;
                    }
                    if language_changed {
                        app.tr = live_tr;
                    }
                    if theme_changed || language_changed {
                        cx.notify();
                    }
                });
                if res.is_err() {
                    break;
                }
            }
        });

        let mut app = Self {
            engine: DocumentEngine::new(),
            theme,
            tr,
            root_focus,
            viewport_scroll: ScrollHandle::new(),
            toc_scroll: ScrollHandle::new(),
            viewport_bounds: Rc::new(Cell::new(Bounds::default())),
            page_bounds: Rc::new(Cell::new(Bounds::default())),

            current_page: 0,
            zoom: 1.0,
            dark_mode: false,
            rotation: 0,
            fit_mode: FitMode::Free,
            active_tool: ActiveTool::Pan,
            active_color: PRESET_COLORS[0].to_string(),
            toc_visible: false,
            help_visible: false,
            menu_open: false,
            search_visible: false,

            search_query: String::new(),
            search_results: Vec::new(),
            search_index: None,
            cached_search_page: None,
            annotations: Vec::new(),
            hovered_highlight_id: None,
            recent_files,

            is_drawing: false,
            drag_start: Point::default(),
            drag_current: Point::default(),

            zoom_input,
            goto_input,
            search_input,
            active_input: ActiveInput::None,

            rendered_key: None,
            rendered_image: None,
            retired_images: Vec::new(),
            toast: None,
            toast_timer: None,
            toast_serial: 0,
            overscroll: 0.0,
            window_title: String::new(),
            focus_mode: false,
            keyboard_focus: None,
            covers: HashMap::new(),
            covers_requested: false,
            _covers_task: None,
            recent_progress: Vec::new(),
            _theme_task: theme_task,
        };

        app.refresh_recents();
        if let Some(path) = initial_file {
            app.open_file(&path);
        }

        app
    }

    /// A hover label with `text` as it is, for things like file paths.
    fn hover_label(&self, text: SharedString) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
        let radius = self.theme.small_radius();
        let palette = self.theme.palette;
        move |_: &mut Window, cx: &mut App| {
            cx.new(|_| HoverLabel {
                text: text.clone(),
                radius,
                palette,
            })
            .into()
        }
    }

    /// A hover label with the translation of `key`.
    fn tip(&self, key: &str) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
        self.hover_label(self.tr.tr(key).to_string().into())
    }

    fn show_toast(&mut self, msg: impl Into<String>, is_error: bool) {
        self.toast = Some((msg.into(), is_error, Instant::now() + Duration::from_secs(4)));
        self.toast_serial += 1;
    }

    fn retire_rendered_image(&mut self) {
        self.rendered_key = None;
        if let Some(old) = self.rendered_image.take() {
            self.retired_images.push(old);
        }
    }

    fn flush_retired_images(&mut self, window: &mut Window) {
        for old in self.retired_images.drain(..) {
            let _ = window.drop_image(old);
        }
    }

    fn has_document(&self) -> bool {
        self.engine.is_loaded()
    }

    fn open_file(&mut self, path: &Path) {
        if !path.is_file() {
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("file");
            let msg = self.tr.tr_args("File not found: \"%1\"", &[name]);
            self.show_toast(msg, true);
            return;
        }

        if self.engine.load(path) {
            self.retire_rendered_image();
            self.current_page = 0;
            self.zoom = 1.0;
            self.rotation = 0;
            self.fit_mode = FitMode::Free;
            self.active_tool = ActiveTool::Pan;
            self.toc_visible = false;
            self.menu_open = false;
            self.clear_search();
            self.annotations = load_annotations(path);
            self.zoom_input.value = "100".to_string();
            self.zoom_input.dirty = false;
            self.goto_input.value = "1".to_string();
            self.goto_input.dirty = false;
            let resume = load_reading_page(path).filter(|p| *p > 0 && *p < self.engine.page_count());
            if let Some(page) = resume {
                self.go_to_page(page);
                let msg = self
                    .tr
                    .tr_args("Continuing from page %1", &[(page + 1).to_string().as_str()]);
                self.show_toast(msg, false);
            }
            self.add_recent_file(path.to_path_buf());
        } else {
            self.close_document();
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("file");
            let msg = self.tr.tr_args("Could not open \"%1\"", &[name]);
            self.show_toast(msg, true);
        }
    }

    fn close_document(&mut self) {
        self.engine.close();
        self.refresh_recents();
        crate::ffi::trim_heap();
        self.retire_rendered_image();
        self.current_page = 0;
        self.zoom = 1.0;
        self.rotation = 0;
        self.fit_mode = FitMode::Free;
        self.active_tool = ActiveTool::Pan;
        self.toc_visible = false;
        self.menu_open = false;
        self.annotations.clear();
        self.clear_search();
        self.zoom_input.value = "100".to_string();
        self.zoom_input.dirty = false;
        self.goto_input.value = "1".to_string();
        self.goto_input.dirty = false;
    }

    fn add_recent_file(&mut self, path: PathBuf) {
        self.recent_files.retain(|p| p != &path);
        self.recent_files.insert(0, path);
        self.recent_files.truncate(8);
        save_recent_files(&self.recent_files);
        self.refresh_recents();
    }

    fn clear_recents(&mut self) {
        self.recent_files.clear();
        save_recent_files(&self.recent_files);
        self.refresh_recents();
    }

    /// Re-reads how far each recent document was read and lets the start
    /// screen fetch any covers it is missing (and drop ones no longer listed).
    fn refresh_recents(&mut self) {
        // A document that was moved or deleted can't be opened from here, so
        // it leaves the list rather than taking up a slot.
        let before = self.recent_files.len();
        self.recent_files.retain(|p| p.is_file());
        if self.recent_files.len() != before {
            save_recent_files(&self.recent_files);
        }
        self.recent_progress = reading_progress(&self.recent_files);
        self.covers_requested = false;
    }

    /// Renders a cover for each recent document that has none yet, in the
    /// background, one at a time. PDFs and comics render their first page;
    /// ebooks decode the cover image they declare without laying out any text.
    /// None of these share state with the open document's renderer.
    fn request_covers(&mut self, cx: &mut Context<Self>) {
        self.covers_requested = true;
        let listed = self.recent_files.clone();
        let stale: Vec<PathBuf> = self
            .covers
            .keys()
            .filter(|p| !listed.contains(*p))
            .cloned()
            .collect();
        for path in stale {
            if let Some(image) = self.covers.remove(&path) {
                self.retired_images.push(image);
            }
        }
        let wanted: Vec<PathBuf> = listed
            .into_iter()
            .filter(|p| !self.covers.contains_key(p) && has_page_cover(p))
            .collect();
        if wanted.is_empty() {
            return;
        }
        self._covers_task = Some(cx.spawn(async move |this, cx| {
            for path in wanted {
                let job_path = path.clone();
                let rendered = cx
                    .background_executor()
                    .spawn(async move { render_cover(&job_path) })
                    .await;
                let Some(cover) = rendered.and_then(rendered_to_gpui_image) else {
                    continue;
                };
                let open = this.update(cx, |app, cx| {
                    app.covers.insert(path, cover);
                    cx.notify();
                });
                if open.is_err() {
                    break;
                }
            }
        }));
    }

    fn go_to_page(&mut self, page: usize) {
        let total = self.engine.page_count();
        if total == 0 {
            return;
        }
        let clamped = page.min(total - 1);
        if clamped != self.current_page {
            self.current_page = clamped;
            self.overscroll = 0.0;
            self.cached_search_page = None;
            if let Some(path) = self.engine.file_path() {
                save_reading_page(path, clamped, total);
            }
            self.viewport_scroll.set_offset(point(px(0.0), px(0.0)));
            if !self.goto_input.dirty {
                self.goto_input.value = (self.current_page + 1).to_string();
            }
            self.reapply_fit_mode();
        }
    }

    fn next_page(&mut self) {
        if self.current_page + 1 < self.engine.page_count() {
            self.go_to_page(self.current_page + 1);
        }
    }

    fn prev_page(&mut self) {
        if self.current_page > 0 {
            self.go_to_page(self.current_page - 1);
        }
    }

    /// Ctrl+wheel zooms. Scrolling on past the bottom (or top) of a page turns
    /// to the next (or previous) one, once enough has built up that a single
    /// flick at the edge doesn't skip a page by accident.
    fn handle_wheel(&mut self, ev: &ScrollWheelEvent, window: &mut Window, cx: &mut Context<Self>) {
        const TURN_AFTER: f32 = 160.0;
        // Wheel deltas are positive towards the top of the document.
        let dy = f32::from(ev.delta.pixel_delta(window.line_height()).y);
        if ev.modifiers.control {
            if dy > 0.0 {
                self.zoom_in();
            } else if dy < 0.0 {
                self.zoom_out();
            }
            cx.stop_propagation();
            cx.notify();
            return;
        }
        let offset = f32::from(self.viewport_scroll.offset().y);
        let max = f32::from(self.viewport_scroll.max_offset().height);
        let at_top = offset >= -1.0;
        let at_bottom = -offset >= max - 1.0;
        if dy < 0.0 && at_bottom {
            self.overscroll += -dy;
        } else if dy > 0.0 && at_top {
            self.overscroll -= dy;
        } else {
            self.overscroll = 0.0;
            return;
        }
        if self.overscroll >= TURN_AFTER && self.current_page + 1 < self.engine.page_count() {
            self.next_page();
            cx.notify();
        } else if self.overscroll <= -TURN_AFTER && self.current_page > 0 {
            self.prev_page();
            cx.notify();
        }
    }

    fn set_zoom(&mut self, z: f64, clear_fit: bool) {
        let clamped = z.clamp(0.2, 5.0);
        if clear_fit {
            self.fit_mode = FitMode::Free;
        }
        if (clamped - self.zoom).abs() > 0.001 {
            self.zoom = clamped;
            self.zoom_input.value = format!("{}", (self.zoom * 100.0).round() as i32);
            self.zoom_input.dirty = false;
        }
    }

    fn zoom_in(&mut self) {
        self.set_zoom(self.zoom * 1.25, true);
    }

    fn zoom_out(&mut self) {
        self.set_zoom(self.zoom / 1.25, true);
    }

    fn reset_zoom(&mut self) {
        self.set_zoom(1.0, true);
    }

    fn effective_page_size(&self, page: usize) -> (f64, f64) {
        let (pw, ph) = self.engine.page_size(page);
        let rot = ((self.rotation % 360) + 360) % 360;
        if rot == 90 || rot == 270 {
            (ph, pw)
        } else {
            (pw, ph)
        }
    }

    fn fit_to_width(&mut self) {
        let vp = self.viewport_bounds.get();
        let vw = f32::from(vp.size.width) as f64;
        let (w, _) = self.effective_page_size(self.current_page);
        if w > 0.0 && vw > 80.0 {
            let base_w = w * (140.0 / 72.0);
            self.fit_mode = FitMode::FitWidth;
            self.set_zoom((vw - 66.0) / base_w, false);
        }
    }

    fn fit_to_page(&mut self) {
        let vp = self.viewport_bounds.get();
        let vw = f32::from(vp.size.width) as f64;
        let vh = f32::from(vp.size.height) as f64;
        let (w, h) = self.effective_page_size(self.current_page);
        if w > 0.0 && h > 0.0 && vw > 80.0 && vh > 80.0 {
            let base_w = w * (140.0 / 72.0);
            let base_h = h * (140.0 / 72.0);
            let zw = (vw - 66.0) / base_w;
            let zh = (vh - 66.0) / base_h;
            self.fit_mode = FitMode::FitPage;
            self.set_zoom(zw.min(zh), false);
        }
    }

    fn reapply_fit_mode(&mut self) {
        match self.fit_mode {
            FitMode::FitWidth => self.fit_to_width(),
            FitMode::FitPage => self.fit_to_page(),
            FitMode::Free => {}
        }
    }

    fn rotate_cw(&mut self) {
        self.rotation = (self.rotation + 90).rem_euclid(360);
        self.reapply_fit_mode();
    }

    fn rotate_ccw(&mut self) {
        self.rotation = (self.rotation - 90).rem_euclid(360);
        self.reapply_fit_mode();
    }

    /// The controls Tab visits on the current screen, in order.
    fn focus_order(&self) -> Vec<Control> {
        if self.focus_mode {
            return Vec::new();
        }
        if !self.has_document() {
            let mut order = vec![Control::Browse];
            order.extend((0..self.recent_files.len()).map(Control::Recent));
            order.push(Control::Menu);
            return order;
        }
        let mut order = Vec::new();
        if !self.engine.table_of_contents().is_empty() {
            order.push(Control::Contents);
        }
        order.extend([
            Control::ZoomOut,
            Control::ZoomIn,
            Control::Fit,
            Control::Highlighter,
            Control::Search,
            Control::Night,
            Control::Menu,
        ]);
        order
    }

    fn move_keyboard_focus(&mut self, forward: bool) {
        let order = self.focus_order();
        if order.is_empty() {
            self.keyboard_focus = None;
            return;
        }
        let next = match self.keyboard_focus.and_then(|c| order.iter().position(|o| *o == c)) {
            Some(i) if forward => (i + 1) % order.len(),
            Some(i) => (i + order.len() - 1) % order.len(),
            None if forward => 0,
            None => order.len() - 1,
        };
        self.keyboard_focus = Some(order[next]);
    }

    /// Does what clicking `control` does.
    fn press_control(&mut self, control: Control, window: &mut Window, cx: &mut Context<Self>) {
        match control {
            Control::Contents => self.toc_visible = !self.toc_visible,
            Control::ZoomOut => self.zoom_out(),
            Control::ZoomIn => self.zoom_in(),
            Control::Fit => {
                if self.fit_mode == FitMode::FitWidth {
                    self.fit_to_page();
                } else {
                    self.fit_to_width();
                }
            }
            Control::Highlighter => {
                self.active_tool = if self.active_tool == ActiveTool::Highlight {
                    ActiveTool::Pan
                } else {
                    ActiveTool::Highlight
                };
            }
            Control::Search => {
                if self.search_visible {
                    self.close_search(window);
                } else {
                    self.open_search(window);
                }
            }
            Control::Night => self.toggle_dark_mode(),
            Control::Menu => self.menu_open = !self.menu_open,
            Control::Browse => self.open_portal(cx),
            Control::Recent(i) => {
                if let Some(path) = self.recent_files.get(i).cloned() {
                    self.open_file(&path);
                }
            }
        }
        // Opening a document or a panel can change what Tab visits.
        if !self.focus_order().contains(&control) {
            self.keyboard_focus = None;
        }
    }

    fn toggle_focus_mode(&mut self) {
        self.focus_mode = !self.focus_mode;
        self.menu_open = false;
        if self.focus_mode {
            let msg = self
                .tr
                .tr("Focus mode: press F or Esc to show the controls")
                .to_string();
            self.show_toast(msg, false);
        }
    }

    fn toggle_dark_mode(&mut self) {
        self.dark_mode = !self.dark_mode;
        self.retire_rendered_image();
    }

    fn run_search(&mut self, query: &str) {
        let trimmed = query.trim().to_string();
        self.search_query = trimmed.clone();
        self.search_results.clear();
        self.search_index = None;
        self.cached_search_page = None;

        if !trimmed.is_empty() && self.has_document() {
            self.search_results = self.engine.search(&trimmed);
            if let Some(&first) = self.search_results.first() {
                self.search_index = Some(0);
                self.go_to_page(first);
            }
        }
    }

    fn next_search_result(&mut self) {
        if self.search_results.is_empty() {
            return;
        }
        let next = match self.search_index {
            Some(i) => (i + 1) % self.search_results.len(),
            None => 0,
        };
        self.search_index = Some(next);
        let page = self.search_results[next];
        self.go_to_page(page);
    }

    fn prev_search_result(&mut self) {
        if self.search_results.is_empty() {
            return;
        }
        let prev = match self.search_index {
            Some(i) => (i + self.search_results.len() - 1) % self.search_results.len(),
            None => 0,
        };
        self.search_index = Some(prev);
        let page = self.search_results[prev];
        self.go_to_page(page);
    }

    fn clear_search(&mut self) {
        self.search_query.clear();
        self.search_results.clear();
        self.search_index = None;
        self.cached_search_page = None;
    }

    fn current_search_highlights(&mut self) -> Vec<NormRect> {
        if self.search_query.is_empty() || !self.has_document() {
            return Vec::new();
        }
        let need_fetch = match &self.cached_search_page {
            Some((p, q, _)) => *p != self.current_page || q != &self.search_query,
            None => true,
        };
        if need_fetch {
            let rects = self
                .engine
                .search_highlights(self.current_page, &self.search_query);
            self.cached_search_page =
                Some((self.current_page, self.search_query.clone(), rects));
        }
        self.cached_search_page
            .as_ref()
            .map(|(_, _, rects)| {
                rects
                    .iter()
                    .map(|r| unrotated_to_rendered(self.rotation, *r))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn ensure_rendered_page(&mut self) {
        if !self.has_document() {
            self.retire_rendered_image();
            return;
        }
        let dpi = (140.0 * self.zoom).round() as i32;
        let night = self.dark_mode.then(|| self.theme.palette.night_colors());
        let key = (self.current_page, dpi, self.rotation, night);
        if self.rendered_key == Some(key) && self.rendered_image.is_some() {
            return;
        }

        // Pages are always rendered as printed; night mode recolors them into
        // the theme here, so every format gets the same night look.
        if let Some(mut rendered) =
            self.engine
                .render_page(self.current_page, dpi as f64, false, self.rotation)
        {
            if let Some((paper, ink)) = night {
                tint_night(&mut rendered.bgra, paper, ink);
            }
            if let Some(img) = rendered_to_gpui_image(rendered) {
                self.retire_rendered_image();
                self.rendered_key = Some(key);
                self.rendered_image = Some(img);
            }
        }
    }

    fn add_highlight(&mut self, rendered_rect: NormRect) {
        let Some(doc_path) = self.engine.file_path().map(|p| p.to_path_buf()) else {
            return;
        };
        if rendered_rect.width <= 0.002 || rendered_rect.height <= 0.002 {
            return;
        }
        let hl = new_highlight_annotation(
            self.current_page,
            rendered_rect,
            self.rotation,
            &self.active_color,
        );
        self.annotations.push(hl);
        self.persist_annotations(&doc_path);
    }

    fn delete_annotation(&mut self, id: &str) {
        let Some(doc_path) = self.engine.file_path().map(|p| p.to_path_buf()) else {
            return;
        };
        let prev = self.annotations.len();
        self.annotations.retain(|a| a.id != id);
        if self.annotations.len() != prev {
            self.persist_annotations(&doc_path);
        }
    }

    fn clear_all_annotations(&mut self) {
        let Some(doc_path) = self.engine.file_path().map(|p| p.to_path_buf()) else {
            return;
        };
        if !self.annotations.is_empty() {
            self.annotations.clear();
            self.persist_annotations(&doc_path);
        }
    }

    /// Highlights live beside the document, in omadoc's data directory, so
    /// saving them never touches the user's original file.
    fn persist_annotations(&mut self, doc_path: &Path) {
        if let Err(err) = save_annotations(doc_path, &self.annotations) {
            let msg = self
                .tr
                .tr_args("Could not save highlights: %1", &[err.to_string().as_str()]);
            self.show_toast(msg, true);
        }
    }

    fn open_portal(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Open Document".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                if let Some(first) = paths.into_iter().next() {
                    let _ = this.update(cx, |app, cx| {
                        app.open_file(&first);
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    fn save_as_portal(&mut self, cx: &mut Context<Self>) {
        let Some(cur_path) = self.engine.file_path().map(|p| p.to_path_buf()) else {
            return;
        };
        let dir = cur_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let suggested = cur_path
            .file_name()
            .and_then(|s| s.to_str())
            .map(|s| s.to_string());
        let suffix = cur_path
            .extension()
            .and_then(|s| s.to_str())
            .map(|s| s.to_string());

        let rx = cx.prompt_for_new_path(&dir, suggested.as_deref());
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(mut target))) = rx.await {
                if target.extension().is_none() {
                    if let Some(ext) = suffix {
                        target.set_extension(ext);
                    }
                }
                let _ = this.update(cx, |app, cx| {
                    let old_annot = app.engine.file_path().map(annotation_file_for);
                    let name = target
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("document")
                        .to_string();
                    match app.engine.save_copy(&target) {
                        Ok(()) => {
                            if !app.annotations.is_empty() {
                                if let Some(old_p) = old_annot {
                                    if old_p.exists() {
                                        let new_p = annotation_file_for(&target);
                                        if new_p != old_p {
                                            let _ = safe_copy_file(&old_p, &new_p);
                                        }
                                    }
                                }
                            }
                            app.add_recent_file(target);
                            let msg = app.tr.tr_args("Saved a copy to \"%1\"", &[name.as_str()]);
                            app.show_toast(msg, false);
                        }
                        Err(e) => {
                            let msg = app
                                .tr
                                .tr_args("Could not save a copy: %1", &[e.to_string().as_str()]);
                            app.show_toast(msg, true);
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn commit_zoom_input(&mut self, window: &mut Window) {
        self.zoom_input.dirty = false;
        if let Ok(val) = self.zoom_input.value.parse::<i32>() {
            if (10..=1000).contains(&val) {
                self.set_zoom(val as f64 / 100.0, true);
            }
        }
        self.zoom_input.value = format!("{}", (self.zoom * 100.0).round() as i32);
        self.active_input = ActiveInput::None;
        window.focus(&self.root_focus);
    }

    fn commit_goto_input(&mut self, window: &mut Window) {
        self.goto_input.dirty = false;
        if let Ok(val) = self.goto_input.value.parse::<usize>() {
            if val >= 1 && self.engine.page_count() > 0 {
                self.go_to_page(val - 1);
            }
        }
        self.goto_input.value = (self.current_page + 1).to_string();
        self.active_input = ActiveInput::None;
        window.focus(&self.root_focus);
    }

    fn open_search(&mut self, window: &mut Window) {
        self.search_visible = true;
        self.active_input = ActiveInput::Search;
        window.focus(&self.search_input.focus);
    }

    fn close_search(&mut self, window: &mut Window) {
        self.search_visible = false;
        self.search_input.value.clear();
        self.search_input.dirty = false;
        self.clear_search();
        self.active_input = ActiveInput::None;
        window.focus(&self.root_focus);
    }

    fn dismiss_active_inputs(&mut self, window: &mut Window) {
        match self.active_input {
            ActiveInput::Zoom => {
                if self.zoom_input.dirty {
                    self.commit_zoom_input(window);
                } else {
                    self.active_input = ActiveInput::None;
                    window.focus(&self.root_focus);
                }
            }
            ActiveInput::GoToPage => {
                if self.goto_input.dirty {
                    self.commit_goto_input(window);
                } else {
                    self.active_input = ActiveInput::None;
                    window.focus(&self.root_focus);
                }
            }
            ActiveInput::Search => {
                self.active_input = ActiveInput::None;
                window.focus(&self.root_focus);
            }
            ActiveInput::None => {}
        }
    }

    fn handle_global_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ks = &event.keystroke;
        let ctrl = ks.modifiers.control;
        let shift = ks.modifiers.shift;

        // Global Ctrl shortcuts work regardless of focus
        if ctrl && ks.key.eq_ignore_ascii_case("o") {
            self.open_portal(cx);
            cx.notify();
            return;
        }
        // Saving always writes a copy: omadoc never modifies the original,
        // and highlights are stored on their own as they are made.
        if ctrl && ks.key.eq_ignore_ascii_case("s") {
            if self.has_document() {
                self.save_as_portal(cx);
            }
            cx.notify();
            return;
        }
        if ctrl && ks.key.eq_ignore_ascii_case("w") {
            if self.has_document() {
                self.close_document();
            }
            cx.notify();
            return;
        }

        // Route typing if an inline input is focused
        match self.active_input {
            ActiveInput::Zoom => {
                match ks.key.as_str() {
                    "enter" => self.commit_zoom_input(window),
                    "escape" => {
                        self.zoom_input.dirty = false;
                        self.zoom_input.value = format!("{}", (self.zoom * 100.0).round() as i32);
                        self.active_input = ActiveInput::None;
                        window.focus(&self.root_focus);
                    }
                    _ => {
                        self.zoom_input.handle_key(event, true, cx);
                    }
                }
                cx.notify();
                return;
            }
            ActiveInput::GoToPage => {
                match ks.key.as_str() {
                    "enter" => self.commit_goto_input(window),
                    "escape" => {
                        self.goto_input.dirty = false;
                        self.goto_input.value = (self.current_page + 1).to_string();
                        self.active_input = ActiveInput::None;
                        window.focus(&self.root_focus);
                    }
                    _ => {
                        self.goto_input.handle_key(event, true, cx);
                    }
                }
                cx.notify();
                return;
            }
            ActiveInput::Search => {
                match ks.key.as_str() {
                    "enter" => {
                        let q = self.search_input.value.trim().to_string();
                        if self.search_query != q {
                            self.run_search(&q);
                        } else {
                            self.next_search_result();
                        }
                    }
                    "escape" => self.close_search(window),
                    _ => {
                        if self.search_input.handle_key(event, false, cx) {
                            let q = self.search_input.value.clone();
                            self.run_search(&q);
                        }
                    }
                }
                cx.notify();
                return;
            }
            ActiveInput::None => {}
        }

        // Tab moves between buttons; Enter or Space presses the outlined one.
        if ks.key == "tab" {
            self.move_keyboard_focus(!shift);
            cx.notify();
            return;
        }
        if let Some(control) = self.keyboard_focus {
            match ks.key.as_str() {
                "enter" | "space" => {
                    self.press_control(control, window, cx);
                    cx.notify();
                    return;
                }
                "escape" => {
                    self.keyboard_focus = None;
                    cx.notify();
                    return;
                }
                _ => {}
            }
        }

        // Normal application shortcuts
        let key_char = ks.key_char.as_deref().unwrap_or("");
        if key_char == "?" || (shift && ks.key == "/") {
            self.help_visible = !self.help_visible;
            cx.notify();
            return;
        }

        match ks.key.as_str() {
            "escape" => {
                if self.menu_open {
                    self.menu_open = false;
                } else if self.help_visible {
                    self.help_visible = false;
                } else if self.search_visible {
                    self.close_search(window);
                } else if self.active_tool != ActiveTool::Pan {
                    self.active_tool = ActiveTool::Pan;
                } else if self.focus_mode {
                    self.focus_mode = false;
                }
            }
            "q" => cx.quit(),
            "o" => self.open_portal(cx),
            "d" => self.toggle_dark_mode(),
            "f" if self.has_document() => self.toggle_focus_mode(),
            "r" => {
                if shift {
                    self.rotate_ccw();
                } else {
                    self.rotate_cw();
                }
            }
            "h" => {
                self.active_tool = if self.active_tool == ActiveTool::Highlight {
                    ActiveTool::Pan
                } else {
                    ActiveTool::Highlight
                };
            }
            "v" => self.active_tool = ActiveTool::Pan,
            "t" => self.toc_visible = !self.toc_visible,
            "w" => self.fit_to_width(),
            "p" => self.fit_to_page(),
            "j" | "right" | "pagedown" => self.next_page(),
            "k" | "left" | "pageup" => self.prev_page(),
            "space" => {
                if shift {
                    self.prev_page();
                } else {
                    self.next_page();
                }
            }
            "down" => {
                let off = self.viewport_scroll.offset();
                let max = self.viewport_scroll.max_offset();
                let ny = (f32::from(off.y) - 120.0).max(-f32::from(max.height));
                self.viewport_scroll.set_offset(point(off.x, px(ny)));
            }
            "up" => {
                let off = self.viewport_scroll.offset();
                let ny = (f32::from(off.y) + 120.0).min(0.0);
                self.viewport_scroll.set_offset(point(off.x, px(ny)));
            }
            "home" => self.go_to_page(0),
            "end" => {
                let n = self.engine.page_count();
                if n > 0 {
                    self.go_to_page(n - 1);
                }
            }
            "+" | "=" => self.zoom_in(),
            "-" => self.zoom_out(),
            "0" => self.reset_zoom(),
            "/" => self.open_search(window),
            "n" => {
                if shift {
                    self.prev_search_result();
                } else {
                    self.next_search_result();
                }
            }
            _ => return,
        }
        cx.notify();
    }

    fn icon_btn(
        &self,
        id: &'static str,
        icon_path: &'static str,
        size_px: f32,
        active: bool,
        enabled: bool,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let focused = self.keyboard_focus.is_some() && control_for(id) == self.keyboard_focus;
        let pal = self.theme.palette;
        let accent = self.theme.accent;
        div()
            .id(id)
            .w(px(30.0))
            .h(px(30.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(self.theme.small_radius()))
            .bg(if active {
                rgb(pal.hover)
            } else {
                rgba(0x00000000)
            })
            .border_1()
            .border_color(if active {
                rgb(accent)
            } else {
                rgba(0x00000000)
            })
            .when(focused, |d| d.bg(rgb(pal.hover)).border_color(rgb(accent)))
            .opacity(if enabled { 1.0 } else { 0.35 })
            .when(enabled, |d| {
                d.cursor(CursorStyle::PointingHand)
                    .hover(|s| s.bg(rgb(pal.hover)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.dismiss_active_inputs(window);
                        on_click(this, window, cx);
                        cx.notify();
                    }))
            })
            .child(
                svg()
                    .path(icon_path)
                    .size(px(size_px))
                    .text_color(rgb(pal.text)),
            )
    }

    fn render_header(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = self.theme.palette;
        let radius = self.theme.radius;
        let small_radius = self.theme.small_radius();
        let has_doc = self.has_document();
        let has_toc = has_doc && !self.engine.table_of_contents().is_empty();
        let title_text = if has_doc {
            let t = self.engine.title();
            if t.is_empty() {
                self.engine
                    .file_path()
                    .and_then(|p| p.file_name())
                    .and_then(|s| s.to_str())
                    .unwrap_or("Omadoc")
                    .to_string()
            } else {
                t.to_string()
            }
        } else {
            "Omadoc".to_string()
        };

        let chapter_text = if has_doc {
            chapter_at(self.engine.table_of_contents(), self.current_page)
                .map(|i| self.engine.table_of_contents()[i].title.clone())
                .filter(|chapter| *chapter != title_text)
        } else {
            None
        };
        let accent = self.theme.accent;
        let fit_tip = if self.fit_mode == FitMode::FitWidth {
            "Fit to Page (P)"
        } else {
            "Fit to Width (W)"
        };
        let zoom_focused = self.active_input == ActiveInput::Zoom;
        let zoom_display = if zoom_focused {
            format!("{}|", self.zoom_input.value)
        } else {
            self.zoom_input.value.clone()
        };

        let mut center_island = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(2.0))
            .h(px(34.0))
            .px(px(6.0))
            .rounded(px(radius))
            .bg(rgb(pal.raised))
            .border_1()
            .border_color(rgb(pal.border))
            .child(self.icon_btn(
                "btn-zoom-out",
                "icons/zoom-out.svg",
                13.0,
                false,
                true,
                |this, _, _| this.zoom_out(),
                cx,
            )
            .tooltip(self.tip("Zoom Out (-)")))
            .child(
                div()
                    .id("zoom-box")
                    .tooltip(self.tip("Zoom percentage (click to edit)"))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_center()
                    .w(px(54.0))
                    .h(px(24.0))
                    .px(px(4.0))
                    .rounded(px(small_radius))
                    .bg(if zoom_focused {
                        rgb(pal.raised)
                    } else {
                        rgba(0x00000000)
                    })
                    .border_1()
                    .border_color(if zoom_focused {
                        rgb(accent)
                    } else {
                        rgb(pal.border)
                    })
                    .cursor(CursorStyle::IBeam)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.menu_open = false;
                        this.active_input = ActiveInput::Zoom;
                        this.zoom_input.dirty = false;
                        this.zoom_input.value.clear();
                        window.focus(&this.zoom_input.focus);
                        cx.notify();
                    }))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if zoom_focused {
                                rgb(pal.text)
                            } else {
                                rgb(pal.text_soft)
                            })
                            .child(zoom_display),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(if zoom_focused {
                                rgb(accent)
                            } else {
                                rgb(pal.faint)
                            })
                            .child("%"),
                    ),
            )
            .child(self.icon_btn(
                "btn-zoom-in",
                "icons/zoom-in.svg",
                13.0,
                false,
                true,
                |this, _, _| this.zoom_in(),
                cx,
            )
            .tooltip(self.tip("Zoom In (+)")))
            .child(div().w(px(1.0)).h(px(16.0)).mx(px(4.0)).bg(rgb(pal.border)))
            .child(self.icon_btn(
                "btn-fit",
                if self.fit_mode == FitMode::FitWidth {
                    "icons/fit-page.svg"
                } else {
                    "icons/fit-width.svg"
                },
                14.0,
                self.fit_mode != FitMode::Free,
                true,
                |this, _, _| {
                    if this.fit_mode == FitMode::FitWidth {
                        this.fit_to_page();
                    } else {
                        this.fit_to_width();
                    }
                },
                cx,
            )
            .tooltip(self.tip(fit_tip)))
            .child(div().w(px(1.0)).h(px(16.0)).mx(px(4.0)).bg(rgb(pal.border)))
            .child(self.icon_btn(
                "btn-tool-hl",
                "icons/highlighter.svg",
                14.0,
                self.active_tool == ActiveTool::Highlight,
                true,
                |this, _, _| {
                    this.active_tool = if this.active_tool == ActiveTool::Highlight {
                        ActiveTool::Pan
                    } else {
                        ActiveTool::Highlight
                    };
                },
                cx,
            )
            .tooltip(self.tip("Highlight Area (H)")));

        if self.active_tool == ActiveTool::Highlight {
            let mut swatches = div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .mx(px(4.0));
            for (i, hex_str) in PRESET_COLORS.iter().enumerate() {
                let col_u32 = parse_hex_color(hex_str);
                let selected = self.active_color == *hex_str;
                let hex_owned = (*hex_str).to_string();
                swatches = swatches.child(
                    div()
                        .id(("hl-swatch", i))
                        .w(px(14.0))
                        .h(px(14.0))
                        .rounded(px(7.0))
                        .bg(rgb(col_u32))
                        .border_1()
                        .border_color(if selected {
                            rgb(pal.text)
                        } else {
                            rgba(0x00000040)
                        })
                        .cursor(CursorStyle::PointingHand)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.active_color = hex_owned.clone();
                            cx.notify();
                        })),
                );
            }
            center_island = center_island.child(swatches);
        }

        div()
            .w_full()
            .h(px(48.0))
            .px(px(12.0))
            .bg(rgb(pal.panel))
            .border_b_1()
            .border_color(rgb(pal.border))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .child(
                // Group 1: TOC + Title
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .max_w(px(460.0))
                    .overflow_hidden()
                    .when(has_toc, |d| {
                        d.child(self.icon_btn(
                            "btn-toc",
                            "icons/sidebar.svg",
                            16.0,
                            self.toc_visible,
                            true,
                            |this, _, _| this.toc_visible = !this.toc_visible,
                            cx,
                        )
                        .tooltip(self.tip("Table of Contents (T)")))
                    })
                    .when(has_doc, |d| {
                        d.child(
                            svg()
                                .path("icons/document.svg")
                                .size(px(16.0))
                                .text_color(rgb(pal.text)),
                        )
                    })
                    .child(
                        div()
                            .flex_shrink_0()
                            .max_w(px(260.0))
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(pal.text))
                            .truncate()
                            .child(title_text),
                    )
                    .children(chapter_text.map(|chapter| {
                        div()
                            .text_sm()
                            .text_color(rgb(pal.muted))
                            .truncate()
                            .child(format!("· {chapter}"))
                    })),
            )
            .child(if has_doc {
                center_island.into_any_element()
            } else {
                div().into_any_element()
            })
            .child(
                // Group 3: Search, Night Mode, More Menu
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .when(has_doc, |d| {
                        d.child(self.icon_btn(
                            "btn-search",
                            "icons/search.svg",
                            16.0,
                            self.search_visible,
                            true,
                            |this, window, _| {
                                if this.search_visible {
                                    this.close_search(window);
                                } else {
                                    this.open_search(window);
                                }
                            },
                            cx,
                        )
                        .tooltip(self.tip("Find in Document (/)")))
                        .child(self.icon_btn(
                            "btn-dark",
                            if self.dark_mode {
                                "icons/sun.svg"
                            } else {
                                "icons/moon.svg"
                            },
                            16.0,
                            self.dark_mode,
                            true,
                            |this, _, _| this.toggle_dark_mode(),
                            cx,
                        )
                        .tooltip(self.tip("Night Reading Mode (D)")))
                    })
                    .child(self.icon_btn(
                        "btn-more",
                        "icons/dots-vertical.svg",
                        16.0,
                        self.menu_open,
                        true,
                        |this, _, _| this.menu_open = !this.menu_open,
                        cx,
                    )
                    .tooltip(self.tip("More Options"))),
            )
    }

    fn render_more_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = self.theme.palette;
        let has_doc = self.has_document();
        let has_highlights = has_doc && !self.annotations.is_empty();
        let radius = self.theme.radius;

        // Only what can be done right now is listed, each with its shortcut.
        let menu_item = |id: &'static str,
                         label: &str,
                         shortcut: &'static str,
                         action: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            div()
                .id(id)
                .w_full()
                .h(px(32.0))
                .px(px(10.0))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .rounded(px(radius.min(4.0)))
                .text_xs()
                .cursor(CursorStyle::PointingHand)
                .hover(move |s| s.bg(rgb(pal.hover)))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.menu_open = false;
                    action(this, window, cx);
                    cx.notify();
                }))
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(pal.text))
                        .child(self.tr.tr(label).to_string()),
                )
                .child(div().text_color(rgb(pal.faint)).child(shortcut))
        };
        let divider = || div().w_full().h(px(1.0)).my(px(4.0)).bg(rgb(pal.border));

        div()
            .id("more-menu-backdrop")
            .absolute()
            .inset_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.menu_open = false;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .id("more-menu-popup")
                    .absolute()
                    .top(px(52.0))
                    .right(px(12.0))
                    .w(px(244.0))
                    .p(px(6.0))
                    .rounded(px(radius))
                    .bg(rgb(pal.raised))
                    .border_1()
                    .border_color(rgb(pal.border))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(menu_item(
                        "mi-open",
                        "Open Document",
                        "Ctrl+O",
                        |this, _, cx| this.open_portal(cx),
                    ))
                    .when(has_doc, |d| {
                        d.child(menu_item(
                            "mi-save-copy",
                            "Save a Copy…",
                            "Ctrl+S",
                            |this, _, cx| this.save_as_portal(cx),
                        ))
                        .child(menu_item(
                            "mi-focus",
                            "Focus Mode",
                            "F",
                            |this, _, _| this.toggle_focus_mode(),
                        ))
                    })
                    .when(has_highlights, |d| {
                        d.child(divider()).child(menu_item(
                            "mi-clear-all",
                            "Remove All Highlights",
                            "",
                            |this, _, _| this.clear_all_annotations(),
                        ))
                    })
                    .child(divider())
                    .child(menu_item(
                        "mi-help",
                        "Keyboard Shortcuts",
                        "?",
                        |this, _, _| this.help_visible = !this.help_visible,
                    ))
                    .when(has_doc, |d| {
                        d.child(menu_item(
                            "mi-close",
                            "Close Document",
                            "Ctrl+W",
                            |this, _, _| this.close_document(),
                        ))
                    }),
            )
            .with_animation("menu-open", fade_in(), |el, t| el.opacity(t))
    }

    fn render_toc_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = self.theme.palette;
        let small_radius = self.theme.small_radius();
        let toc = self.engine.table_of_contents();
        let current_chapter = chapter_at(toc, self.current_page);
        let accent = self.theme.accent;

        let mut list = div()
            .id("toc-list")
            .flex_1()
            .w_full()
            .overflow_scroll()
            .track_scroll(&self.toc_scroll)
            .p(px(6.0))
            .flex()
            .flex_col()
            .gap(px(2.0));

        for (idx, entry) in toc.iter().enumerate() {
            let target_page = entry.page;
            let title_fallback = entry.title.clone();
            let indent = (entry.depth.min(6) * 14) as f32;
            let is_current = current_chapter == Some(idx);

            list = list.child(
                div()
                    .id(("toc-item", idx))
                    .w_full()
                    .h(px(32.0))
                    .pl(px(8.0 + indent))
                    .pr(px(8.0))
                    .rounded(px(small_radius))
                    .bg(if is_current {
                        rgb(pal.hover)
                    } else {
                        rgba(0x00000000)
                    })
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .cursor(CursorStyle::PointingHand)
                    .hover(|s| s.bg(rgb(pal.hover)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(p) = target_page {
                            this.go_to_page(p);
                        } else {
                            this.run_search(&title_fallback);
                        }
                        cx.notify();
                    }))
                    .child(
                        div()
                            .w(px(4.0))
                            .h(px(4.0))
                            .rounded(px(2.0))
                            .bg(rgb(accent)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(if is_current {
                                rgb(pal.text)
                            } else {
                                rgb(pal.text_soft)
                            })
                            .truncate()
                            .child(entry.title.clone()),
                    ),
            );
        }

        div()
            .w(px(280.0))
            .h_full()
            .bg(rgb(pal.panel))
            .border_r_1()
            .border_color(rgb(pal.border))
            .flex()
            .flex_col()
            .child(
                div()
                    .w_full()
                    .h(px(40.0))
                    .px(px(14.0))
                    .bg(rgb(pal.panel))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(pal.muted))
                            .child(self.tr.tr("Table of Contents").to_string()),
                    )
                    .child(self.icon_btn(
                        "btn-toc-close",
                        "icons/close.svg",
                        14.0,
                        false,
                        true,
                        |this, _, _| this.toc_visible = false,
                        cx,
                    )
                    .tooltip(self.tip("Close (Esc)"))),
            )
            .child(list)
            .with_animation("contents-open", fade_in(), |el, t| el.opacity(t))
    }

    fn render_empty_state(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = self.theme.palette;
        let radius = self.theme.radius;
        let small_radius = self.theme.small_radius();
        let accent = self.theme.accent;
        let accent_fg = self.theme.accent_foreground();

        let pill = |label: &str| {
            div()
                .px(px(10.0))
                .py(px(5.0))
                .rounded(px(small_radius))
                .bg(rgb(pal.raised))
                .border_1()
                .border_color(rgb(pal.border))
                .text_xs()
                .text_color(rgb(pal.muted))
                .child(label.to_string())
        };

        // Recent documents as covers, four to a row (filling the 520px column
        // exactly), each with how far it was read.
        const CARD_WIDTH: f32 = 121.0;
        const COVER_HEIGHT: f32 = 158.0;
        let mut grid = div().w_full().flex().flex_row().flex_wrap().gap(px(12.0));
        for (idx, path) in self.recent_files.iter().enumerate() {
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("file")
                .to_string();
            let folder = path.parent().map(display_folder).unwrap_or_default();
            let progress = self
                .recent_progress
                .get(idx)
                .copied()
                .flatten()
                .filter(|(_, pages)| *pages > 0);
            let cover = match self.covers.get(path) {
                Some(image) => img(image.clone())
                    .size_full()
                    .object_fit(ObjectFit::Cover)
                    .into_any_element(),
                None => div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        svg()
                            .path("icons/document.svg")
                            .size(px(26.0))
                            .text_color(rgb(pal.faint)),
                    )
                    .into_any_element(),
            };
            let detail = match progress {
                Some((page, pages)) => div()
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .child(
                        div()
                            .w_full()
                            .h(px(3.0))
                            .bg(rgb(pal.border))
                            .child(
                                div()
                                    .h_full()
                                    .w(relative((page + 1) as f32 / pages as f32))
                                    .bg(rgb(accent)),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(pal.faint))
                            .truncate()
                            .child(self.tr.tr_args(
                                "Page %1 of %2",
                                &[(page + 1).to_string().as_str(), pages.to_string().as_str()],
                            )),
                    )
                    .into_any_element(),
                None => div()
                    .text_xs()
                    .text_color(rgb(pal.faint))
                    .truncate()
                    .child(folder)
                    .into_any_element(),
            };
            let p_clone = path.clone();
            grid = grid.child(
                div()
                    .id(("recent-item", idx))
                    .border_1()
                    .border_color(if self.keyboard_focus == Some(Control::Recent(idx)) {
                        rgb(accent)
                    } else {
                        rgba(0x00000000)
                    })
                    .tooltip(self.hover_label(path.display().to_string().into()))
                    .w(px(CARD_WIDTH))
                    .p(px(4.0))
                    .rounded(px(small_radius))
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .cursor(CursorStyle::PointingHand)
                    .hover(|s| s.bg(rgb(pal.hover)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_file(&p_clone);
                        cx.notify();
                    }))
                    .child(
                        div()
                            .w_full()
                            .h(px(COVER_HEIGHT))
                            .rounded(px(small_radius))
                            .overflow_hidden()
                            .bg(rgb(pal.raised))
                            .border_1()
                            .border_color(rgb(pal.border))
                            .child(cover),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(pal.text_soft))
                            .truncate()
                            .child(name),
                    )
                    .child(detail),
            );
        }
        let recents_section = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(pal.muted))
                            .child(self.tr.tr("Recent Documents").to_string()),
                    )
                    .child(
                        self.icon_btn(
                            "btn-clear-recents",
                            "icons/close.svg",
                            12.0,
                            false,
                            true,
                            |this, _, _| this.clear_recents(),
                            cx,
                        )
                        .tooltip(self.tip("Clear Recent Files")),
                    ),
            )
            .child(grid);

        div()
            .id("start-screen")
            .size_full()
            .overflow_y_scroll()
            .child(
                div()
                    .w_full()
                    .min_h_full()
                    .px(px(24.0))
                    .py(px(32.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .w(px(520.0))
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(24.0))
                            .child(
                                div()
                                    .w_full()
                                    .px(px(28.0))
                                    .py(px(if self.recent_files.is_empty() { 36.0 } else { 26.0 }))
                                    .rounded(px(radius))
                                    .bg(rgb(pal.panel))
                                    .border_1()
                                    .border_color(rgb(pal.border))
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .justify_center()
                                    .gap(px(16.0))
                                    .child(
                                        div()
                                            .w(px(56.0))
                                            .h(px(56.0))
                                            .rounded(px(small_radius))
                                            .bg(rgb(pal.hover))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(
                                                svg()
                                                    .path("icons/document.svg")
                                                    .size(px(26.0))
                                                    .text_color(rgb(pal.text)),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .items_center()
                                            .gap(px(4.0))
                                            .child(
                                                div()
                                                    .text_base()
                                                    .font_weight(FontWeight::BOLD)
                                                    .text_color(rgb(pal.text))
                                                    .child(
                                                        self.tr.tr("Drop PDF, Manga or EPUB here").to_string(),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(rgb(pal.faint))
                                                    .child(
                                                        self.tr
                                                            .tr("or select a document from your files")
                                                            .to_string(),
                                                    ),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id("btn-browse-files")
                                            .border_2()
                                            .border_color(if self.keyboard_focus == Some(Control::Browse) {
                                                rgb(pal.text)
                                            } else {
                                                rgb(accent)
                                            })
                                            .px(px(14.0))
                                            .py(px(8.0))
                                            .rounded(px(radius))
                                            .bg(rgb(accent))
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(6.0))
                                            .cursor(CursorStyle::PointingHand)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.open_portal(cx);
                                            }))
                                            .child(
                                                svg()
                                                    .path("icons/folder.svg")
                                                    .size(px(15.0))
                                                    .text_color(rgb(accent_fg)),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(rgb(accent_fg))
                                                    .child(self.tr.tr("Browse Files (Ctrl+O)").to_string()),
                                            ),
                                    ),
                            )
                            .when(!self.recent_files.is_empty(), |d| d.child(recents_section))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(10.0))
                                    .child(pill(self.tr.tr("Space: Next Page")))
                                    .child(pill(self.tr.tr("D: Night Mode")))
                                    .child(pill(self.tr.tr("/: Search")))
                                    .child(pill(self.tr.tr("?: All Shortcuts"))),
                            ),
                    ),
            )
    }

    fn render_document_viewport(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = self.theme.palette;
        let small_radius = self.theme.small_radius();
        self.ensure_rendered_page();
        let search_highlights = self.current_search_highlights();
        let page_annots: Vec<(String, NormRect, u32)> = self
            .annotations
            .iter()
            .filter(|a| a.page == self.current_page)
            .map(|a| {
                let r = unrotated_to_rendered(
                    self.rotation,
                    NormRect {
                        x: a.ux,
                        y: a.uy,
                        width: a.uw,
                        height: a.uh,
                    },
                );
                (a.id.clone(), r, parse_hex_color(&a.color))
            })
            .collect();

        let (disp_w, disp_h) = if let Some(ref img_arc) = self.rendered_image {
            let sz = img_arc.size(0);
            (sz.width.0 as f32, sz.height.0 as f32)
        } else {
            let (pw, ph) = self.effective_page_size(self.current_page);
            let scale = (140.0 * self.zoom) / 72.0;
            ((pw * scale).max(100.0) as f32, (ph * scale).max(100.0) as f32)
        };

        let accent = self.theme.accent;
        let page_bounds_cell = self.page_bounds.clone();
        let vp_bounds_cell = self.viewport_bounds.clone();

        let mut paper = div()
            .id("page-paper")
            .relative()
            .w(px(disp_w))
            .h(px(disp_h))
            .rounded(px(small_radius))
            .shadow_lg()
            .bg(rgb(if self.dark_mode { pal.night_colors().0 } else { 0xffffff }))
            .border_1()
            .border_color(rgb(pal.border))
            .cursor(if self.active_tool == ActiveTool::Highlight {
                CursorStyle::Crosshair
            } else {
                CursorStyle::Arrow
            })
            .child(
                // Track exact rendered page bounds for drag-highlight coordinate mapping
                canvas(
                    move |bounds, _, _| {
                        page_bounds_cell.set(bounds);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            );

        if let Some(ref frame) = self.rendered_image {
            paper = paper.child(
                img(frame.clone())
                    .w(px(disp_w))
                    .h(px(disp_h))
                    .object_fit(ObjectFit::Fill)
                    .with_animation(
                        ("page-turn", self.current_page),
                        Animation::new(Duration::from_millis(120)).with_easing(ease_in_out),
                        |el, t| el.opacity(0.4 + 0.6 * t),
                    ),
            );
        }

        // Layer 0.5: Search Match Highlights
        for (idx, r) in search_highlights.into_iter().enumerate() {
            paper = paper.child(
                div()
                    .id(("sh-hl", idx))
                    .absolute()
                    .left(px((r.x as f32 * disp_w).round()))
                    .top(px((r.y as f32 * disp_h).round()))
                    .w(px((r.width as f32 * disp_w).round().max(4.0)))
                    .h(px((r.height as f32 * disp_h).round().max(4.0)))
                    .rounded(px(2.0))
                    .bg(rgb_alpha(accent, 0.42))
                    .border_1()
                    .border_color(rgb(accent)),
            );
        }

        // Layer 1: User Area Highlights
        for (hl_id, r, col_u32) in page_annots {
            let hovered = self.hovered_highlight_id.as_deref() == Some(hl_id.as_str());
            let id_hover = hl_id.clone();
            let id_del = hl_id.clone();
            let x = (r.x as f32 * disp_w).round();
            let y = (r.y as f32 * disp_h).round();
            let w = (r.width as f32 * disp_w).round().max(4.0);
            let h = (r.height as f32 * disp_h).round().max(4.0);

            let mut hl_box = div()
                .id(SharedString::from(format!("hl-{hl_id}")))
                .absolute()
                .left(px(x))
                .top(px(y))
                .w(px(w))
                .h(px(h))
                .rounded(px(2.0))
                .bg(rgb_alpha(col_u32, if hovered { 0.60 } else { 0.40 }))
                .border_1()
                .border_color(if hovered {
                    rgb(col_u32)
                } else {
                    rgba(0x00000000)
                })
                .on_hover(cx.listener(move |this, is_hovered, _, cx| {
                    if *is_hovered {
                        this.hovered_highlight_id = Some(id_hover.clone());
                    } else if this.hovered_highlight_id.as_deref() == Some(id_hover.as_str()) {
                        this.hovered_highlight_id = None;
                    }
                    cx.notify();
                }));

            if hovered {
                hl_box = hl_box.child(
                    div()
                        .id(SharedString::from(format!("hl-del-{hl_id}")))
                        .tooltip(self.tip("Delete highlight"))
                        .absolute()
                        .top(px(-8.0))
                        .right(px(-8.0))
                        .w(px(18.0))
                        .h(px(18.0))
                        .rounded(px(9.0))
                        .bg(rgb(pal.raised))
                        .border_1()
                        .border_color(rgb(pal.border_strong))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor(CursorStyle::PointingHand)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.delete_annotation(&id_del);
                            cx.notify();
                        }))
                        .child(
                            svg()
                                .path("icons/trash.svg")
                                .size(px(10.0))
                                .text_color(rgb(pal.text)),
                        ),
                );
            }

            paper = paper.child(hl_box);
        }

        // Layer 2: Drag Highlight Selection Preview
        if self.is_drawing && self.active_tool == ActiveTool::Highlight {
            let x0 = f32::from(self.drag_start.x).min(f32::from(self.drag_current.x));
            let y0 = f32::from(self.drag_start.y).min(f32::from(self.drag_current.y));
            let w = (f32::from(self.drag_current.x) - f32::from(self.drag_start.x)).abs();
            let h = (f32::from(self.drag_current.y) - f32::from(self.drag_start.y)).abs();
            let col_u32 = parse_hex_color(&self.active_color);
            paper = paper.child(
                div()
                    .absolute()
                    .left(px(x0))
                    .top(px(y0))
                    .w(px(w))
                    .h(px(h))
                    .rounded(px(2.0))
                    .bg(rgb_alpha(col_u32, 0.35))
                    .border_1()
                    .border_color(rgb(col_u32)),
            );
        }

        // Drag handlers when Highlight tool is active
        if self.active_tool == ActiveTool::Highlight {
            paper = paper
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                        let b = this.page_bounds.get();
                        let rel = point(ev.position.x - b.origin.x, ev.position.y - b.origin.y);
                        this.is_drawing = true;
                        this.drag_start = rel;
                        this.drag_current = rel;
                        cx.notify();
                    }),
                )
                .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                    if this.is_drawing {
                        let b = this.page_bounds.get();
                        this.drag_current =
                            point(ev.position.x - b.origin.x, ev.position.y - b.origin.y);
                        cx.notify();
                    }
                }))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, ev: &MouseUpEvent, _, cx| {
                        if this.is_drawing {
                            this.is_drawing = false;
                            let b = this.page_bounds.get();
                            let bw = f32::from(b.size.width);
                            let bh = f32::from(b.size.height);
                            let end = point(ev.position.x - b.origin.x, ev.position.y - b.origin.y);
                            let x0 = f32::from(this.drag_start.x).min(f32::from(end.x));
                            let y0 = f32::from(this.drag_start.y).min(f32::from(end.y));
                            let w = (f32::from(end.x) - f32::from(this.drag_start.x)).abs();
                            let h = (f32::from(end.y) - f32::from(this.drag_start.y)).abs();
                            if w > 4.0 && h > 4.0 && bw > 0.0 && bh > 0.0 {
                                this.add_highlight(NormRect {
                                    x: (x0 / bw) as f64,
                                    y: (y0 / bh) as f64,
                                    width: (w / bw) as f64,
                                    height: (h / bh) as f64,
                                });
                            }
                            cx.notify();
                        }
                    }),
                );
        }

        div()
            .id("doc-viewport-scroll")
            .size_full()
            .overflow_scroll()
            .track_scroll(&self.viewport_scroll)
            .on_scroll_wheel(cx.listener(|this, ev: &ScrollWheelEvent, window, cx| {
                this.handle_wheel(ev, window, cx);
            }))
            .child(
                canvas(
                    move |bounds, _, _| {
                        vp_bounds_cell.set(bounds);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
            .child(
                div()
                    .min_w_full()
                    .min_h_full()
                    .p(px(32.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(paper),
            )
    }

    fn render_search_hud(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = self.theme.palette;
        let radius = self.theme.radius;
        let small_radius = self.theme.small_radius();
        let focused = self.active_input == ActiveInput::Search;
        let has_query = !self.search_query.is_empty();
        let has_results = !self.search_results.is_empty();
        let accent = self.theme.accent;
        let accent_fg = self.theme.accent_foreground();

        let match_label = if has_results {
            let cur = self.search_index.map_or(1, |i| i + 1);
            self.tr.tr_args(
                "%1 of %2",
                &[
                    cur.to_string().as_str(),
                    self.search_results.len().to_string().as_str(),
                ],
            )
        } else {
            self.tr.tr("0 matches").to_string()
        };

        let show_placeholder = self.search_input.value.is_empty() && !self.search_input.hovered;
        let display_text = if self.search_input.value.is_empty() {
            if focused {
                "|".to_string()
            } else {
                String::new()
            }
        } else if focused {
            format!("{}|", self.search_input.value)
        } else {
            self.search_input.value.clone()
        };

        div()
            .id("floating-search")
            .absolute()
            .top(px(12.0))
            .right(px(16.0))
            .w(px(360.0))
            .h(px(42.0))
            .px(px(12.0))
            .rounded(px(radius))
            .bg(rgb(pal.raised))
            .border_1()
            .border_color(rgb(pal.border))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                svg()
                    .path("icons/search.svg")
                    .size(px(15.0))
                    .text_color(rgb(pal.text)),
            )
            .child(
                div()
                    .id("search-input-box")
                    .relative()
                    .flex_1()
                    .h_full()
                    .flex()
                    .items_center()
                    .cursor(CursorStyle::IBeam)
                    .on_hover(cx.listener(|this, hovered, _, cx| {
                        this.search_input.hovered = *hovered;
                        cx.notify();
                    }))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_search(window);
                        cx.notify();
                    }))
                    .when(show_placeholder, |d| {
                        d.child(
                            div()
                                .absolute()
                                .left(px(3.0))
                                .text_xs()
                                .text_color(rgb(pal.faint))
                                .child(self.tr.tr("Find in document...").to_string()),
                        )
                    })
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(pal.text))
                            .truncate()
                            .child(display_text),
                    ),
            )
            .when(has_query, |d| {
                d.child(
                    div()
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(small_radius))
                        .bg(if has_results {
                            rgb(accent)
                        } else {
                            rgb(pal.hover)
                        })
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if has_results {
                            rgb(accent_fg)
                        } else {
                            rgb(pal.muted)
                        })
                        .child(match_label),
                )
            })
            .child(self.icon_btn(
                "btn-search-prev",
                "icons/arrow-up.svg",
                14.0,
                false,
                has_results,
                |this, _, _| this.prev_search_result(),
                cx,
            )
            .tooltip(self.tip("Previous match (Shift+N)")))
            .child(self.icon_btn(
                "btn-search-next",
                "icons/arrow-down.svg",
                14.0,
                false,
                has_results,
                |this, _, _| this.next_search_result(),
                cx,
            )
            .tooltip(self.tip("Next match (N)")))
            .child(self.icon_btn(
                "btn-search-close",
                "icons/close.svg",
                14.0,
                false,
                true,
                |this, window, _| this.close_search(window),
                cx,
            )
            .tooltip(self.tip("Close Search (Esc)")))
            .with_animation("search-open", fade_in(), |el, t| el.opacity(t))
    }

    fn render_goto_hud(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = self.theme.palette;
        let radius = self.theme.radius;
        let small_radius = self.theme.small_radius();
        let total = self.engine.page_count();
        let can_prev = self.current_page > 0;
        let can_next = self.current_page + 1 < total;
        let focused = self.active_input == ActiveInput::GoToPage;
        let accent = self.theme.accent;

        let display_val = if focused {
            format!("{}|", self.goto_input.value)
        } else {
            (self.current_page + 1).to_string()
        };

        div()
            .id("goto-hud")
            .absolute()
            .bottom(px(20.0))
            .left(px(0.0))
            .right(px(0.0))
            .flex()
            .justify_center()
            .child(
                div()
                    .px(px(8.0))
                    .h(px(40.0))
                    .rounded(px(radius))
                    .bg(rgb_alpha(pal.raised, 0.93))
                    .border_1()
                    .border_color(rgb(pal.border))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .id("goto-minus")
                            .tooltip(self.tip("Previous page"))
                            .w(px(28.0))
                            .h(px(28.0))
                            .rounded(px(14.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .opacity(if can_prev { 1.0 } else { 0.35 })
                            .text_base()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(pal.text))
                            .when(can_prev, |d| {
                                d.cursor(CursorStyle::PointingHand)
                                    .hover(|s| s.bg(rgb(pal.hover)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.prev_page();
                                        cx.notify();
                                    }))
                            })
                            .child(
                                svg()
                                    .path("icons/chevron-left.svg")
                                    .size(px(14.0))
                                    .text_color(rgb(pal.text)),
                            ),
                    )
                    .child(
                        div()
                            .id("goto-input-box")
                            .tooltip(self.tip("Go to page"))
                            .min_w(px(46.0))
                            .h(px(26.0))
                            .px(px(6.0))
                            .rounded(px(small_radius))
                            .bg(if focused { rgb(pal.panel) } else { rgb(pal.raised) })
                            .border_1()
                            .border_color(if focused { rgb(accent) } else { rgb(pal.border) })
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor(CursorStyle::IBeam)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.active_input = ActiveInput::GoToPage;
                                this.goto_input.dirty = false;
                                this.goto_input.value.clear();
                                window.focus(&this.goto_input.focus);
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(pal.text))
                                    .child(display_val),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(pal.muted))
                            .pr(px(2.0))
                            .child(format!("/ {total}")),
                    )
                    .child(
                        div()
                            .id("goto-plus")
                            .tooltip(self.tip("Next page"))
                            .w(px(28.0))
                            .h(px(28.0))
                            .rounded(px(14.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .opacity(if can_next { 1.0 } else { 0.35 })
                            .text_base()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(pal.text))
                            .when(can_next, |d| {
                                d.cursor(CursorStyle::PointingHand)
                                    .hover(|s| s.bg(rgb(pal.hover)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.next_page();
                                        cx.notify();
                                    }))
                            })
                            .child(
                                svg()
                                    .path("icons/chevron-right.svg")
                                    .size(px(14.0))
                                    .text_color(rgb(pal.text)),
                            ),
                    ),
            )
    }

    fn render_help_modal(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = self.theme.palette;
        let radius = self.theme.radius;
        let small_radius = self.theme.small_radius();
        let accent = self.theme.accent;
        let badge = |k: &str| {
            div()
                .px(px(6.0))
                .py(px(2.0))
                .rounded(px(small_radius))
                .bg(rgb(pal.hover))
                .border_1()
                .border_color(rgb(pal.border_strong))
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(pal.text))
                .child(k.to_string())
        };

        let row = |keys: Vec<&str>, desc: &str| {
            let mut krow = div().flex().flex_row().gap(px(4.0));
            for k in keys {
                krow = krow.child(badge(k));
            }
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(krow)
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(pal.text_soft))
                        .child(desc.to_string()),
                )
        };

        div()
            .id("help-modal-backdrop")
            .absolute()
            .inset_0()
            .bg(rgb_alpha(pal.base, 0.8))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.help_visible = false;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .id("help-modal-card")
                    .w(px(640.0))
                    .p(px(24.0))
                    .rounded(px(radius))
                    .bg(rgb(pal.raised))
                    .border_1()
                    .border_color(rgb(pal.border_strong))
                    .flex()
                    .flex_col()
                    .gap(px(20.0))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_lg()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(pal.text))
                                    .child(self.tr.tr("Keyboard Shortcuts").to_string()),
                            )
                            .child(self.icon_btn(
                                "btn-help-close",
                                "icons/close.svg",
                                14.0,
                                false,
                                true,
                                |this, _, _| this.help_visible = false,
                                cx,
                            )
                            .tooltip(self.tip("Close (Esc)"))),
                    )
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_row()
                            .gap(px(32.0))
                            .child(
                                div()
                                    .flex_1()
                                    .flex()
                                    .flex_col()
                                    .gap(px(10.0))
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(rgb(accent))
                                            .child(self.tr.tr("NAVIGATION & VIEW").to_string()),
                                    )
                                    .child(row(
                                        vec!["→", "J", "Space", "PgDn"],
                                        self.tr.tr("Next page"),
                                    ))
                                    .child(row(
                                        vec!["←", "K", "Shift+Space", "PgUp"],
                                        self.tr.tr("Previous page"),
                                    ))
                                    .child(row(vec!["Home", "End"], self.tr.tr("First / Last page")))
                                    .child(row(
                                        vec!["+", "−", "0"],
                                        self.tr.tr("Zoom In / Out / 100%"),
                                    ))
                                    .child(row(vec!["W", "P"], self.tr.tr("Fit to Width / Page")))
                                    .child(row(vec!["Ctrl+Scroll"], self.tr.tr("Zoom with the mouse")))
                                    .child(row(vec!["R", "Shift+R"], self.tr.tr("Rotate CW / CCW")))
                                    .child(row(vec!["D"], self.tr.tr("Night reading mode")))
                                    .child(row(vec!["F"], self.tr.tr("Focus mode"))),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .flex()
                                    .flex_col()
                                    .gap(px(10.0))
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(rgb(accent))
                                            .child(
                                                self.tr.tr("DOCUMENT & ANNOTATIONS").to_string(),
                                            ),
                                    )
                                    .child(row(vec!["H", "V"], self.tr.tr("Highlight / Pan")))
                                    .child(row(vec!["T"], self.tr.tr("Toggle Contents")))
                                    .child(row(vec!["/"], self.tr.tr("Find in document")))
                                    .child(row(vec!["N", "Shift+N"], self.tr.tr("Next / Prev match")))
                                    .child(row(vec!["Ctrl+O", "O"], self.tr.tr("Open document")))
                                    .child(row(vec!["Ctrl+S"], self.tr.tr("Save copy")))
                                    .child(row(vec!["Ctrl+W"], self.tr.tr("Close Document")))
                                    .child(row(vec!["Tab", "Enter"], self.tr.tr("Move between and press buttons")))
                                    .child(row(vec!["Esc", "Q"], self.tr.tr("Close / Quit"))),
                            ),
                    ),
            )
            .with_animation("help-open", fade_in(), |el, t| el.opacity(t))
    }
}

impl Render for OmadocApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = self.theme.palette;
        let radius = self.theme.radius;
        self.flush_retired_images(window);

        if let Some((_, _, deadline)) = &self.toast {
            let deadline = *deadline;
            if Instant::now() >= deadline {
                self.toast = None;
            } else if self.toast_timer.is_none() {
                let wait = deadline.saturating_duration_since(Instant::now());
                self.toast_timer = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(wait).await;
                    let _ = this.update(cx, |app, cx| {
                        app.toast_timer = None;
                        cx.notify();
                    });
                }));
            }
        }

        // Name the window after the document, so the window switcher and
        // anything else listing windows says what is being read.
        let title = match self.engine.file_path() {
            Some(_) if !self.engine.title().is_empty() => format!("{} — Omadoc", self.engine.title()),
            Some(path) => format!(
                "{} — Omadoc",
                path.file_name().and_then(|s| s.to_str()).unwrap_or("Omadoc")
            ),
            None => "Omadoc".to_string(),
        };
        if title != self.window_title {
            window.set_window_title(&title);
            self.window_title = title;
        }

        let has_doc = self.has_document();
        if !has_doc && !self.covers_requested {
            self.request_covers(cx);
        }
        let show_toc = has_doc && self.toc_visible && !self.engine.table_of_contents().is_empty();
        let show_goto = has_doc && self.engine.page_count() > 1 && !self.focus_mode;
        let show_toc = show_toc && !self.focus_mode;
        let accent = self.theme.accent;

        let toast_serial = self.toast_serial;
        let toast_banner = self.toast.as_ref().map(|(msg, is_err, _)| {
            div()
                .absolute()
                .top(px(12.0))
                .left(px(0.0))
                .right(px(0.0))
                .flex()
                .justify_center()
                .child(
                    div()
                        .px(px(16.0))
                        .py(px(8.0))
                        .rounded(px(radius))
                        .bg(rgb(if *is_err { mix(pal.raised, pal.error, 0.18) } else { pal.raised }))
                        .border_1()
                        .border_color(rgb(if *is_err { pal.error } else { accent }))
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(pal.text))
                        .child(msg.clone())
                        .with_animation(("toast", toast_serial), fade_in(), |el, t| el.opacity(t)),
                )
        });

        let mut work_area = div()
            .id("work-area")
            .relative()
            .flex_1()
            .h_full()
            .bg(rgb(pal.base))
            .drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(rgb_alpha(accent, 0.12)));
        if has_doc {
            work_area = work_area.child(self.render_document_viewport(cx));
        } else {
            work_area = work_area.child(self.render_empty_state(cx));
        }
        if self.search_visible {
            work_area = work_area.child(self.render_search_hud(cx));
        }
        if show_goto {
            work_area = work_area.child(self.render_goto_hud(cx));
        }
        // How far through the document the reader is, as a hairline along the top.
        let total_pages = self.engine.page_count();
        if has_doc && total_pages > 1 {
            let progress = (self.current_page + 1) as f32 / total_pages as f32;
            work_area = work_area.child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .h(px(2.0))
                    .w(relative(progress))
                    .bg(rgb(accent)),
            );
        }
        if let Some(tb) = toast_banner {
            work_area = work_area.child(tb);
        }

        div()
            .id("omadoc-root")
            .track_focus(&self.root_focus)
            .size_full()
            .bg(rgb(pal.base))
            .flex()
            .flex_col()
            .on_key_down(cx.listener(|this, ev, window, cx| {
                this.handle_global_key(ev, window, cx);
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.dismiss_active_inputs(window);
                    this.keyboard_focus = None;
                    if this.menu_open {
                        this.menu_open = false;
                    }
                    cx.notify();
                }),
            )
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                if let Some(first) = paths.paths().first() {
                    this.open_file(first);
                    cx.notify();
                }
            }))
            .children((!self.focus_mode).then(|| self.render_header(cx)))
            .child(
                div()
                    .flex_1()
                    .w_full()
                    .flex()
                    .flex_row()
                    .overflow_hidden()
                    .when(show_toc, |d| d.child(self.render_toc_sidebar(cx)))
                    .child(work_area),
            )
            .when(self.menu_open, |d| d.child(self.render_more_menu(cx)))
            .when(self.help_visible, |d| d.child(self.render_help_modal(cx)))
    }
}

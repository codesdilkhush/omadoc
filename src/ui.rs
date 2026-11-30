use crate::app_state::{
    annotation_file_for, load_annotations, load_recent_files, new_highlight_annotation,
    parse_hex_color, save_annotations, save_recent_files, unrotated_to_rendered,
    HighlightAnnotation, ThemeState, Translator,
};
use crate::backend::{DocumentEngine, NormRect, RenderedPage};
use crate::ffi::safe_copy_file;
use futures::StreamExt;
use gpui::prelude::FluentBuilder;
use gpui::*;
use smallvec::smallvec;
use std::cell::Cell;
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
    rendered_key: Option<(usize, i32, i32, bool)>,
    rendered_image: Option<Arc<RenderImage>>,
    retired_images: Vec<Arc<RenderImage>>,

    // Toast notification
    toast: Option<(String, bool, Instant)>,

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
            _theme_task: theme_task,
        };

        if let Some(path) = initial_file {
            app.open_file(&path);
        }

        app
    }

    fn show_toast(&mut self, msg: impl Into<String>, is_error: bool) {
        self.toast = Some((msg.into(), is_error, Instant::now() + Duration::from_secs(4)));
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
    }

    fn clear_recents(&mut self) {
        self.recent_files.clear();
        save_recent_files(&self.recent_files);
    }

    fn go_to_page(&mut self, page: usize) {
        let total = self.engine.page_count();
        if total == 0 {
            return;
        }
        let clamped = page.min(total - 1);
        if clamped != self.current_page {
            self.current_page = clamped;
            self.cached_search_page = None;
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
        let key = (self.current_page, dpi, self.rotation, self.dark_mode);
        if self.rendered_key == Some(key) && self.rendered_image.is_some() {
            return;
        }

        if let Some(rendered) =
            self.engine
                .render_page(self.current_page, dpi as f64, self.dark_mode, self.rotation)
        {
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

    fn clear_page_annotations(&mut self) {
        let Some(doc_path) = self.engine.file_path().map(|p| p.to_path_buf()) else {
            return;
        };
        let prev = self.annotations.len();
        self.annotations.retain(|a| a.page != self.current_page);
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
                }
            }
            "q" => cx.quit(),
            "o" => self.open_portal(cx),
            "d" => self.toggle_dark_mode(),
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
                rgb(0x20232e)
            } else {
                rgba(0x00000000)
            })
            .border_1()
            .border_color(if active {
                rgb(accent)
            } else {
                rgba(0x00000000)
            })
            .opacity(if enabled { 1.0 } else { 0.35 })
            .when(enabled, |d| {
                d.cursor(CursorStyle::PointingHand)
                    .hover(|s| s.bg(rgb(0x20232e)))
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
                    .text_color(rgb(0xe5e7eb)),
            )
    }

    fn render_header(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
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

        let accent = self.theme.accent;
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
            .bg(rgb(0x191b24))
            .border_1()
            .border_color(rgb(0x272a38))
            .child(self.icon_btn(
                "btn-zoom-out",
                "icons/zoom-out.svg",
                13.0,
                false,
                true,
                |this, _, _| this.zoom_out(),
                cx,
            ))
            .child(
                div()
                    .id("zoom-box")
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_center()
                    .w(px(54.0))
                    .h(px(24.0))
                    .px(px(4.0))
                    .rounded(px(small_radius))
                    .bg(if zoom_focused {
                        rgb(0x181a24)
                    } else {
                        rgba(0x00000000)
                    })
                    .border_1()
                    .border_color(if zoom_focused {
                        rgb(accent)
                    } else {
                        rgb(0x222533)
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
                                rgb(0xffffff)
                            } else {
                                rgb(0xb0b5c4)
                            })
                            .child(zoom_display),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(if zoom_focused {
                                rgb(accent)
                            } else {
                                rgb(0x717789)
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
            ))
            .child(div().w(px(1.0)).h(px(16.0)).mx(px(4.0)).bg(rgb(0x272a38)))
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
            ))
            .child(self.icon_btn(
                "btn-rot-ccw",
                "icons/rotate-left.svg",
                14.0,
                false,
                true,
                |this, _, _| this.rotate_ccw(),
                cx,
            ))
            .child(self.icon_btn(
                "btn-rot-cw",
                "icons/rotate.svg",
                14.0,
                false,
                true,
                |this, _, _| this.rotate_cw(),
                cx,
            ))
            .child(div().w(px(1.0)).h(px(16.0)).mx(px(4.0)).bg(rgb(0x272a38)))
            .child(self.icon_btn(
                "btn-tool-pan",
                "icons/pointer.svg",
                13.0,
                self.active_tool == ActiveTool::Pan,
                true,
                |this, _, _| this.active_tool = ActiveTool::Pan,
                cx,
            ))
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
            ));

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
                            rgb(0xffffff)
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
            .bg(rgb(0x12131a))
            .border_b_1()
            .border_color(rgb(0x1e202a))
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
                    .max_w(px(320.0))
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
                        ))
                    })
                    .when(has_doc, |d| {
                        d.child(
                            svg()
                                .path("icons/document.svg")
                                .size(px(16.0))
                                .text_color(rgb(0xe5e7eb)),
                        )
                    })
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xf3f4f6))
                            .truncate()
                            .child(title_text),
                    ),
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
                        ))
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
                        ))
                    })
                    .child(self.icon_btn(
                        "btn-more",
                        "icons/dots-vertical.svg",
                        16.0,
                        self.menu_open,
                        true,
                        |this, _, _| this.menu_open = !this.menu_open,
                        cx,
                    )),
            )
    }

    fn render_more_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let has_doc = self.has_document();
        let has_page_annots = self.annotations.iter().any(|a| a.page == self.current_page);
        let has_any_annots = !self.annotations.is_empty();
        let accent = self.theme.accent;
        let radius = self.theme.radius;

        let menu_item = |id: &'static str,
                         label: String,
                         enabled: bool,
                         action: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            div()
                .id(id)
                .w_full()
                .h(px(32.0))
                .px(px(12.0))
                .flex()
                .items_center()
                .rounded(px(radius.min(4.0)))
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(if enabled {
                    rgb(0xe5e7eb)
                } else {
                    rgb(0x555b6e)
                })
                .border_1()
                .border_color(rgba(0x00000000))
                .when(enabled, |d| {
                    d.cursor(CursorStyle::PointingHand)
                        .hover(move |s| s.bg(rgb(0x20232e)).border_color(rgb(accent)).text_color(rgb(0xffffff)))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.menu_open = false;
                            action(this, window, cx);
                            cx.notify();
                        }))
                })
                .child(label)
        };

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
                    .bg(rgb(0x161823))
                    .border_1()
                    .border_color(rgb(0x2a2d3e))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(menu_item(
                        "mi-open",
                        self.tr.tr("Open Document (Ctrl+O)").to_string(),
                        true,
                        |this, _, cx| this.open_portal(cx),
                    ))
                    .child(menu_item(
                        "mi-save-copy",
                        self.tr.tr("Save a Copy… (Ctrl+S)").to_string(),
                        has_doc,
                        |this, _, cx| this.save_as_portal(cx),
                    ))
                    .child(div().w_full().h(px(1.0)).my(px(4.0)).bg(rgb(0x252838)))
                    .child(menu_item(
                        "mi-clear-page",
                        self.tr.tr("Clear Page Annotations").to_string(),
                        has_doc && has_page_annots,
                        |this, _, _| this.clear_page_annotations(),
                    ))
                    .child(menu_item(
                        "mi-clear-all",
                        self.tr.tr("Clear All Annotations").to_string(),
                        has_doc && has_any_annots,
                        |this, _, _| this.clear_all_annotations(),
                    ))
                    .child(div().w_full().h(px(1.0)).my(px(4.0)).bg(rgb(0x252838)))
                    .child(menu_item(
                        "mi-help",
                        self.tr.tr("Keyboard Shortcuts (?)").to_string(),
                        true,
                        |this, _, _| this.help_visible = !this.help_visible,
                    ))
                    .child(menu_item(
                        "mi-close",
                        self.tr.tr("Close Document").to_string(),
                        has_doc,
                        |this, _, _| this.close_document(),
                    ))
                    .child(menu_item(
                        "mi-quit",
                        self.tr.tr("Quit (Q)").to_string(),
                        true,
                        |_, _, cx| cx.quit(),
                    )),
            )
    }

    fn render_toc_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let small_radius = self.theme.small_radius();
        let toc = self.engine.table_of_contents();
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
            let is_current = target_page == Some(self.current_page);

            list = list.child(
                div()
                    .id(("toc-item", idx))
                    .w_full()
                    .h(px(32.0))
                    .pl(px(8.0 + indent))
                    .pr(px(8.0))
                    .rounded(px(small_radius))
                    .bg(if is_current {
                        rgb(0x1c1e29)
                    } else {
                        rgba(0x00000000)
                    })
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .cursor(CursorStyle::PointingHand)
                    .hover(|s| s.bg(rgb(0x1c1e29)))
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
                                rgb(0xffffff)
                            } else {
                                rgb(0xc4c8d4)
                            })
                            .truncate()
                            .child(entry.title.clone()),
                    ),
            );
        }

        div()
            .w(px(280.0))
            .h_full()
            .bg(rgb(0x111218))
            .border_r_1()
            .border_color(rgb(0x1c1e28))
            .flex()
            .flex_col()
            .child(
                div()
                    .w_full()
                    .h(px(40.0))
                    .px(px(14.0))
                    .bg(rgb(0x14151e))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(0x9ca3af))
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
                    )),
            )
            .child(list)
    }

    fn render_empty_state(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let radius = self.theme.radius;
        let small_radius = self.theme.small_radius();
        let accent = self.theme.accent;
        let accent_fg = self.theme.accent_foreground();

        let pill = |label: &str| {
            div()
                .px(px(10.0))
                .py(px(5.0))
                .rounded(px(small_radius))
                .bg(rgb(0x161822))
                .border_1()
                .border_color(rgb(0x232636))
                .text_xs()
                .text_color(rgb(0x9ca3af))
                .child(label.to_string())
        };

        let mut recents_card = div();
        if !self.recent_files.is_empty() {
            let mut list = div().flex().flex_col().gap(px(2.0));
            for (idx, path) in self.recent_files.iter().enumerate() {
                let name = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("file")
                    .to_string();
                let p_clone = path.clone();
                list = list.child(
                    div()
                        .id(("recent-item", idx))
                        .w_full()
                        .h(px(30.0))
                        .px(px(8.0))
                        .rounded(px(small_radius))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .cursor(CursorStyle::PointingHand)
                        .hover(|s| s.bg(rgb(0x1c1e29)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_file(&p_clone);
                            cx.notify();
                        }))
                        .child(
                            svg()
                                .path("icons/document.svg")
                                .size(px(13.0))
                                .text_color(rgb(0xe5e7eb)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .text_xs()
                                .text_color(rgb(0xd1d5db))
                                .truncate()
                                .child(name),
                        ),
                );
            }

            recents_card = div()
                .w_full()
                .p(px(10.0))
                .rounded(px(radius))
                .bg(rgb(0x12141c))
                .border_1()
                .border_color(rgb(0x1f222e))
                .flex()
                .flex_col()
                .gap(px(4.0))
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
                                .text_color(rgb(0x8b92a4))
                                .child(self.tr.tr("Recent Documents").to_string()),
                        )
                        .child(self.icon_btn(
                            "btn-clear-recents",
                            "icons/close.svg",
                            12.0,
                            false,
                            true,
                            |this, _, _| this.clear_recents(),
                            cx,
                        )),
                )
                .child(list);
        }

        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .w(px(520.0))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(20.0))
                    .child(
                        div()
                            .w_full()
                            .h(px(220.0))
                            .rounded(px(radius))
                            .bg(rgb(0x12141c))
                            .border_1()
                            .border_color(rgb(0x222533))
                            .flex()
                            .flex_col()
                            .items_center()
                            .justify_center()
                            .gap(px(14.0))
                            .child(
                                div()
                                    .w(px(56.0))
                                    .h(px(56.0))
                                    .rounded(px(small_radius))
                                    .bg(rgb(0x1c1e2a))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(
                                        svg()
                                            .path("icons/document.svg")
                                            .size(px(26.0))
                                            .text_color(rgb(0xe5e7eb)),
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
                                            .text_color(rgb(0xffffff))
                                            .child(
                                                self.tr.tr("Drop PDF, Manga or EPUB here").to_string(),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(0x717789))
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
                    .when(!self.recent_files.is_empty(), |d| d.child(recents_card))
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
            )
    }

    fn render_document_viewport(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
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
            .bg(rgb(if self.dark_mode { 0x12141a } else { 0xffffff }))
            .border_1()
            .border_color(rgb(if self.dark_mode { 0x2a2d3e } else { 0x30000000 }))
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
                    .object_fit(ObjectFit::Fill),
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
                        .absolute()
                        .top(px(-8.0))
                        .right(px(-8.0))
                        .w(px(18.0))
                        .h(px(18.0))
                        .rounded(px(9.0))
                        .bg(rgb(0x161823))
                        .border_1()
                        .border_color(rgb(0x3f4459))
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
                                .text_color(rgb(0xe5e7eb)),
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
            .bg(rgb(0x161823))
            .border_1()
            .border_color(rgb(0x2a2d3e))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                svg()
                    .path("icons/search.svg")
                    .size(px(15.0))
                    .text_color(rgb(0xe5e7eb)),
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
                                .text_color(rgb(0x61677c))
                                .child(self.tr.tr("Find in document...").to_string()),
                        )
                    })
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(0xffffff))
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
                            rgb(0x232636)
                        })
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if has_results {
                            rgb(accent_fg)
                        } else {
                            rgb(0x9ca3af)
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
            ))
            .child(self.icon_btn(
                "btn-search-next",
                "icons/arrow-down.svg",
                14.0,
                false,
                has_results,
                |this, _, _| this.next_search_result(),
                cx,
            ))
            .child(self.icon_btn(
                "btn-search-close",
                "icons/close.svg",
                14.0,
                false,
                true,
                |this, window, _| this.close_search(window),
                cx,
            ))
    }

    fn render_goto_hud(&self, cx: &mut Context<Self>) -> impl IntoElement {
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
                    .bg(rgba(0x181920ee))
                    .border_1()
                    .border_color(rgb(0x282a35))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .id("goto-minus")
                            .w(px(28.0))
                            .h(px(28.0))
                            .rounded(px(14.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .opacity(if can_prev { 1.0 } else { 0.35 })
                            .text_base()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(0xf3f4f6))
                            .when(can_prev, |d| {
                                d.cursor(CursorStyle::PointingHand)
                                    .hover(|s| s.bg(rgb(0x222533)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.prev_page();
                                        cx.notify();
                                    }))
                            })
                            .child("−"),
                    )
                    .child(
                        div()
                            .id("goto-input-box")
                            .min_w(px(46.0))
                            .h(px(26.0))
                            .px(px(6.0))
                            .rounded(px(small_radius))
                            .bg(if focused { rgb(0x12131b) } else { rgb(0x151721) })
                            .border_1()
                            .border_color(if focused { rgb(accent) } else { rgb(0x282b3b) })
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
                                    .text_color(rgb(0xffffff))
                                    .child(display_val),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(0x8b92a4))
                            .pr(px(2.0))
                            .child(format!("/ {total}")),
                    )
                    .child(
                        div()
                            .id("goto-plus")
                            .w(px(28.0))
                            .h(px(28.0))
                            .rounded(px(14.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .opacity(if can_next { 1.0 } else { 0.35 })
                            .text_base()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(0xf3f4f6))
                            .when(can_next, |d| {
                                d.cursor(CursorStyle::PointingHand)
                                    .hover(|s| s.bg(rgb(0x222533)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.next_page();
                                        cx.notify();
                                    }))
                            })
                            .child("+"),
                    ),
            )
    }

    fn render_help_modal(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let radius = self.theme.radius;
        let small_radius = self.theme.small_radius();
        let accent = self.theme.accent;
        let badge = |k: &str| {
            div()
                .px(px(6.0))
                .py(px(2.0))
                .rounded(px(small_radius))
                .bg(rgb(0x222534))
                .border_1()
                .border_color(rgb(0x32364a))
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(0xf3f4f6))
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
                        .text_color(rgb(0xd1d5db))
                        .child(desc.to_string()),
                )
        };

        div()
            .id("help-modal-backdrop")
            .absolute()
            .inset_0()
            .bg(rgba(0x090a10ee))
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
                    .bg(rgb(0x161823))
                    .border_1()
                    .border_color(rgb(0x2b2f40))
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
                                    .text_color(rgb(0xffffff))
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
                            )),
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
                                    .child(row(vec!["R", "Shift+R"], self.tr.tr("Rotate CW / CCW")))
                                    .child(row(vec!["D"], self.tr.tr("Night reading mode"))),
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
                                    .child(row(vec!["Esc", "Q"], self.tr.tr("Close / Quit"))),
                            ),
                    ),
            )
    }
}

impl Render for OmadocApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let radius = self.theme.radius;
        self.flush_retired_images(window);

        if let Some((_, _, deadline)) = &self.toast {
            if Instant::now() >= *deadline {
                self.toast = None;
            }
        }

        let has_doc = self.has_document();
        let show_toc = has_doc && self.toc_visible && !self.engine.table_of_contents().is_empty();
        let show_goto = has_doc && self.engine.page_count() > 1;
        let accent = self.theme.accent;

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
                        .bg(rgb(if *is_err { 0x2b161b } else { 0x161d24 }))
                        .border_1()
                        .border_color(rgb(if *is_err { 0xef4444 } else { accent }))
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(0xffffff))
                        .child(msg.clone()),
                )
        });

        let mut work_area = div().relative().flex_1().h_full().bg(rgb(0x0d0e12));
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
        if let Some(tb) = toast_banner {
            work_area = work_area.child(tb);
        }

        div()
            .id("omadoc-root")
            .track_focus(&self.root_focus)
            .size_full()
            .bg(rgb(0x0d0e12))
            .flex()
            .flex_col()
            .on_key_down(cx.listener(|this, ev, window, cx| {
                this.handle_global_key(ev, window, cx);
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.dismiss_active_inputs(window);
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
            .child(self.render_header(cx))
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

pub mod comic;
pub mod epub;
pub mod pdf;

use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NormRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Clone, Debug)]
pub struct RenderedPage {
    pub width: u32,
    pub height: u32,
    /// BGRA8 pixel buffer ready for `gpui::RenderImage`
    pub bgra: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TocEntry {
    pub title: String,
    pub depth: usize,
    pub page: Option<usize>,
}

pub trait DocumentBackend: Send {
    fn page_count(&self) -> usize;
    fn page_size(&self, index: usize) -> (f64, f64);
    fn render_page(
        &mut self,
        index: usize,
        dpi: f64,
        dark_mode: bool,
        rotation: i32,
    ) -> Option<RenderedPage>;
    fn title(&self) -> &str;
    fn author(&self) -> &str;
    fn table_of_contents(&self) -> &[TocEntry];
    fn search(&mut self, query: &str) -> Vec<usize>;
    fn search_highlights(&mut self, index: usize, query: &str) -> Vec<NormRect>;
    fn save_copy(&mut self, target_path: &Path) -> anyhow::Result<()>;
}

pub struct DocumentEngine {
    file_path: Option<PathBuf>,
    backend: Option<Box<dyn DocumentBackend>>,
}

impl DocumentEngine {
    pub fn new() -> Self {
        Self {
            file_path: None,
            backend: None,
        }
    }

    pub fn load(&mut self, path: &Path) -> bool {
        if !path.is_file() {
            return false;
        }

        self.close();

        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();

        let mut tried_comic = false;
        let mut tried_epub = false;
        let mut tried_pdf = false;

        let mut loaded: Option<Box<dyn DocumentBackend>> = None;

        if matches!(ext.as_str(), "cbz" | "cbr" | "cbt" | "cb7") {
            tried_comic = true;
            if let Some(b) = comic::ComicBackend::open(path) {
                loaded = Some(Box::new(b));
            }
        } else if ext == "epub" {
            tried_epub = true;
            if let Some(b) = epub::EpubBackend::open(path) {
                loaded = Some(Box::new(b));
            }
        } else if ext == "pdf" {
            tried_pdf = true;
            if let Some(b) = pdf::PdfBackend::open(path) {
                loaded = Some(Box::new(b));
            }
        }

        // Autodetect fallback for extensionless or misnamed files
        if loaded.is_none() && !tried_pdf {
            if let Some(b) = pdf::PdfBackend::open(path) {
                loaded = Some(Box::new(b));
            }
        }
        if loaded.is_none() && !tried_epub {
            if let Some(b) = epub::EpubBackend::open(path) {
                loaded = Some(Box::new(b));
            }
        }
        if loaded.is_none() && !tried_comic {
            if let Some(b) = comic::ComicBackend::open(path) {
                loaded = Some(Box::new(b));
            }
        }

        if let Some(b) = loaded {
            self.backend = Some(b);
            self.file_path = Some(path.to_path_buf());
            true
        } else {
            false
        }
    }

    pub fn close(&mut self) {
        self.backend = None;
        self.file_path = None;
    }

    pub fn is_loaded(&self) -> bool {
        self.backend
            .as_ref()
            .is_some_and(|b| b.page_count() > 0)
    }

    pub fn file_path(&self) -> Option<&Path> {
        self.file_path.as_deref()
    }

    pub fn page_count(&self) -> usize {
        self.backend.as_ref().map_or(0, |b| b.page_count())
    }

    pub fn page_size(&self, index: usize) -> (f64, f64) {
        self.backend
            .as_ref()
            .map_or((0.0, 0.0), |b| b.page_size(index))
    }

    pub fn render_page(
        &mut self,
        index: usize,
        dpi: f64,
        dark_mode: bool,
        rotation: i32,
    ) -> Option<RenderedPage> {
        self.backend
            .as_mut()?
            .render_page(index, dpi, dark_mode, rotation)
    }

    pub fn title(&self) -> &str {
        self.backend.as_ref().map_or("", |b| b.title())
    }

    pub fn author(&self) -> &str {
        self.backend.as_ref().map_or("", |b| b.author())
    }

    pub fn table_of_contents(&self) -> &[TocEntry] {
        self.backend
            .as_ref()
            .map_or(&[], |b| b.table_of_contents())
    }

    pub fn search(&mut self, query: &str) -> Vec<usize> {
        self.backend
            .as_mut()
            .map_or_else(Vec::new, |b| b.search(query))
    }

    pub fn search_highlights(&mut self, index: usize, query: &str) -> Vec<NormRect> {
        self.backend
            .as_mut()
            .map_or_else(Vec::new, |b| b.search_highlights(index, query))
    }

    pub fn save_copy(&mut self, target_path: &Path) -> anyhow::Result<()> {
        match self.backend.as_mut() {
            Some(b) => b.save_copy(target_path),
            None => anyhow::bail!("No document loaded"),
        }
    }
}

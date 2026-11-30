use crate::backend::{DocumentBackend, NormRect, RenderedPage, TocEntry};
use crate::ffi::{
    archive_entry_filetype, archive_entry_pathname, archive_read_data_skip,
    archive_read_next_header, invert_bgra_rgb, read_archive_entry_bytes, rgba_to_bgra, rotate_bgra,
    safe_copy_file, ArchiveGuard, AE_IFDIR, ARCHIVE_OK,
};
use image::imageops::FilterType;
use std::cmp::Ordering;
use std::ffi::CStr;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::ptr;

struct ComicPageMeta {
    raw_archive_name: String,
    clean_name: String,
    width: u32,
    height: u32,
    /// Cached compressed image bytes only when total archive is small; otherwise streamed on demand.
    compressed: Option<Vec<u8>>,
}

pub struct ComicBackend {
    file_path: PathBuf,
    title: String,
    author: String,
    pages: Vec<ComicPageMeta>,
    toc: Vec<TocEntry>,
}

const MAX_IN_MEMORY_COMPRESSED_BYTES: usize = 24 * 1024 * 1024;

fn clean_archive_name(raw: &str) -> String {
    let mut s = raw.replace('\\', "/");
    while let Some(rest) = s.strip_prefix("./") {
        s = rest.to_string();
    }
    while let Some(rest) = s.strip_prefix('/') {
        s = rest.to_string();
    }
    s
}

fn is_comic_image(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".jpg")
        || lower.ends_with(".jpeg")
        || lower.ends_with(".png")
        || lower.ends_with(".webp")
        || lower.ends_with(".gif")
        || lower.ends_with(".bmp")
}

/// Natural numerical comparison ("page_2.png" < "page_10.png")
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let mut ia = a.chars().peekable();
    let mut ib = b.chars().peekable();

    loop {
        match (ia.peek().copied(), ib.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(ca), Some(cb)) if ca.is_ascii_digit() && cb.is_ascii_digit() => {
                let mut na = String::new();
                while let Some(&c) = ia.peek() {
                    if c.is_ascii_digit() {
                        na.push(c);
                        ia.next();
                    } else {
                        break;
                    }
                }
                let mut nb = String::new();
                while let Some(&c) = ib.peek() {
                    if c.is_ascii_digit() {
                        nb.push(c);
                        ib.next();
                    } else {
                        break;
                    }
                }
                let va: u64 = na.parse().unwrap_or(0);
                let vb: u64 = nb.parse().unwrap_or(0);
                match va.cmp(&vb) {
                    Ordering::Equal => match na.len().cmp(&nb.len()) {
                        Ordering::Equal => {}
                        ord => return ord,
                    },
                    ord => return ord,
                }
            }
            (Some(ca), Some(cb)) => {
                let la = ca.to_ascii_lowercase();
                let lb = cb.to_ascii_lowercase();
                ia.next();
                ib.next();
                if la != lb {
                    return la.cmp(&lb);
                }
            }
        }
    }
}

impl ComicBackend {
    pub fn open(path: &Path) -> Option<Self> {
        let archive = ArchiveGuard::open(path)?;
        let a = archive.as_ptr();

        let mut pages = Vec::new();
        let mut title = String::new();
        let mut author = String::new();
        let mut total_bytes: usize = 0;

        unsafe {
            let mut entry = ptr::null_mut();
            while archive_read_next_header(a, &mut entry) == ARCHIVE_OK {
                let raw_ptr = archive_entry_pathname(entry);
                if raw_ptr.is_null() {
                    archive_read_data_skip(a);
                    continue;
                }
                let raw_name = CStr::from_ptr(raw_ptr).to_string_lossy().into_owned();
                let clean = clean_archive_name(&raw_name);
                let base_name = clean.rsplit('/').next().unwrap_or(&clean);

                if archive_entry_filetype(entry) == AE_IFDIR
                    || clean.is_empty()
                    || clean == "."
                    || clean.ends_with('/')
                    || clean.contains("__MACOSX")
                    || base_name.starts_with('.')
                {
                    archive_read_data_skip(a);
                    continue;
                }

                if base_name.eq_ignore_ascii_case("ComicInfo.xml") {
                    if let Some(xml_bytes) = read_archive_entry_bytes(a, entry, 16 * 1024 * 1024) {
                        if let Ok(xml_str) = std::str::from_utf8(&xml_bytes) {
                            if let Ok(doc) = roxmltree::Document::parse(xml_str) {
                                for node in doc.descendants() {
                                    if node.is_element() {
                                        if node.tag_name().name() == "Title" && title.is_empty() {
                                            if let Some(t) = node.text() {
                                                title = t.trim().to_string();
                                            }
                                        } else if node.tag_name().name() == "Writer"
                                            && author.is_empty()
                                        {
                                            if let Some(w) = node.text() {
                                                author = w.trim().to_string();
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    continue;
                }

                if is_comic_image(&clean) {
                    if let Some(bytes) = read_archive_entry_bytes(a, entry, 64 * 1024 * 1024) {
                        if !bytes.is_empty() {
                            let (w, h) = image::ImageReader::new(Cursor::new(&bytes))
                                .with_guessed_format()
                                .ok()
                                .and_then(|r| r.into_dimensions().ok())
                                .unwrap_or((830, 1170));
                            total_bytes = total_bytes.saturating_add(bytes.len());
                            let keep = if total_bytes <= MAX_IN_MEMORY_COMPRESSED_BYTES {
                                Some(bytes)
                            } else {
                                None
                            };
                            pages.push(ComicPageMeta {
                                raw_archive_name: raw_name,
                                clean_name: clean,
                                width: w.max(1),
                                height: h.max(1),
                                compressed: keep,
                            });
                        }
                    }
                } else {
                    archive_read_data_skip(a);
                }
            }
        }

        if pages.is_empty() {
            return None;
        }

        // If archive exceeded memory cap mid-way, drop any partial cached buffers to keep RAM tiny
        if total_bytes > MAX_IN_MEMORY_COMPRESSED_BYTES {
            for p in &mut pages {
                p.compressed = None;
            }
        }

        pages.sort_by(|x, y| natural_cmp(&x.clean_name, &y.clean_name));

        let mut toc = Vec::new();
        let mut last_dir = String::new();
        for (idx, p) in pages.iter().enumerate() {
            if let Some((dir, _)) = p.clean_name.rsplit_once('/') {
                if !dir.is_empty() && dir != "." && dir != last_dir {
                    last_dir = dir.to_string();
                    toc.push(TocEntry {
                        title: dir.to_string(),
                        depth: 0,
                        page: Some(idx),
                    });
                }
            }
        }

        if title.is_empty() {
            title = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Comic")
                .to_string();
        }

        Some(Self {
            file_path: path.to_path_buf(),
            title,
            author,
            pages,
            toc,
        })
    }

    fn load_page_bytes(&self, index: usize) -> Option<Vec<u8>> {
        let meta = self.pages.get(index)?;
        if let Some(ref bytes) = meta.compressed {
            return Some(bytes.clone());
        }
        let archive = ArchiveGuard::open(&self.file_path)?;
        let a = archive.as_ptr();
        unsafe {
            let mut entry = ptr::null_mut();
            while archive_read_next_header(a, &mut entry) == ARCHIVE_OK {
                let raw_ptr = archive_entry_pathname(entry);
                if raw_ptr.is_null() {
                    archive_read_data_skip(a);
                    continue;
                }
                let raw_name = CStr::from_ptr(raw_ptr).to_string_lossy();
                if raw_name == meta.raw_archive_name {
                    return read_archive_entry_bytes(a, entry, 64 * 1024 * 1024);
                }
                archive_read_data_skip(a);
            }
        }
        None
    }
}

impl DocumentBackend for ComicBackend {
    fn page_count(&self) -> usize {
        self.pages.len()
    }

    fn page_size(&self, index: usize) -> (f64, f64) {
        match self.pages.get(index) {
            Some(p) => (p.width as f64 * (72.0 / 140.0), p.height as f64 * (72.0 / 140.0)),
            None => (0.0, 0.0),
        }
    }

    fn render_page(
        &mut self,
        index: usize,
        dpi: f64,
        dark_mode: bool,
        rotation: i32,
    ) -> Option<RenderedPage> {
        let (pw, ph) = self.page_size(index);
        if pw <= 0.0 || ph <= 0.0 {
            return None;
        }
        let bytes = self.load_page_bytes(index)?;
        let mut dyn_img = image::ImageReader::new(Cursor::new(&bytes))
            .with_guessed_format()
            .ok()?
            .decode()
            .ok()?;

        if dpi > 10.0 {
            let target_w = ((pw * (dpi / 72.0)).round() as u32).max(1);
            let target_h = ((ph * (dpi / 72.0)).round() as u32).max(1);
            if dyn_img.width().abs_diff(target_w) > 10 {
                dyn_img = dyn_img.resize(target_w, target_h, FilterType::Triangle);
            }
        }

        let rgba = dyn_img.to_rgba8();
        let (w, h) = (rgba.width(), rgba.height());
        let mut buf = rgba.into_raw();
        rgba_to_bgra(&mut buf);
        if dark_mode {
            invert_bgra_rgb(&mut buf);
        }
        let (final_bgra, final_w, final_h) = rotate_bgra(&buf, w, h, rotation);

        Some(RenderedPage {
            width: final_w,
            height: final_h,
            bgra: final_bgra,
        })
    }

    fn title(&self) -> &str {
        &self.title
    }

    fn author(&self) -> &str {
        &self.author
    }

    fn table_of_contents(&self) -> &[TocEntry] {
        &self.toc
    }

    fn search(&mut self, query: &str) -> Vec<usize> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        let needle = trimmed.to_lowercase();
        self.pages
            .iter()
            .enumerate()
            .filter(|(_, p)| p.clean_name.to_lowercase().contains(&needle))
            .map(|(i, _)| i)
            .collect()
    }

    fn search_highlights(&mut self, _index: usize, _query: &str) -> Vec<NormRect> {
        Vec::new()
    }

    fn save_copy(&mut self, target_path: &Path) -> anyhow::Result<()> {
        safe_copy_file(&self.file_path, target_path)
    }
}

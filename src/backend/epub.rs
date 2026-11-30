use crate::backend::{DocumentBackend, NormRect, RenderedPage, TocEntry};
use crate::ffi::{
    archive_entry_filetype, archive_entry_pathname, archive_read_data_skip,
    archive_read_next_header, cairo_clip, cairo_create, cairo_destroy, cairo_image_surface_create,
    cairo_image_surface_create_for_data, cairo_image_surface_get_data,
    cairo_image_surface_get_stride, cairo_move_to, cairo_paint, cairo_rectangle, cairo_restore,
    cairo_save, cairo_scale, cairo_set_source_rgb, cairo_set_source_surface, cairo_surface_destroy,
    cairo_surface_flush, cairo_translate, g_object_unref, invert_bgra_rgb, pango_cairo_create_layout,
    pango_cairo_show_layout_line, pango_font_description_free, pango_font_description_from_string,
    pango_layout_get_iter, pango_layout_get_text, pango_layout_index_to_pos,
    pango_layout_iter_free, pango_layout_iter_get_baseline, pango_layout_iter_get_line_readonly,
    pango_layout_iter_get_line_yrange, pango_layout_iter_next_line, pango_layout_line_get_extents,
    pango_layout_set_font_description, pango_layout_set_markup, pango_layout_set_spacing,
    pango_layout_set_width, read_archive_entry_bytes, rgba_to_bgra, rotate_bgra, safe_copy_file,
    ArchiveGuard, PangoRectangle, AE_IFDIR, ARCHIVE_OK, CAIRO_FORMAT_ARGB32, PANGO_SCALE,
};
use image::imageops::FilterType;
use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString};
use std::io::Cursor;
use std::os::raw::c_void;
use std::path::{Path, PathBuf};
use std::ptr;

const EPUB_LOGICAL_W: f64 = 595.0;
const EPUB_LOGICAL_H: f64 = 842.0;
const EPUB_MARGIN_X: f64 = 36.0;
const EPUB_MARGIN_Y: f64 = 32.0;
const EPUB_CONTENT_W: f64 = EPUB_LOGICAL_W - EPUB_MARGIN_X * 2.0;
const EPUB_CONTENT_H: f64 = EPUB_LOGICAL_H - EPUB_MARGIN_Y * 2.0;

#[derive(Clone, Debug)]
struct ChapterData {
    markup: String,
    plain_text: String,
    /// Inline image archive keys referenced in this chapter
    inline_images: Vec<String>,
}

#[derive(Clone, Debug)]
struct EpubPageInfo {
    chapter_idx: usize,
    /// Byte range inside `chapter.plain_text` / Pango layout for this page's lines
    byte_start: usize,
    byte_end: usize,
    /// Pango y0 (in logical points) at the start of `byte_start` line so `render_page` translates cleanly
    y_offset_pt: f64,
    y_end_pt: f64,
    manga_image_key: Option<String>,
    size: (f64, f64),
}

struct RawTocItem {
    title: String,
    depth: usize,
    target_path: String,
    fragment: String,
}

pub struct EpubBackend {
    file_path: PathBuf,
    title: String,
    author: String,
    chapters: Vec<ChapterData>,
    pages: Vec<EpubPageInfo>,
    toc: Vec<TocEntry>,
    /// Only compressed asset bytes needed for rendering images; text chapters live in `chapters`.
    image_files: HashMap<String, Vec<u8>>,
}

fn normalize_path(path: &str) -> String {
    let mut parts = Vec::new();
    let p = path.replace('\\', "/");
    for seg in p.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            parts.pop();
        } else {
            parts.push(seg);
        }
    }
    parts.join("/")
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            ) {
                out.push(((h << 4) | l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn resolve_path(base_dir: &str, raw_rel: &str) -> String {
    let decoded = percent_decode(raw_rel.trim());
    if decoded.starts_with('/') || base_dir.is_empty() {
        normalize_path(&decoded)
    } else {
        normalize_path(&format!("{base_dir}/{decoded}"))
    }
}

fn parent_dir(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(d, _)| d)
}

fn lookup_key<'a>(files: &'a HashMap<String, Vec<u8>>, candidate: &str) -> Option<&'a str> {
    if let Some((k, _)) = files.get_key_value(candidate) {
        return Some(k.as_str());
    }
    let decoded = normalize_path(&percent_decode(candidate));
    if let Some((k, _)) = files.get_key_value(&decoded) {
        return Some(k.as_str());
    }
    for k in files.keys() {
        if k.eq_ignore_ascii_case(&decoded) {
            return Some(k.as_str());
        }
    }
    None
}

fn is_image_ext(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".jpg")
        || lower.ends_with(".jpeg")
        || lower.ends_with(".png")
        || lower.ends_with(".webp")
        || lower.ends_with(".gif")
        || lower.ends_with(".bmp")
}

fn escape_pango_markup(s: &str, out: &mut String) {
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
}

fn decode_xml_entities_and_strip_tags(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_tag = false;
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '<' {
            in_tag = true;
            continue;
        }
        if c == '>' {
            in_tag = false;
            out.push(' ');
            continue;
        }
        if in_tag {
            continue;
        }
        if c == '&' {
            let mut ent = String::new();
            let mut found_semi = false;
            while let Some(&nc) = chars.peek() {
                if nc == ';' {
                    chars.next();
                    found_semi = true;
                    break;
                }
                if !nc.is_ascii_alphanumeric() && nc != '#' {
                    break;
                }
                ent.push(nc);
                chars.next();
                if ent.len() > 12 {
                    break;
                }
            }
            if found_semi {
                match ent.as_str() {
                    "amp" => out.push('&'),
                    "lt" => out.push('<'),
                    "gt" => out.push('>'),
                    "quot" => out.push('"'),
                    "apos" => out.push('\''),
                    "nbsp" => out.push(' '),
                    "mdash" => out.push('—'),
                    "ndash" => out.push('–'),
                    "lsquo" => out.push('‘'),
                    "rsquo" => out.push('’'),
                    "ldquo" => out.push('“'),
                    "rdquo" => out.push('”'),
                    "hellip" => out.push('…'),
                    _ => {
                        if let Some(hex) = ent.strip_prefix("#x").or_else(|| ent.strip_prefix("#X")) {
                            if let Ok(code) = u32::from_str_radix(hex, 16) {
                                if let Some(ch) = char::from_u32(code) {
                                    out.push(ch);
                                    continue;
                                }
                            }
                        } else if let Some(dec) = ent.strip_prefix('#') {
                            if let Ok(code) = dec.parse::<u32>() {
                                if let Some(ch) = char::from_u32(code) {
                                    out.push(ch);
                                    continue;
                                }
                            }
                        }
                        out.push('&');
                        out.push_str(&ent);
                        out.push(';');
                    }
                }
            } else {
                out.push('&');
                out.push_str(&ent);
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Convert XHTML chapter into styled Pango markup + exact plain text + anchor byte offsets.
fn xhtml_to_pango(
    html: &str,
    chapter_dir: &str,
    files: &HashMap<String, Vec<u8>>,
) -> (String, String, HashMap<String, usize>, Vec<String>) {
    let mut markup = String::with_capacity(html.len() / 2);
    let mut plain = String::with_capacity(html.len() / 2);
    let mut anchors = HashMap::new();
    let mut imgs = Vec::new();

    // Parse with roxmltree when valid XML; fallback to tag-stripper if malformed HTML5
    if let Ok(doc) = roxmltree::Document::parse(html) {
        let mut ctx = XhtmlWalk {
            chapter_dir,
            files,
            markup: &mut markup,
            plain: &mut plain,
            anchors: &mut anchors,
            imgs: &mut imgs,
            skip_depth: 0,
            last_was_space: true,
            pending_newlines: 0,
        };
        let body = doc
            .descendants()
            .find(|n| n.is_element() && n.tag_name().name().eq_ignore_ascii_case("body"))
            .unwrap_or_else(|| doc.root());
        ctx.walk(body);
        while markup.ends_with('\n') && plain.ends_with('\n') {
            markup.pop();
            plain.pop();
        }
        return (markup, plain, anchors, imgs);
    }

    // Fallback plain extraction
    let stripped = decode_xml_entities_and_strip_tags(html);
    let cleaned: String = stripped
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    escape_pango_markup(&cleaned, &mut markup);
    (markup, cleaned, anchors, imgs)
}

struct XhtmlWalk<'a> {
    chapter_dir: &'a str,
    files: &'a HashMap<String, Vec<u8>>,
    markup: &'a mut String,
    plain: &'a mut String,
    anchors: &'a mut HashMap<String, usize>,
    imgs: &'a mut Vec<String>,
    skip_depth: usize,
    last_was_space: bool,
    pending_newlines: usize,
}

impl<'a> XhtmlWalk<'a> {
    fn flush_newlines(&mut self) {
        if self.pending_newlines > 0 && !self.plain.is_empty() {
            let count = self.pending_newlines.min(2);
            for _ in 0..count {
                self.markup.push('\n');
                self.plain.push('\n');
            }
            self.last_was_space = true;
        }
        self.pending_newlines = 0;
    }

    fn push_text(&mut self, text: &str, preserve_ws: bool) {
        if self.skip_depth > 0 {
            return;
        }
        if preserve_ws {
            self.flush_newlines();
            escape_pango_markup(text, self.markup);
            self.plain.push_str(text);
            self.last_was_space = text.ends_with(char::is_whitespace);
            return;
        }

        for ch in text.chars() {
            if ch.is_whitespace() {
                if !self.last_was_space && !self.plain.is_empty() && self.pending_newlines == 0 {
                    self.markup.push(' ');
                    self.plain.push(' ');
                    self.last_was_space = true;
                }
            } else {
                self.flush_newlines();
                match ch {
                    '&' => self.markup.push_str("&amp;"),
                    '<' => self.markup.push_str("&lt;"),
                    '>' => self.markup.push_str("&gt;"),
                    _ => self.markup.push(ch),
                }
                self.plain.push(ch);
                self.last_was_space = false;
            }
        }
    }

    fn walk(&mut self, node: roxmltree::Node<'_, '_>) {
        if node.is_text() {
            if let Some(t) = node.text() {
                self.push_text(t, false);
            }
            return;
        }
        if !node.is_element() {
            for c in node.children() {
                self.walk(c);
            }
            return;
        }

        let tag = node.tag_name().name().to_ascii_lowercase();
        if matches!(tag.as_str(), "head" | "style" | "script" | "title") {
            return;
        }

        if let Some(id) = node.attribute("id").or_else(|| node.attribute("name")) {
            let offset = self.plain.len();
            self.anchors.entry(id.to_string()).or_insert(offset);
        }

        if tag == "img" || tag == "image" {
            if let Some(src) = node
                .attribute("src")
                .or_else(|| node.attribute(("http://www.w3.org/1999/xlink", "href")))
                .or_else(|| node.attribute("href"))
            {
                let cand = resolve_path(self.chapter_dir, src);
                if let Some(key) = lookup_key(self.files, &cand) {
                    if is_image_ext(key) {
                        self.imgs.push(key.to_string());
                    }
                }
            }
            return;
        }

        if tag == "br" {
            self.pending_newlines = self.pending_newlines.max(1);
            return;
        }

        let is_block = matches!(
            tag.as_str(),
            "p" | "div" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "li" | "blockquote" | "pre"
                | "section" | "article" | "header" | "footer" | "tr"
        );
        if is_block && !self.plain.is_empty() {
            self.pending_newlines = self.pending_newlines.max(if tag.starts_with('h') || tag == "p" {
                2
            } else {
                1
            });
        }

        let (open_tag, close_tag) = match tag.as_str() {
            "h1" => ("<span size=\"x-large\" weight=\"bold\">", "</span>"),
            "h2" => ("<span size=\"large\" weight=\"bold\">", "</span>"),
            "h3" | "h4" | "h5" | "h6" => ("<span weight=\"bold\">", "</span>"),
            "b" | "strong" => ("<b>", "</b>"),
            "i" | "em" | "cite" => ("<i>", "</i>"),
            "code" | "tt" | "kbd" => ("<tt>", "</tt>"),
            "u" => ("<u>", "</u>"),
            "s" | "del" => ("<s>", "</s>"),
            "li" => {
                self.flush_newlines();
                self.markup.push_str("• ");
                self.plain.push_str("• ");
                self.last_was_space = true;
                ("", "")
            }
            _ => ("", ""),
        };

        if !open_tag.is_empty() {
            self.flush_newlines();
            self.markup.push_str(open_tag);
        }

        for child in node.children() {
            self.walk(child);
        }

        if !close_tag.is_empty() {
            self.markup.push_str(close_tag);
        }

        if is_block && !self.plain.is_empty() {
            self.pending_newlines = self.pending_newlines.max(if tag.starts_with('h') || tag == "p" {
                2
            } else {
                1
            });
        }
    }
}

fn split_href_fragment(base_dir: &str, raw: &str) -> (String, String) {
    let trimmed = raw.trim();
    if let Some((path_part, frag)) = trimmed.split_once('#') {
        (resolve_path(base_dir, path_part), percent_decode(frag))
    } else {
        (resolve_path(base_dir, trimmed), String::new())
    }
}

fn parse_epub3_nav_toc(nav_bytes: &[u8], nav_dir: &str) -> Vec<RawTocItem> {
    let Ok(xml_str) = std::str::from_utf8(nav_bytes) else {
        return Vec::new();
    };
    let Ok(doc) = roxmltree::Document::parse(xml_str) else {
        return Vec::new();
    };

    let nav_node = doc
        .descendants()
        .find(|n| {
            n.is_element()
                && n.tag_name().name().eq_ignore_ascii_case("nav")
                && n.attributes().any(|a| {
                    (a.name() == "type" || a.name().ends_with(":type"))
                        && a.value()
                            .split_whitespace()
                            .any(|t| t.eq_ignore_ascii_case("toc"))
                })
        })
        .or_else(|| {
            doc.descendants()
                .find(|n| n.is_element() && n.tag_name().name().eq_ignore_ascii_case("nav"))
        });

    let Some(nav) = nav_node else {
        return Vec::new();
    };

    let mut items = Vec::new();
    fn walk_ol(node: roxmltree::Node<'_, '_>, depth: usize, nav_dir: &str, out: &mut Vec<RawTocItem>) {
        for child in node.children() {
            if !child.is_element() {
                continue;
            }
            let tag = child.tag_name().name().to_ascii_lowercase();
            if tag == "ol" {
                walk_ol(child, depth + 1, nav_dir, out);
            } else if tag == "li" {
                // First <a> inside <li>
                if let Some(a_node) = child
                    .children()
                    .find(|c| c.is_element() && c.tag_name().name().eq_ignore_ascii_case("a"))
                {
                    if let Some(href) = a_node.attribute("href") {
                        let label: String = a_node
                            .descendants()
                            .filter_map(|d| d.text())
                            .collect::<Vec<_>>()
                            .join(" ");
                        let title = label.split_whitespace().collect::<Vec<_>>().join(" ");
                        if !title.is_empty() {
                            let (target_path, fragment) = split_href_fragment(nav_dir, href);
                            out.push(RawTocItem {
                                title,
                                depth,
                                target_path,
                                fragment,
                            });
                        }
                    }
                }
                for sub in child.children() {
                    if sub.is_element() && sub.tag_name().name().eq_ignore_ascii_case("ol") {
                        walk_ol(sub, depth + 1, nav_dir, out);
                    }
                }
            } else {
                walk_ol(child, depth, nav_dir, out);
            }
        }
    }
    walk_ol(nav, 0, nav_dir, &mut items);
    items
}

fn parse_ncx_toc(ncx_bytes: &[u8], ncx_dir: &str) -> Vec<RawTocItem> {
    let Ok(xml_str) = std::str::from_utf8(ncx_bytes) else {
        return Vec::new();
    };
    let Ok(doc) = roxmltree::Document::parse(xml_str) else {
        return Vec::new();
    };

    let Some(nav_map) = doc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "navMap")
    else {
        return Vec::new();
    };

    let mut items = Vec::new();
    fn walk_np(node: roxmltree::Node<'_, '_>, depth: usize, ncx_dir: &str, out: &mut Vec<RawTocItem>) {
        for child in node.children() {
            if !child.is_element() || child.tag_name().name() != "navPoint" {
                continue;
            }
            let title = child
                .children()
                .find(|c| c.is_element() && c.tag_name().name() == "navLabel")
                .and_then(|nl| {
                    nl.children()
                        .find(|t| t.is_element() && t.tag_name().name() == "text")
                })
                .and_then(|t| t.text())
                .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
                .unwrap_or_default();

            let src = child
                .children()
                .find(|c| c.is_element() && c.tag_name().name() == "content")
                .and_then(|c| c.attribute("src"))
                .unwrap_or("");

            if !title.is_empty() && !src.is_empty() {
                let (target_path, fragment) = split_href_fragment(ncx_dir, src);
                out.push(RawTocItem {
                    title,
                    depth,
                    target_path,
                    fragment,
                });
            }
            walk_np(child, depth + 1, ncx_dir, out);
        }
    }
    walk_np(nav_map, 0, ncx_dir, &mut items);
    items
}

/// Reads every file in the archive at `path` for which `keep` returns true,
/// keyed by its normalized path.
fn read_archive_files(path: &Path, keep: impl Fn(&str) -> bool) -> Option<HashMap<String, Vec<u8>>> {
    let archive = ArchiveGuard::open(path)?;
    let a = archive.as_ptr();

    let mut files: HashMap<String, Vec<u8>> = HashMap::new();
    unsafe {
        let mut entry = ptr::null_mut();
        while archive_read_next_header(a, &mut entry) == ARCHIVE_OK {
            let raw_ptr = archive_entry_pathname(entry);
            if raw_ptr.is_null() {
                archive_read_data_skip(a);
                continue;
            }
            let raw_str = CStr::from_ptr(raw_ptr).to_string_lossy().into_owned();
            if archive_entry_filetype(entry) == AE_IFDIR
                || raw_str.ends_with('/')
                || raw_str.contains("__MACOSX")
            {
                archive_read_data_skip(a);
                continue;
            }
            let norm = normalize_path(&raw_str);
            if norm.is_empty() || !keep(&norm) {
                archive_read_data_skip(a);
                continue;
            }
            if let Some(data) = read_archive_entry_bytes(a, entry, 64 * 1024 * 1024) {
                files.insert(norm, data);
            }
        }
    }
    Some(files)
}

/// The package (`.opf`) file named by `META-INF/container.xml`, or else the
/// first `.opf` in the archive.
fn locate_opf(files: &HashMap<String, Vec<u8>>) -> Option<String> {
    let mut opf_rel = String::new();
    if let Some(ck) = lookup_key(&files, "META-INF/container.xml") {
        if let Ok(xml) = std::str::from_utf8(&files[ck]) {
            if let Ok(doc) = roxmltree::Document::parse(xml) {
                if let Some(rf) = doc
                    .descendants()
                    .find(|n| n.is_element() && n.tag_name().name() == "rootfile")
                {
                    if let Some(fp) = rf.attribute("full-path") {
                        opf_rel = fp.to_string();
                    }
                }
            }
        }
    }

    if !opf_rel.is_empty() {
        lookup_key(&files, &resolve_path("", &opf_rel)).map(|s| s.to_string())
    } else {
        files
            .keys()
            .find(|k| k.to_ascii_lowercase().ends_with(".opf"))
            .cloned()
    }
}

/// The cover image an EPUB declares, decoded and scaled to fit within
/// `max_w` × `max_h`. Only the container, the package file, and the image
/// are read, and no text is laid out, so this is cheap and safe to run on a
/// background thread beside an open document.
pub fn cover_image(path: &Path, max_w: u32, max_h: u32) -> Option<RenderedPage> {
    let meta = read_archive_files(path, |name| {
        let lower = name.to_ascii_lowercase();
        lower == "meta-inf/container.xml" || lower.ends_with(".opf")
    })?;
    let opf_key = locate_opf(&meta)?;
    let opf_dir = parent_dir(&opf_key).to_string();
    let opf_str = std::str::from_utf8(meta.get(&opf_key)?).ok()?;
    let opf = roxmltree::Document::parse(opf_str).ok()?;
    let wanted = resolve_path(&opf_dir, &find_cover_href(&opf)?).to_ascii_lowercase();

    let files = read_archive_files(path, |name| name.to_ascii_lowercase() == wanted)?;
    let bytes = files.values().next()?;
    let image = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?
        .decode()
        .ok()?
        .thumbnail(max_w, max_h);
    let rgba = image.to_rgba8();
    let (width, height) = (rgba.width(), rgba.height());
    let mut bgra = rgba.into_raw();
    rgba_to_bgra(&mut bgra);
    Some(RenderedPage {
        width,
        height,
        bgra,
    })
}

/// The manifest `href` of the cover image: the item EPUB 3 marks as
/// `cover-image`, else the one EPUB 2's `<meta name="cover">` points to, else
/// any image named like a cover.
fn find_cover_href(opf: &roxmltree::Document<'_>) -> Option<String> {
    let items: Vec<roxmltree::Node<'_, '_>> = opf
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "item")
        .collect();
    let is_image = |n: &roxmltree::Node<'_, '_>| {
        n.attribute("media-type")
            .is_some_and(|t| t.starts_with("image/"))
            || n.attribute("href").is_some_and(is_image_ext)
    };
    let href = |n: &roxmltree::Node<'_, '_>| n.attribute("href").map(str::to_string);

    if let Some(item) = items.iter().find(|n| {
        n.attribute("properties")
            .is_some_and(|p| p.split_whitespace().any(|p| p == "cover-image"))
    }) {
        return href(item);
    }
    let meta_id = opf
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "meta" && n.attribute("name") == Some("cover"))
        .and_then(|n| n.attribute("content"));
    if let Some(id) = meta_id {
        if let Some(item) = items
            .iter()
            .find(|n| n.attribute("id") == Some(id) && is_image(n))
        {
            return href(item);
        }
    }
    items
        .iter()
        .find(|n| {
            let named = |attr| {
                n.attribute(attr)
                    .is_some_and(|v| v.to_ascii_lowercase().contains("cover"))
            };
            is_image(n) && (named("id") || named("href"))
        })
        .and_then(href)
}

unsafe fn create_epub_pango_layout(
    cr: *mut crate::ffi::CairoT,
    markup: &str,
) -> (*mut crate::ffi::PangoLayout, *mut crate::ffi::PangoFontDescription) {
    let layout = pango_cairo_create_layout(cr);
    let c_font = CString::new("Sans 12").unwrap();
    let desc = pango_font_description_from_string(c_font.as_ptr());
    pango_layout_set_font_description(layout, desc);
    pango_layout_set_width(layout, (EPUB_CONTENT_W * PANGO_SCALE as f64) as i32);
    pango_layout_set_spacing(layout, 5 * PANGO_SCALE);
    if let Ok(c_markup) = CString::new(markup) {
        pango_layout_set_markup(layout, c_markup.as_ptr(), -1);
    }
    (layout, desc)
}

impl EpubBackend {
    pub fn open(path: &Path) -> Option<Self> {
        let mut files = read_archive_files(path, |_| true)?;
        if files.is_empty() {
            return None;
        }

        let opf_key = locate_opf(&files)?;

        let opf_dir = parent_dir(&opf_key).to_string();
        let opf_str = std::str::from_utf8(files.get(&opf_key)?).ok()?;
        let opf_doc = roxmltree::Document::parse(opf_str).ok()?;

        let mut title = String::new();
        let mut authors: Vec<String> = Vec::new();
        let mut manifest_href: HashMap<String, String> = HashMap::new();
        let mut manifest_type: HashMap<String, String> = HashMap::new();
        let mut spine_idrefs: Vec<String> = Vec::new();
        let mut ncx_id = String::new();
        let mut nav_path = String::new();

        for node in opf_doc.descendants() {
            if !node.is_element() {
                continue;
            }
            match node.tag_name().name() {
                "title" if title.is_empty() => {
                    if let Some(t) = node.text() {
                        title = t.split_whitespace().collect::<Vec<_>>().join(" ");
                    }
                }
                "creator" => {
                    if let Some(c) = node.text() {
                        let clean = c.split_whitespace().collect::<Vec<_>>().join(" ");
                        if !clean.is_empty() && !authors.contains(&clean) {
                            authors.push(clean);
                        }
                    }
                }
                "item" => {
                    if let (Some(id), Some(href)) =
                        (node.attribute("id"), node.attribute("href"))
                    {
                        let resolved = resolve_path(&opf_dir, href);
                        let key = lookup_key(&files, &resolved)
                            .map(|s| s.to_string())
                            .unwrap_or(resolved);
                        let mt = node.attribute("media-type").unwrap_or("").to_string();
                        let props = node.attribute("properties").unwrap_or("");
                        if nav_path.is_empty()
                            && props
                                .split_whitespace()
                                .any(|p| p.eq_ignore_ascii_case("nav"))
                        {
                            nav_path = key.clone();
                        }
                        manifest_href.insert(id.to_string(), key);
                        manifest_type.insert(id.to_string(), mt);
                    }
                }
                "spine" => {
                    if let Some(toc_attr) = node.attribute("toc") {
                        ncx_id = toc_attr.to_string();
                    }
                }
                "itemref" => {
                    if let Some(idref) = node.attribute("idref") {
                        spine_idrefs.push(idref.to_string());
                    }
                }
                _ => {}
            }
        }

        if spine_idrefs.is_empty() {
            for (id, mt) in &manifest_type {
                let lower = mt.to_ascii_lowercase();
                if lower == "application/xhtml+xml"
                    || lower == "text/html"
                    || lower.starts_with("image/")
                {
                    spine_idrefs.push(id.clone());
                }
            }
        }

        // 2. Parse TOC (EPUB3 <nav> first, NCX fallback)
        let mut raw_toc = if !nav_path.is_empty() {
            files
                .get(&nav_path)
                .map(|b| parse_epub3_nav_toc(b, parent_dir(&nav_path)))
                .unwrap_or_default()
        } else {
            Vec::new()
        };

        if raw_toc.is_empty() {
            let ncx_key = if !ncx_id.is_empty() {
                manifest_href
                    .get(&ncx_id)
                    .and_then(|p| lookup_key(&files, p))
                    .map(|s| s.to_string())
            } else {
                None
            }
            .or_else(|| {
                files
                    .keys()
                    .find(|k| k.to_ascii_lowercase().ends_with(".ncx"))
                    .cloned()
            });

            if let Some(nk) = ncx_key {
                if let Some(b) = files.get(&nk) {
                    raw_toc = parse_ncx_toc(b, parent_dir(&nk));
                }
            }
        }

        for item in &mut raw_toc {
            if let Some(k) = lookup_key(&files, &item.target_path) {
                item.target_path = k.to_string();
            }
        }

        // 3. Build chapters & paginate cleanly line-by-line via PangoLayout
        let mut chapters = Vec::new();
        let mut pages = Vec::new();
        let mut file_start_page: HashMap<String, usize> = HashMap::new();
        let mut anchor_to_page: HashMap<(String, String), usize> = HashMap::new();
        let mut needed_images: HashSet<String> = HashSet::new();

        // Scratch 1x1 cairo surface used solely for Pango layout measurement during load()
        let dummy_surf = unsafe { cairo_image_surface_create(CAIRO_FORMAT_ARGB32, 1, 1) };
        let dummy_cr = unsafe { cairo_create(dummy_surf) };

        for id in &spine_idrefs {
            let Some(resolved_path) = manifest_href
                .get(id)
                .and_then(|p| lookup_key(&files, p))
                .map(|s| s.to_string())
            else {
                continue;
            };
            let Some(bytes) = files.get(&resolved_path) else {
                continue;
            };
            let mt = manifest_type
                .get(id)
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();

            file_start_page
                .entry(resolved_path.clone())
                .or_insert(pages.len());

            if mt.starts_with("image/") || is_image_ext(&resolved_path) {
                let (w, h) = image::ImageReader::new(Cursor::new(bytes))
                    .with_guessed_format()
                    .ok()
                    .and_then(|r| r.into_dimensions().ok())
                    .unwrap_or((830, 1170));
                let ch_idx = chapters.len();
                needed_images.insert(resolved_path.clone());
                chapters.push(ChapterData {
                    markup: String::new(),
                    plain_text: String::new(),
                    inline_images: Vec::new(),
                });
                pages.push(EpubPageInfo {
                    chapter_idx: ch_idx,
                    byte_start: 0,
                    byte_end: 0,
                    y_offset_pt: 0.0,
                    y_end_pt: 0.0,
                    manga_image_key: Some(resolved_path),
                    size: (w.max(1) as f64 * (72.0 / 140.0), h.max(1) as f64 * (72.0 / 140.0)),
                });
                continue;
            }

            let html_str = String::from_utf8_lossy(bytes).into_owned();
            let ch_dir = parent_dir(&resolved_path);
            let (markup, plain_text, anchors, inline_images) =
                xhtml_to_pango(&html_str, ch_dir, &files);

            // Detect single-image scan page (e.g. cover or fixed-layout manga)
            if inline_images.len() == 1 && plain_text.trim().chars().count() < 30 {
                let img_key = inline_images[0].clone();
                if let Some(img_bytes) = files.get(&img_key) {
                    let (w, h) = image::ImageReader::new(Cursor::new(img_bytes))
                        .with_guessed_format()
                        .ok()
                        .and_then(|r| r.into_dimensions().ok())
                        .unwrap_or((830, 1170));
                    let ch_idx = chapters.len();
                    needed_images.insert(img_key.clone());
                    let text_len = plain_text.len();
                    chapters.push(ChapterData {
                        markup: String::new(),
                        plain_text,
                        inline_images: Vec::new(),
                    });
                    pages.push(EpubPageInfo {
                        chapter_idx: ch_idx,
                        byte_start: 0,
                        byte_end: text_len,
                        y_offset_pt: 0.0,
                        y_end_pt: 0.0,
                        manga_image_key: Some(img_key),
                        size: (
                            w.max(1) as f64 * (72.0 / 140.0),
                            h.max(1) as f64 * (72.0 / 140.0),
                        ),
                    });
                    continue;
                }
            }

            for img_k in &inline_images {
                needed_images.insert(img_k.clone());
            }

            let ch_idx = chapters.len();
            let ch_start_page = pages.len();

            if markup.trim().is_empty() {
                chapters.push(ChapterData {
                    markup,
                    plain_text,
                    inline_images,
                });
                pages.push(EpubPageInfo {
                    chapter_idx: ch_idx,
                    byte_start: 0,
                    byte_end: 0,
                    y_offset_pt: 0.0,
                    y_end_pt: 0.0,
                    manga_image_key: None,
                    size: (EPUB_LOGICAL_W, EPUB_LOGICAL_H),
                });
                continue;
            }

            // Paginate via PangoLayoutIter along exact line boundaries!
            unsafe {
                let (layout, desc) = create_epub_pango_layout(dummy_cr, &markup);
                let layout_text_ptr = pango_layout_get_text(layout);
                let layout_text = if !layout_text_ptr.is_null() {
                    CStr::from_ptr(layout_text_ptr).to_string_lossy().into_owned()
                } else {
                    plain_text.clone()
                };

                let iter = pango_layout_get_iter(layout);
                let mut page_start_byte = 0usize;
                let mut page_start_y_pt = 0.0f64;
                let mut prev_end_byte = 0usize;
                let mut prev_end_y_pt = 0.0f64;
                let mut has_lines_on_page = false;

                loop {
                    let line = pango_layout_iter_get_line_readonly(iter);
                    let (mut y0_p, mut y1_p) = (0, 0);
                    pango_layout_iter_get_line_yrange(iter, &mut y0_p, &mut y1_p);
                    let y0_pt = y0_p as f64 / PANGO_SCALE as f64;
                    let y1_pt = y1_p as f64 / PANGO_SCALE as f64;
                    let line_start = (*line).start_index.max(0) as usize;
                    let line_end = line_start + (*line).length.max(0) as usize;

                    if has_lines_on_page && (y1_pt - page_start_y_pt) > EPUB_CONTENT_H {
                        pages.push(EpubPageInfo {
                            chapter_idx: ch_idx,
                            byte_start: page_start_byte,
                            byte_end: prev_end_byte,
                            y_offset_pt: page_start_y_pt,
                            y_end_pt: prev_end_y_pt,
                            manga_image_key: None,
                            size: (EPUB_LOGICAL_W, EPUB_LOGICAL_H),
                        });
                        page_start_byte = line_start;
                        page_start_y_pt = y0_pt;
                    } else if !has_lines_on_page {
                        page_start_byte = line_start;
                        page_start_y_pt = y0_pt;
                        has_lines_on_page = true;
                    }

                    prev_end_byte = line_end.max(prev_end_byte);
                    prev_end_y_pt = y1_pt;

                    if pango_layout_iter_next_line(iter) == 0 {
                        break;
                    }
                }

                if has_lines_on_page {
                    pages.push(EpubPageInfo {
                        chapter_idx: ch_idx,
                        byte_start: page_start_byte,
                        byte_end: prev_end_byte,
                        y_offset_pt: page_start_y_pt,
                        y_end_pt: prev_end_y_pt,
                        manga_image_key: None,
                        size: (EPUB_LOGICAL_W, EPUB_LOGICAL_H),
                    });
                }

                pango_layout_iter_free(iter);
                g_object_unref(layout as *mut c_void);
                pango_font_description_free(desc);

                // Resolve anchor byte offsets to the exact paginated sub-page
                for (frag, &offset) in &anchors {
                    let mut matched_page = ch_start_page;
                    for (rel_idx, p) in pages[ch_start_page..].iter().enumerate() {
                        if offset >= p.byte_start && offset <= p.byte_end {
                            matched_page = ch_start_page + rel_idx;
                            break;
                        }
                    }
                    anchor_to_page.insert((resolved_path.clone(), frag.clone()), matched_page);
                }

                chapters.push(ChapterData {
                    markup,
                    plain_text: layout_text,
                    inline_images,
                });
            }
        }

        unsafe {
            cairo_destroy(dummy_cr);
            cairo_surface_destroy(dummy_surf);
        }

        if pages.is_empty() {
            return None;
        }

        // Retain ONLY needed images in RAM (dropping all XHTML/CSS/unused archive entries!)
        let mut image_files = HashMap::new();
        for img_k in needed_images {
            if let Some(bytes) = files.remove(&img_k) {
                image_files.insert(img_k, bytes);
            }
        }
        drop(files);
        crate::ffi::trim_heap();

        let toc = raw_toc
            .into_iter()
            .map(|r| {
                let page = if !r.fragment.is_empty() {
                    anchor_to_page
                        .get(&(r.target_path.clone(), r.fragment.clone()))
                        .copied()
                        .or_else(|| file_start_page.get(&r.target_path).copied())
                } else {
                    file_start_page.get(&r.target_path).copied()
                };
                TocEntry {
                    title: r.title,
                    depth: r.depth,
                    page,
                }
            })
            .collect();

        if title.is_empty() {
            title = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("EPUB")
                .to_string();
        }

        Some(Self {
            file_path: path.to_path_buf(),
            title,
            author: authors.join(", "),
            chapters,
            pages,
            toc,
            image_files,
        })
    }
}

impl DocumentBackend for EpubBackend {
    fn page_count(&self) -> usize {
        self.pages.len()
    }

    fn page_size(&self, index: usize) -> (f64, f64) {
        self.pages.get(index).map_or((0.0, 0.0), |p| p.size)
    }

    fn render_page(
        &mut self,
        index: usize,
        dpi: f64,
        dark_mode: bool,
        rotation: i32,
    ) -> Option<RenderedPage> {
        let info = self.pages.get(index)?;
        let safe_dpi = if dpi > 10.0 {
            dpi.clamp(10.0, 1200.0)
        } else {
            150.0
        };
        let scale = safe_dpi / 72.0;

        // Case 1: Standalone / Manga scan image page
        if let Some(ref img_key) = info.manga_image_key {
            let bytes = self.image_files.get(img_key)?;
            let mut dyn_img = image::ImageReader::new(Cursor::new(bytes))
                .with_guessed_format()
                .ok()?
                .decode()
                .ok()?;

            let target_w = ((info.size.0 * scale).round() as u32).max(1);
            let target_h = ((info.size.1 * scale).round() as u32).max(1);
            if dyn_img.width().abs_diff(target_w) > 10 {
                dyn_img = dyn_img.resize(target_w, target_h, FilterType::Triangle);
            }
            let rgba = dyn_img.to_rgba8();
            let (w, h) = (rgba.width(), rgba.height());
            let mut buf = rgba.into_raw();
            rgba_to_bgra(&mut buf);
            if dark_mode {
                invert_bgra_rgb(&mut buf);
            }
            let (final_bgra, final_w, final_h) = rotate_bgra(&buf, w, h, rotation);
            return Some(RenderedPage {
                width: final_w,
                height: final_h,
                bgra: final_bgra,
            });
        }

        // Case 2: Rich Text Page rendered via Cairo + PangoLayout at scaled logical coordinates
        let ch = self.chapters.get(info.chapter_idx)?;
        let w = ((EPUB_LOGICAL_W * scale).round() as i32).max(100);
        let h = ((EPUB_LOGICAL_H * scale).round() as i32).max(100);

        unsafe {
            let surface = cairo_image_surface_create(CAIRO_FORMAT_ARGB32, w, h);
            if surface.is_null() {
                return None;
            }
            let cr = cairo_create(surface);
            if dark_mode {
                cairo_set_source_rgb(cr, 0.071, 0.078, 0.102); // #12141a
            } else {
                cairo_set_source_rgb(cr, 1.0, 1.0, 1.0);
            }
            cairo_paint(cr);

            cairo_scale(cr, w as f64 / EPUB_LOGICAL_W, h as f64 / EPUB_LOGICAL_H);

            if !ch.markup.trim().is_empty() && info.y_end_pt > info.y_offset_pt {
                let (layout, desc) = create_epub_pango_layout(cr, &ch.markup);
                if dark_mode {
                    cairo_set_source_rgb(cr, 0.953, 0.957, 0.965); // #f3f4f6
                } else {
                    cairo_set_source_rgb(cr, 0.067, 0.094, 0.153); // #111827
                }

                cairo_save(cr);
                cairo_rectangle(cr, EPUB_MARGIN_X, EPUB_MARGIN_Y, EPUB_CONTENT_W, EPUB_CONTENT_H);
                cairo_clip(cr);

                // Draw ONLY lines belonging to this sub-page (zero line bisection!)
                let iter = pango_layout_get_iter(layout);
                loop {
                    let line = pango_layout_iter_get_line_readonly(iter);
                    let line_start = (*line).start_index.max(0) as usize;
                    let line_end = line_start + (*line).length.max(0) as usize;
                    if line_start >= info.byte_start && line_end <= info.byte_end {
                        let mut ext = PangoRectangle::default();
                        pango_layout_line_get_extents(line, ptr::null_mut(), &mut ext);
                        let baseline = pango_layout_iter_get_baseline(iter) as f64 / PANGO_SCALE as f64;
                        let line_x = EPUB_MARGIN_X + (ext.x as f64 / PANGO_SCALE as f64);
                        let line_y = EPUB_MARGIN_Y + (baseline - info.y_offset_pt);
                        cairo_move_to(cr, line_x, line_y);
                        pango_cairo_show_layout_line(cr, line);
                    }
                    if line_start > info.byte_end || pango_layout_iter_next_line(iter) == 0 {
                        break;
                    }
                }
                pango_layout_iter_free(iter);
                cairo_restore(cr);

                g_object_unref(layout as *mut c_void);
                pango_font_description_free(desc);
            } else if info.byte_start == 0 && !ch.inline_images.is_empty() {
                // Render inline image if chapter had only image(s) + short text
                if let Some(img_bytes) = self.image_files.get(&ch.inline_images[0]) {
                    if let Ok(dyn_img) = image::ImageReader::new(Cursor::new(img_bytes))
                        .with_guessed_format()
                        .and_then(|r| Ok(r.decode()))
                    {
                        if let Ok(img) = dyn_img {
                            let rgba = img.to_rgba8();
                            let (iw, ih) = (rgba.width(), rgba.height());
                            let mut bgra = rgba.into_raw();
                            rgba_to_bgra(&mut bgra);
                            let img_surf = cairo_image_surface_create_for_data(
                                bgra.as_mut_ptr(),
                                CAIRO_FORMAT_ARGB32,
                                iw as i32,
                                ih as i32,
                                (iw * 4) as i32,
                            );
                            if !img_surf.is_null() {
                                let fit = (EPUB_CONTENT_W / iw as f64)
                                    .min(EPUB_CONTENT_H / ih as f64)
                                    .min(1.0);
                                cairo_save(cr);
                                cairo_translate(cr, EPUB_MARGIN_X, EPUB_MARGIN_Y);
                                cairo_scale(cr, fit, fit);
                                cairo_set_source_surface(cr, img_surf, 0.0, 0.0);
                                cairo_paint(cr);
                                cairo_restore(cr);
                                cairo_surface_destroy(img_surf);
                            }
                        }
                    }
                }
            }

            cairo_destroy(cr);
            cairo_surface_flush(surface);

            let stride = cairo_image_surface_get_stride(surface) as usize;
            let data_ptr = cairo_image_surface_get_data(surface);
            let mut bgra = Vec::with_capacity((w as usize) * (h as usize) * 4);
            if !data_ptr.is_null() {
                let row_bytes = (w as usize) * 4;
                for y in 0..(h as usize) {
                    let row = std::slice::from_raw_parts(data_ptr.add(y * stride), row_bytes);
                    bgra.extend_from_slice(row);
                }
            }
            cairo_surface_destroy(surface);

            let (final_bgra, final_w, final_h) =
                rotate_bgra(&bgra, w as u32, h as u32, rotation);

            Some(RenderedPage {
                width: final_w,
                height: final_h,
                bgra: final_bgra,
            })
        }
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
            .filter(|(_, p)| {
                self.chapters
                    .get(p.chapter_idx)
                    .and_then(|ch| ch.plain_text.get(p.byte_start..p.byte_end))
                    .is_some_and(|slice| !slice.is_empty() && slice.to_lowercase().contains(&needle))
            })
            .map(|(i, _)| i)
            .collect()
    }

    fn search_highlights(&mut self, index: usize, query: &str) -> Vec<NormRect> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        let Some(info) = self.pages.get(index) else {
            return Vec::new();
        };
        if info.manga_image_key.is_some() || info.byte_end <= info.byte_start {
            return Vec::new();
        }
        let Some(ch) = self.chapters.get(info.chapter_idx) else {
            return Vec::new();
        };
        let Some(sub_slice) = ch.plain_text.get(info.byte_start..info.byte_end) else {
            return Vec::new();
        };

        let needle_lower = trimmed.to_lowercase();
        let sub_lower = sub_slice.to_lowercase();

        // Collect byte spans in `ch.plain_text` that match on this sub-page
        let mut match_spans = Vec::new();
        let mut search_from = 0usize;
        while let Some(rel) = sub_lower[search_from..].find(&needle_lower) {
            let start = info.byte_start + search_from + rel;
            let end = start + needle_lower.len();
            match_spans.push((start, end));
            search_from += rel + needle_lower.len().max(1);
            if match_spans.len() >= 200 {
                break;
            }
        }
        if match_spans.is_empty() {
            return Vec::new();
        }

        let mut rects = Vec::new();
        unsafe {
            let surf = cairo_image_surface_create(CAIRO_FORMAT_ARGB32, 1, 1);
            let cr = cairo_create(surf);
            let (layout, desc) = create_epub_pango_layout(cr, &ch.markup);

            for (m_start, m_end) in match_spans {
                let mut p_start = PangoRectangle::default();
                let mut p_end = PangoRectangle::default();
                pango_layout_index_to_pos(layout, m_start as i32, &mut p_start);
                pango_layout_index_to_pos(layout, m_end as i32, &mut p_end);

                let x1 = EPUB_MARGIN_X + (p_start.x as f64 / PANGO_SCALE as f64);
                let y1 = EPUB_MARGIN_Y + ((p_start.y as f64 / PANGO_SCALE as f64) - info.y_offset_pt);
                let h = (p_start.height as f64 / PANGO_SCALE as f64).max(12.0);
                let x2 = EPUB_MARGIN_X + (p_end.x as f64 / PANGO_SCALE as f64);
                let y2 = EPUB_MARGIN_Y + ((p_end.y as f64 / PANGO_SCALE as f64) - info.y_offset_pt);

                if (y2 - y1).abs() < 2.0 && x2 > x1 {
                    let nx = (x1 / EPUB_LOGICAL_W).clamp(0.0, 1.0);
                    let ny = (y1 / EPUB_LOGICAL_H).clamp(0.0, 1.0);
                    let nw = ((x2 - x1) / EPUB_LOGICAL_W).clamp(0.0, 1.0 - nx);
                    let nh = (h / EPUB_LOGICAL_H).clamp(0.0, 1.0 - ny);
                    if nw > 0.0 && nh > 0.0 {
                        rects.push(NormRect {
                            x: nx,
                            y: ny,
                            width: nw,
                            height: nh,
                        });
                    }
                } else {
                    // Fallback highlight spanning from start to line end
                    let nx = (x1 / EPUB_LOGICAL_W).clamp(0.0, 1.0);
                    let ny = (y1 / EPUB_LOGICAL_H).clamp(0.0, 1.0);
                    let nw = ((EPUB_MARGIN_X + EPUB_CONTENT_W - x1) / EPUB_LOGICAL_W)
                        .clamp(0.0, 1.0 - nx);
                    let nh = (h / EPUB_LOGICAL_H).clamp(0.0, 1.0 - ny);
                    if nw > 0.0 && nh > 0.0 {
                        rects.push(NormRect {
                            x: nx,
                            y: ny,
                            width: nw,
                            height: nh,
                        });
                    }
                }
            }

            g_object_unref(layout as *mut c_void);
            pango_font_description_free(desc);
            cairo_destroy(cr);
            cairo_surface_destroy(surf);
        }

        rects
    }

    fn save_copy(&mut self, target_path: &Path) -> anyhow::Result<()> {
        safe_copy_file(&self.file_path, target_path)
    }
}

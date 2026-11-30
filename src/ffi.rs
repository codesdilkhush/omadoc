#![allow(dead_code, non_camel_case_types)]

use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_double, c_int, c_void};

pub const ARCHIVE_OK: c_int = 0;
pub const ARCHIVE_EOF: c_int = 1;
pub const AE_IFDIR: u32 = 0o040000;

pub const CAIRO_FORMAT_ARGB32: c_int = 0;
pub const PANGO_SCALE: c_int = 1024;

pub const POPPLER_ACTION_GOTO_DEST: c_int = 2;
pub const POPPLER_DEST_NAMED: c_int = 9;

#[repr(C)]
pub struct Archive {
    _private: [u8; 0],
}

#[repr(C)]
pub struct ArchiveEntry {
    _private: [u8; 0],
}

#[repr(C)]
pub struct GError {
    pub domain: u32,
    pub code: c_int,
    pub message: *mut c_char,
}

#[repr(C)]
pub struct GList {
    pub data: *mut c_void,
    pub next: *mut GList,
    pub prev: *mut GList,
}

#[repr(C)]
pub struct PopplerDocument {
    _private: [u8; 0],
}

#[repr(C)]
pub struct PopplerPage {
    _private: [u8; 0],
}

#[repr(C)]
pub struct PopplerIndexIter {
    _private: [u8; 0],
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct PopplerRectangle {
    pub x1: c_double,
    pub y1: c_double,
    pub x2: c_double,
    pub y2: c_double,
}

#[repr(C)]
pub struct PopplerDest {
    pub r#type: c_int,
    pub page_num: c_int,
    pub left: c_double,
    pub bottom: c_double,
    pub right: c_double,
    pub top: c_double,
    pub zoom: c_double,
    pub named_dest: *mut c_char,
}

#[repr(C)]
pub struct PopplerActionAny {
    pub r#type: c_int,
    pub title: *mut c_char,
}

#[repr(C)]
pub struct PopplerActionGotoDest {
    pub r#type: c_int,
    pub title: *mut c_char,
    pub dest: *mut PopplerDest,
}

#[repr(C)]
pub struct CairoSurface {
    _private: [u8; 0],
}

#[repr(C)]
pub struct CairoT {
    _private: [u8; 0],
}

#[repr(C)]
pub struct PangoLayout {
    _private: [u8; 0],
}

#[repr(C)]
pub struct PangoLayoutIter {
    _private: [u8; 0],
}

#[repr(C)]
pub struct PangoFontDescription {
    _private: [u8; 0],
}

#[repr(C)]
pub struct PangoLayoutLine {
    pub layout: *mut PangoLayout,
    pub start_index: c_int,
    pub length: c_int,
    // remaining fields omitted; only read via pointer
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct PangoRectangle {
    pub x: c_int,
    pub y: c_int,
    pub width: c_int,
    pub height: c_int,
}

extern "C" {
    // libarchive
    pub fn archive_read_new() -> *mut Archive;
    pub fn archive_read_support_format_all(a: *mut Archive) -> c_int;
    pub fn archive_read_support_filter_all(a: *mut Archive) -> c_int;
    pub fn archive_read_open_filename(a: *mut Archive, filename: *const c_char, block_size: usize) -> c_int;
    pub fn archive_read_next_header(a: *mut Archive, entry: *mut *mut ArchiveEntry) -> c_int;
    pub fn archive_read_data(a: *mut Archive, buff: *mut c_void, len: usize) -> isize;
    pub fn archive_read_data_skip(a: *mut Archive) -> c_int;
    pub fn archive_read_close(a: *mut Archive) -> c_int;
    pub fn archive_read_free(a: *mut Archive) -> c_int;
    pub fn archive_entry_pathname(entry: *mut ArchiveEntry) -> *const c_char;
    pub fn archive_entry_filetype(entry: *mut ArchiveEntry) -> u32;
    pub fn archive_entry_size(entry: *mut ArchiveEntry) -> i64;

    // glib / gobject
    pub fn g_free(mem: *mut c_void);
    pub fn g_object_unref(object: *mut c_void);
    pub fn g_error_free(error: *mut GError);
    pub fn g_list_free_full(list: *mut GList, free_func: unsafe extern "C" fn(*mut c_void));

    // poppler-glib
    pub fn poppler_document_new_from_file(
        uri: *const c_char,
        password: *const c_char,
        error: *mut *mut GError,
    ) -> *mut PopplerDocument;
    pub fn poppler_document_get_n_pages(document: *mut PopplerDocument) -> c_int;
    pub fn poppler_document_get_title(document: *mut PopplerDocument) -> *mut c_char;
    pub fn poppler_document_get_author(document: *mut PopplerDocument) -> *mut c_char;
    pub fn poppler_document_get_page(document: *mut PopplerDocument, index: c_int) -> *mut PopplerPage;
    pub fn poppler_document_save_a_copy(
        document: *mut PopplerDocument,
        uri: *const c_char,
        error: *mut *mut GError,
    ) -> c_int;
    pub fn poppler_document_find_dest(
        document: *mut PopplerDocument,
        link_name: *const c_char,
    ) -> *mut PopplerDest;
    pub fn poppler_page_get_size(page: *mut PopplerPage, width: *mut c_double, height: *mut c_double);
    pub fn poppler_page_render(page: *mut PopplerPage, cairo: *mut CairoT);
    pub fn poppler_page_get_text(page: *mut PopplerPage) -> *mut c_char;
    pub fn poppler_page_find_text(page: *mut PopplerPage, text: *const c_char) -> *mut GList;
    pub fn poppler_rectangle_free(rectangle: *mut PopplerRectangle);
    pub fn poppler_index_iter_new(document: *mut PopplerDocument) -> *mut PopplerIndexIter;
    pub fn poppler_index_iter_next(iter: *mut PopplerIndexIter) -> c_int;
    pub fn poppler_index_iter_get_child(parent: *mut PopplerIndexIter) -> *mut PopplerIndexIter;
    pub fn poppler_index_iter_get_action(iter: *mut PopplerIndexIter) -> *mut c_void;
    pub fn poppler_index_iter_free(iter: *mut PopplerIndexIter);
    pub fn poppler_action_free(action: *mut c_void);
    pub fn poppler_dest_free(dest: *mut PopplerDest);

    // cairo
    pub fn cairo_image_surface_create(format: c_int, width: c_int, height: c_int) -> *mut CairoSurface;
    pub fn cairo_image_surface_create_for_data(
        data: *mut u8,
        format: c_int,
        width: c_int,
        height: c_int,
        stride: c_int,
    ) -> *mut CairoSurface;
    pub fn cairo_image_surface_get_data(surface: *mut CairoSurface) -> *mut u8;
    pub fn cairo_image_surface_get_stride(surface: *mut CairoSurface) -> c_int;
    pub fn cairo_surface_flush(surface: *mut CairoSurface);
    pub fn cairo_surface_destroy(surface: *mut CairoSurface);
    pub fn cairo_create(target: *mut CairoSurface) -> *mut CairoT;
    pub fn cairo_destroy(cr: *mut CairoT);
    pub fn cairo_set_source_rgb(cr: *mut CairoT, red: c_double, green: c_double, blue: c_double);
    pub fn cairo_set_source_rgba(cr: *mut CairoT, red: c_double, green: c_double, blue: c_double, alpha: c_double);
    pub fn cairo_paint(cr: *mut CairoT);
    pub fn cairo_save(cr: *mut CairoT);
    pub fn cairo_restore(cr: *mut CairoT);
    pub fn cairo_scale(cr: *mut CairoT, sx: c_double, sy: c_double);
    pub fn cairo_translate(cr: *mut CairoT, tx: c_double, ty: c_double);
    pub fn cairo_rectangle(cr: *mut CairoT, x: c_double, y: c_double, width: c_double, height: c_double);
    pub fn cairo_clip(cr: *mut CairoT);
    pub fn cairo_move_to(cr: *mut CairoT, x: c_double, y: c_double);
    pub fn cairo_set_source_surface(cr: *mut CairoT, surface: *mut CairoSurface, x: c_double, y: c_double);

    // pangocairo
    pub fn pango_cairo_create_layout(cr: *mut CairoT) -> *mut PangoLayout;
    pub fn pango_cairo_show_layout_line(cr: *mut CairoT, line: *mut PangoLayoutLine);
    pub fn pango_layout_set_width(layout: *mut PangoLayout, width: c_int);
    pub fn pango_layout_set_spacing(layout: *mut PangoLayout, spacing: c_int);
    pub fn pango_layout_set_font_description(layout: *mut PangoLayout, desc: *const PangoFontDescription);
    pub fn pango_layout_set_markup(layout: *mut PangoLayout, markup: *const c_char, length: c_int);
    pub fn pango_layout_set_text(layout: *mut PangoLayout, text: *const c_char, length: c_int);
    pub fn pango_layout_get_text(layout: *mut PangoLayout) -> *const c_char;
    pub fn pango_layout_get_iter(layout: *mut PangoLayout) -> *mut PangoLayoutIter;
    pub fn pango_layout_iter_free(iter: *mut PangoLayoutIter);
    pub fn pango_layout_iter_next_line(iter: *mut PangoLayoutIter) -> c_int;
    pub fn pango_layout_iter_get_line_readonly(iter: *mut PangoLayoutIter) -> *mut PangoLayoutLine;
    pub fn pango_layout_iter_get_line_yrange(iter: *mut PangoLayoutIter, y0: *mut c_int, y1: *mut c_int);
    pub fn pango_layout_iter_get_baseline(iter: *mut PangoLayoutIter) -> c_int;
    pub fn pango_layout_index_to_pos(layout: *mut PangoLayout, index: c_int, pos: *mut PangoRectangle);
    pub fn pango_layout_line_get_extents(
        line: *mut PangoLayoutLine,
        ink_rect: *mut PangoRectangle,
        logical_rect: *mut PangoRectangle,
    );
    pub fn pango_font_description_from_string(str: *const c_char) -> *mut PangoFontDescription;
    pub fn pango_font_description_free(desc: *mut PangoFontDescription);
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
extern "C" {
    fn malloc_trim(pad: usize) -> c_int;
}

/// Ask glibc to return freed heap pages back to the OS.
pub fn trim_heap() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        let _ = malloc_trim(0);
    }
}

pub unsafe extern "C" fn poppler_rect_free_cb(ptr: *mut c_void) {
    poppler_rectangle_free(ptr as *mut PopplerRectangle);
}

pub unsafe fn cstr_to_string_free(ptr: *mut c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let s = CStr::from_ptr(ptr).to_string_lossy().into_owned();
    g_free(ptr as *mut c_void);
    s
}

pub fn path_to_file_uri(path: &std::path::Path) -> anyhow::Result<CString> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let raw = abs.to_string_lossy();
    let mut uri = String::from("file://");
    for byte in raw.as_bytes() {
        match *byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                uri.push(*byte as char);
            }
            b => {
                uri.push('%');
                uri.push_str(&format!("{b:02X}"));
            }
        }
    }
    Ok(CString::new(uri)?)
}

/// Safe bounded entry read from an open libarchive stream.
pub fn read_archive_entry_bytes(
    a: *mut Archive,
    entry: *mut ArchiveEntry,
    max_bytes: usize,
) -> Option<Vec<u8>> {
    unsafe {
        let declared = archive_entry_size(entry);
        if declared > max_bytes as i64 {
            archive_read_data_skip(a);
            return None;
        }
        let mut data = if declared > 0 {
            Vec::with_capacity(declared as usize)
        } else {
            Vec::new()
        };
        let mut buf = [0u8; 16384];
        loop {
            let n = archive_read_data(a, buf.as_mut_ptr() as *mut c_void, buf.len());
            if n < 0 {
                return None;
            }
            if n == 0 {
                break;
            }
            let n = n as usize;
            if data.len().saturating_add(n) > max_bytes {
                return None;
            }
            data.extend_from_slice(&buf[..n]);
        }
        Some(data)
    }
}

/// Read all matching/filtered entries or a single archive into memory cleanly.
pub struct ArchiveGuard {
    ptr: *mut Archive,
}

impl ArchiveGuard {
    pub fn open(path: &std::path::Path) -> Option<Self> {
        let c_path = CString::new(path.to_string_lossy().as_bytes()).ok()?;
        unsafe {
            let a = archive_read_new();
            if a.is_null() {
                return None;
            }
            archive_read_support_format_all(a);
            archive_read_support_filter_all(a);
            if archive_read_open_filename(a, c_path.as_ptr(), 16384) != ARCHIVE_OK {
                archive_read_free(a);
                return None;
            }
            Some(Self { ptr: a })
        }
    }

    pub fn as_ptr(&self) -> *mut Archive {
        self.ptr
    }
}

impl Drop for ArchiveGuard {
    fn drop(&mut self) {
        unsafe {
            if !self.ptr.is_null() {
                archive_read_close(self.ptr);
                archive_read_free(self.ptr);
            }
        }
    }
}

/// Rotate an unpremultiplied/premultiplied BGRA8 buffer by 0/90/180/270 degrees.
pub fn rotate_bgra(
    src: &[u8],
    width: u32,
    height: u32,
    rotation: i32,
) -> (Vec<u8>, u32, u32) {
    let rot = ((rotation % 360) + 360) % 360;
    if rot == 0 || width == 0 || height == 0 {
        return (src.to_vec(), width, height);
    }
    let w = width as usize;
    let h = height as usize;
    let (dst_w, dst_h) = if rot == 90 || rot == 270 {
        (h, w)
    } else {
        (w, h)
    };
    let mut dst = vec![0u8; dst_w * dst_h * 4];
    for y in 0..h {
        for x in 0..w {
            let (nx, ny) = match rot {
                90 => (h - 1 - y, x),
                180 => (w - 1 - x, h - 1 - y),
                270 => (y, w - 1 - x),
                _ => (x, y),
            };
            let s_idx = (y * w + x) * 4;
            let d_idx = (ny * dst_w + nx) * 4;
            dst[d_idx..d_idx + 4].copy_from_slice(&src[s_idx..s_idx + 4]);
        }
    }
    (dst, dst_w as u32, dst_h as u32)
}

/// Invert RGB channels of a BGRA8 buffer safely (handling premultiplied alpha).
pub fn invert_bgra_rgb(buf: &mut [u8]) {
    for px in buf.chunks_exact_mut(4) {
        let a = px[3];
        if a == 255 {
            px[0] = 255 - px[0];
            px[1] = 255 - px[1];
            px[2] = 255 - px[2];
        } else if a > 0 {
            // Premultiplied ARGB/BGRA: invert unpremultiplied color then re-premultiply (a - c)
            px[0] = a.saturating_sub(px[0]);
            px[1] = a.saturating_sub(px[1]);
            px[2] = a.saturating_sub(px[2]);
        }
    }
}

/// Convert RGBA8 (straight) to GPUI-ready BGRA8 (premultiplied-compatible).
pub fn rgba_to_bgra(buf: &mut [u8]) {
    for px in buf.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
}

/// Atomic file copy (preserves destination if source read or write fails).
pub fn safe_copy_file(src: &std::path::Path, dst: &std::path::Path) -> anyhow::Result<()> {
    if !src.is_file() {
        anyhow::bail!("Source file does not exist");
    }
    if let (Ok(cs), Ok(cd)) = (std::fs::canonicalize(src), std::fs::canonicalize(dst)) {
        if cs == cd {
            return Ok(());
        }
    }
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = dst.with_extension(format!(
        "{}.tmp_{}",
        dst.extension().and_then(|s| s.to_str()).unwrap_or("bin"),
        std::process::id()
    ));
    let res = std::fs::copy(src, &tmp).and_then(|_| std::fs::rename(&tmp, dst));
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    Ok(res.map(|_| ())?)
}

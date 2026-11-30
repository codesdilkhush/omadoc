use crate::backend::{DocumentBackend, NormRect, RenderedPage, TocEntry};
use crate::ffi::{
    cairo_create, cairo_destroy, cairo_image_surface_create, cairo_image_surface_get_data,
    cairo_image_surface_get_stride, cairo_paint, cairo_scale, cairo_set_source_rgb,
    cairo_surface_destroy, cairo_surface_flush, cstr_to_string_free, g_error_free,
    g_list_free_full, g_object_unref, invert_bgra_rgb, path_to_file_uri, poppler_action_free,
    poppler_dest_free, poppler_document_find_dest, poppler_document_get_author,
    poppler_document_get_n_pages, poppler_document_get_page, poppler_document_get_title,
    poppler_document_new_from_file, poppler_document_save_a_copy, poppler_index_iter_free,
    poppler_index_iter_get_action, poppler_index_iter_get_child, poppler_index_iter_new,
    poppler_index_iter_next, poppler_page_find_text, poppler_page_get_size, poppler_page_get_text,
    poppler_page_render, poppler_rect_free_cb, rotate_bgra, safe_copy_file, GError,
    PopplerActionAny, PopplerActionGotoDest, PopplerDocument, PopplerIndexIter, PopplerRectangle,
    CAIRO_FORMAT_ARGB32, POPPLER_ACTION_GOTO_DEST, POPPLER_DEST_NAMED,
};
use std::ffi::{CStr, CString};
use std::os::raw::c_void;
use std::path::{Path, PathBuf};
use std::ptr;

pub struct PdfBackend {
    file_path: PathBuf,
    doc: *mut PopplerDocument,
    page_count: usize,
    title: String,
    author: String,
    toc: Vec<TocEntry>,
}

unsafe impl Send for PdfBackend {}

impl Drop for PdfBackend {
    fn drop(&mut self) {
        if !self.doc.is_null() {
            unsafe { g_object_unref(self.doc as *mut c_void) };
            self.doc = ptr::null_mut();
        }
    }
}

impl PdfBackend {
    pub fn open(path: &Path) -> Option<Self> {
        let uri = path_to_file_uri(path).ok()?;
        let mut err: *mut GError = ptr::null_mut();
        let doc = unsafe { poppler_document_new_from_file(uri.as_ptr(), ptr::null(), &mut err) };
        if !err.is_null() {
            unsafe { g_error_free(err) };
        }
        if doc.is_null() {
            return None;
        }

        let n_pages = unsafe { poppler_document_get_n_pages(doc) };
        if n_pages <= 0 {
            unsafe { g_object_unref(doc as *mut c_void) };
            return None;
        }

        let title = unsafe { cstr_to_string_free(poppler_document_get_title(doc)) };
        let author = unsafe { cstr_to_string_free(poppler_document_get_author(doc)) };
        let toc = unsafe { extract_toc(doc, n_pages as usize) };

        Some(Self {
            file_path: path.to_path_buf(),
            doc,
            page_count: n_pages as usize,
            title,
            author,
            toc,
        })
    }
}

unsafe fn extract_toc(doc: *mut PopplerDocument, total_pages: usize) -> Vec<TocEntry> {
    let mut entries = Vec::new();
    let root = poppler_index_iter_new(doc);
    if root.is_null() {
        return entries;
    }
    walk_toc_iter(doc, root, 0, total_pages, &mut entries);
    poppler_index_iter_free(root);
    entries
}

unsafe fn walk_toc_iter(
    doc: *mut PopplerDocument,
    iter: *mut PopplerIndexIter,
    depth: usize,
    total_pages: usize,
    out: &mut Vec<TocEntry>,
) {
    loop {
        let action_ptr = poppler_index_iter_get_action(iter);
        if !action_ptr.is_null() {
            let any = &*(action_ptr as *const PopplerActionAny);
            let title = if !any.title.is_null() {
                CStr::from_ptr(any.title)
                    .to_string_lossy()
                    .trim()
                    .to_string()
            } else {
                String::new()
            };

            let mut target_page = None;
            if any.r#type == POPPLER_ACTION_GOTO_DEST {
                let goto = &*(action_ptr as *const PopplerActionGotoDest);
                if !goto.dest.is_null() {
                    let dest = &*goto.dest;
                    if dest.r#type == POPPLER_DEST_NAMED && !dest.named_dest.is_null() {
                        let resolved = poppler_document_find_dest(doc, dest.named_dest);
                        if !resolved.is_null() {
                            let p = (*resolved).page_num;
                            if p >= 1 && (p as usize) <= total_pages {
                                target_page = Some((p - 1) as usize);
                            }
                            poppler_dest_free(resolved);
                        }
                    } else if dest.page_num >= 1 && (dest.page_num as usize) <= total_pages {
                        target_page = Some((dest.page_num - 1) as usize);
                    }
                }
            }

            if !title.is_empty() {
                out.push(TocEntry {
                    title,
                    depth,
                    page: target_page,
                });
            }

            poppler_action_free(action_ptr);
        }

        let child = poppler_index_iter_get_child(iter);
        if !child.is_null() {
            walk_toc_iter(doc, child, depth + 1, total_pages, out);
            poppler_index_iter_free(child);
        }

        if poppler_index_iter_next(iter) == 0 {
            break;
        }
    }
}

impl DocumentBackend for PdfBackend {
    fn page_count(&self) -> usize {
        self.page_count
    }

    fn page_size(&self, index: usize) -> (f64, f64) {
        if self.doc.is_null() || index >= self.page_count {
            return (0.0, 0.0);
        }
        unsafe {
            let page = poppler_document_get_page(self.doc, index as i32);
            if page.is_null() {
                return (0.0, 0.0);
            }
            let (mut w, mut h) = (0.0, 0.0);
            poppler_page_get_size(page, &mut w, &mut h);
            g_object_unref(page as *mut c_void);
            (w, h)
        }
    }

    fn render_page(
        &mut self,
        index: usize,
        dpi: f64,
        dark_mode: bool,
        rotation: i32,
    ) -> Option<RenderedPage> {
        if self.doc.is_null() || index >= self.page_count {
            return None;
        }

        let safe_dpi = if dpi > 0.0 {
            dpi.clamp(10.0, 1200.0)
        } else {
            150.0
        };
        let scale = safe_dpi / 72.0;

        unsafe {
            let page = poppler_document_get_page(self.doc, index as i32);
            if page.is_null() {
                return None;
            }
            let (mut pw, mut ph) = (0.0, 0.0);
            poppler_page_get_size(page, &mut pw, &mut ph);
            if pw <= 0.0 || ph <= 0.0 {
                g_object_unref(page as *mut c_void);
                return None;
            }

            let w = ((pw * scale).round() as i32).max(1);
            let h = ((ph * scale).round() as i32).max(1);

            let surface = cairo_image_surface_create(CAIRO_FORMAT_ARGB32, w, h);
            if surface.is_null() {
                g_object_unref(page as *mut c_void);
                return None;
            }

            let cr = cairo_create(surface);
            cairo_set_source_rgb(cr, 1.0, 1.0, 1.0);
            cairo_paint(cr);
            cairo_scale(cr, scale, scale);
            poppler_page_render(page, cr);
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
            g_object_unref(page as *mut c_void);

            if dark_mode {
                invert_bgra_rgb(&mut bgra);
            }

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
        if self.doc.is_null() || trimmed.is_empty() {
            return Vec::new();
        }
        let needle_lower = trimmed.to_lowercase();
        let mut results = Vec::new();

        unsafe {
            for i in 0..self.page_count {
                let page = poppler_document_get_page(self.doc, i as i32);
                if page.is_null() {
                    continue;
                }
                let text = cstr_to_string_free(poppler_page_get_text(page));
                g_object_unref(page as *mut c_void);
                if text.to_lowercase().contains(&needle_lower) {
                    results.push(i);
                }
            }
        }
        results
    }

    fn search_highlights(&mut self, index: usize, query: &str) -> Vec<NormRect> {
        let trimmed = query.trim();
        if self.doc.is_null() || trimmed.is_empty() || index >= self.page_count {
            return Vec::new();
        }
        let Ok(c_query) = CString::new(trimmed) else {
            return Vec::new();
        };

        let mut rects = Vec::new();
        unsafe {
            let page = poppler_document_get_page(self.doc, index as i32);
            if page.is_null() {
                return rects;
            }
            let (mut pw, mut ph) = (0.0, 0.0);
            poppler_page_get_size(page, &mut pw, &mut ph);
            if pw > 0.0 && ph > 0.0 {
                let list = poppler_page_find_text(page, c_query.as_ptr());
                let mut cur = list;
                let mut count = 0;
                while !cur.is_null() && count < 500 {
                    let r = &*((*cur).data as *const PopplerRectangle);
                    // poppler_page_find_text uses PDF bottom-up y coordinates
                    let top = ph - r.y2;
                    let height = r.y2 - r.y1;
                    let nx = (r.x1 / pw).clamp(0.0, 1.0);
                    let ny = (top / ph).clamp(0.0, 1.0);
                    let nw = ((r.x2 - r.x1) / pw).clamp(0.0, 1.0 - nx);
                    let nh = (height / ph).clamp(0.0, 1.0 - ny);
                    if nw > 0.0 && nh > 0.0 {
                        rects.push(NormRect {
                            x: nx,
                            y: ny,
                            width: nw,
                            height: nh,
                        });
                    }
                    cur = (*cur).next;
                    count += 1;
                }
                if !list.is_null() {
                    g_list_free_full(list, poppler_rect_free_cb);
                }
            }
            g_object_unref(page as *mut c_void);
        }
        rects
    }

    fn save_copy(&mut self, target_path: &Path) -> anyhow::Result<()> {
        if self.doc.is_null() {
            anyhow::bail!("No PDF loaded");
        }

        let parent = target_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(parent)?;

        let tmp = parent.join(format!(
            ".omadoc_pdf_{}_{}.tmp",
            std::process::id(),
            target_path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("doc.pdf")
        ));

        let uri = path_to_file_uri(&tmp)?;
        let mut err: *mut GError = ptr::null_mut();
        let ok = unsafe { poppler_document_save_a_copy(self.doc, uri.as_ptr(), &mut err) };
        if !err.is_null() {
            let msg = unsafe {
                let s = if !(*err).message.is_null() {
                    CStr::from_ptr((*err).message).to_string_lossy().into_owned()
                } else {
                    "Poppler save error".to_string()
                };
                g_error_free(err);
                s
            };
            let _ = std::fs::remove_file(&tmp);
            anyhow::bail!(msg);
        }
        if ok == 0 || !tmp.exists() {
            let _ = std::fs::remove_file(&tmp);
            anyhow::bail!("Failed to write temporary PDF copy");
        }

        let is_same = std::fs::canonicalize(&self.file_path).ok()
            == std::fs::canonicalize(target_path).ok();

        let copy_res = safe_copy_file(&tmp, target_path);
        let _ = std::fs::remove_file(&tmp);
        copy_res?;

        if is_same {
            let reload_uri = path_to_file_uri(&self.file_path)?;
            let mut r_err: *mut GError = ptr::null_mut();
            let new_doc =
                unsafe { poppler_document_new_from_file(reload_uri.as_ptr(), ptr::null(), &mut r_err) };
            if !r_err.is_null() {
                unsafe { g_error_free(r_err) };
            }
            if new_doc.is_null() {
                anyhow::bail!("Failed to reload saved PDF");
            }
            unsafe { g_object_unref(self.doc as *mut c_void) };
            self.doc = new_doc;
        }
        Ok(())
    }
}

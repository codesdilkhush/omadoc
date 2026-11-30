mod app_state;
mod assets;
mod backend;
mod cli;
mod ffi;
mod omarchy;
mod storage;
mod ui;

use assets::EmbeddedAssets;
use gpui::*;
use ui::OmadocApp;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Every command but `open` runs headless and exits before any window code.
    let initial_file = match cli::run(&args) {
        cli::Outcome::OpenWindow(file) => file,
        cli::Outcome::Exit(code) => std::process::exit(code),
    };

    // Avoid 4x MSAA intermediate swapchain textures to minimize GPU/RAM overhead.
    if std::env::var_os("ZED_PATH_SAMPLE_COUNT").is_none() {
        std::env::set_var("ZED_PATH_SAMPLE_COUNT", "1");
    }

    Application::new()
        .with_assets(EmbeddedAssets)
        .run(move |cx: &mut App| {
            let bounds = Bounds::centered(None, size(px(1100.0), px(780.0)), cx);
            let window_options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(720.0), px(520.0))),
                titlebar: Some(TitlebarOptions {
                    title: Some("Omadoc".into()),
                    appears_transparent: false,
                    traffic_light_position: None,
                }),
                app_id: Some("omadoc".into()),
                ..Default::default()
            };

            let handle = match cx.open_window(window_options, |_, cx| {
                cx.new(|cx| OmadocApp::new(initial_file, cx))
            }) {
                Ok(h) => h,
                Err(err) => {
                    eprintln!("Failed to open Omadoc window: {err}");
                    std::process::exit(1);
                }
            };

            let main_id = handle.window_id();
            cx.on_window_closed(move |cx| {
                if !cx.windows().iter().any(|w| w.window_id() == main_id) {
                    cx.quit();
                }
            })
            .detach();

            cx.activate(true);
        });
}

#[cfg(test)]
mod tests {
    use crate::app_state::{
        new_highlight_annotation, read_accent_from_toml, rendered_to_unrotated,
        unrotated_to_rendered, ThemeState,
    };
    use crate::backend::{DocumentEngine, NormRect};
    use std::io::Write;
    use std::path::PathBuf;

    fn write_test_zip(path: &PathBuf, entries: &[(&str, &[u8])]) {
        // Minimal valid ZIP writer (stored, uncompressed) for deterministic unit tests
        let mut data = Vec::new();
        let mut central = Vec::new();
        for (name, content) in entries {
            let offset = data.len() as u32;
            let crc = crc32(content);
            let name_bytes = name.as_bytes();
            // Local file header
            data.extend_from_slice(&0x04034b50u32.to_le_bytes());
            data.extend_from_slice(&20u16.to_le_bytes());
            data.extend_from_slice(&0u16.to_le_bytes());
            data.extend_from_slice(&0u16.to_le_bytes());
            data.extend_from_slice(&0u16.to_le_bytes());
            data.extend_from_slice(&0u16.to_le_bytes());
            data.extend_from_slice(&crc.to_le_bytes());
            data.extend_from_slice(&(content.len() as u32).to_le_bytes());
            data.extend_from_slice(&(content.len() as u32).to_le_bytes());
            data.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            data.extend_from_slice(&0u16.to_le_bytes());
            data.extend_from_slice(name_bytes);
            data.extend_from_slice(content);

            // Central directory header
            central.extend_from_slice(&0x02014b50u32.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&crc.to_le_bytes());
            central.extend_from_slice(&(content.len() as u32).to_le_bytes());
            central.extend_from_slice(&(content.len() as u32).to_le_bytes());
            central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u32.to_le_bytes());
            central.extend_from_slice(&offset.to_le_bytes());
            central.extend_from_slice(name_bytes);
        }
        let cd_offset = data.len() as u32;
        let cd_size = central.len() as u32;
        data.extend_from_slice(&central);
        // End of central directory
        data.extend_from_slice(&0x06054b50u32.to_le_bytes());
        data.extend_from_slice(&0u16.to_le_bytes());
        data.extend_from_slice(&0u16.to_le_bytes());
        data.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        data.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        data.extend_from_slice(&cd_size.to_le_bytes());
        data.extend_from_slice(&cd_offset.to_le_bytes());
        data.extend_from_slice(&0u16.to_le_bytes());
        let mut f = std::fs::File::create(path).unwrap();
        f.write_all(&data).unwrap();
    }

    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in bytes {
            crc ^= b as u32;
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }

    fn make_png(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(w, h, image::Rgba([255, 255, 255, 255]));
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    #[test]
    fn test_theme_and_rotation_roundtrip() {
        let tmp = std::env::temp_dir().join(format!("omadoc_theme_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp);
        let toml_path = tmp.join("colors.toml");
        std::fs::write(&toml_path, "accent = \"#336699\"\n").unwrap();
        assert_eq!(read_accent_from_toml(&toml_path), Some(0x336699));
        let ts = ThemeState::from_accent_and_radius(0x336699, 8.0);
        assert_eq!(ts.accent_foreground(), 0xFFFFFF);
        let _ = std::fs::remove_dir_all(&tmp);

        let r = NormRect {
            x: 0.1,
            y: 0.2,
            width: 0.3,
            height: 0.15,
        };
        for rot in [0, 90, 180, 270] {
            let u = rendered_to_unrotated(rot, r);
            let rt = unrotated_to_rendered(rot, u);
            assert!((rt.x - r.x).abs() < 1e-6);
            assert!((rt.y - r.y).abs() < 1e-6);
            assert!((rt.width - r.width).abs() < 1e-6);
            assert!((rt.height - r.height).abs() < 1e-6);
        }
        let hl = new_highlight_annotation(0, r, 90, "#ffe082");
        assert_eq!(hl.kind, "highlight");
    }

    #[test]
    fn test_comic_dotslash_and_natural_sort() {
        let tmp = std::env::temp_dir().join(format!("omadoc_cbz_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp);
        let cbz = tmp.join("sample.cbz");
        let png = make_png(200, 300);
        write_test_zip(
            &cbz,
            &[
                ("./page_10.png", &png),
                ("./page_2.png", &png),
                ("./ComicInfo.xml", b"<ComicInfo><Title>Test Manga</Title><Writer>Artist</Writer></ComicInfo>"),
            ],
        );

        let mut eng = DocumentEngine::new();
        assert!(eng.load(&cbz));
        assert_eq!(eng.page_count(), 2);
        assert_eq!(eng.title(), "Test Manga");
        assert_eq!(eng.author(), "Artist");
        assert_eq!(eng.search("page_2"), vec![0]);
        assert_eq!(eng.search("page_10"), vec![1]);
        let r90 = eng.render_page(0, 140.0, false, 90).unwrap();
        assert_eq!(r90.width, 300);
        assert_eq!(r90.height, 200);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_epub3_nav_and_search_highlights() {
        let tmp = std::env::temp_dir().join(format!("omadoc_epub_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp);
        let epub = tmp.join("sample.epub");
        let long_body: String = (0..60)
            .map(|i| format!("<p>Paragraph {i} with standard filler text to force pagination.</p>"))
            .collect::<Vec<_>>()
            .join("")
            + "<h2 id=\"part2\">Deep Anchor</h2><p>UniqueNeedleToken at the end.</p>";

        let ch1 = format!(
            "<html xmlns=\"http://www.w3.org/1999/xhtml\"><body><h1>Chapter 1</h1>{long_body}</body></html>"
        );
        write_test_zip(
            &epub,
            &[
                ("mimetype", b"application/epub+zip"),
                (
                    "META-INF/container.xml",
                    b"<container version=\"1.0\" xmlns=\"urn:oasis:names:tc:opendocument:xmlns:container\"><rootfiles><rootfile full-path=\"OEBPS/content.opf\" media-type=\"application/oebps-package+xml\"/></rootfiles></container>",
                ),
                (
                    "OEBPS/content.opf",
                    b"<package version=\"3.0\" xmlns=\"http://www.idpf.org/2007/opf\"><metadata xmlns:dc=\"http://purl.org/dc/elements/1.1/\"><dc:title>Rust EPUB</dc:title><dc:creator>One</dc:creator><dc:creator>Two</dc:creator></metadata><manifest><item id=\"nav\" href=\"nav.xhtml\" properties=\"nav\" media-type=\"application/xhtml+xml\"/><item id=\"ch1\" href=\"Text/Chapter%201.xhtml\" media-type=\"application/xhtml+xml\"/></manifest><spine><itemref idref=\"ch1\"/></spine></package>",
                ),
                (
                    "OEBPS/nav.xhtml",
                    b"<html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\"><body><nav epub:type=\"toc\"><ol><li><a href=\"Text/Chapter%201.xhtml\">Start</a><ol><li><a href=\"Text/Chapter%201.xhtml#part2\">Part Two</a></li></ol></li></ol></nav></body></html>",
                ),
                ("OEBPS/Text/Chapter 1.xhtml", ch1.as_bytes()),
            ],
        );

        let mut eng = DocumentEngine::new();
        assert!(eng.load(&epub));
        assert_eq!(eng.title(), "Rust EPUB");
        assert_eq!(eng.author(), "One, Two");
        assert!(eng.page_count() >= 2);
        let toc = eng.table_of_contents();
        assert_eq!(toc.len(), 2);
        assert_eq!(toc[0].page, Some(0));
        assert!(toc[1].page.unwrap() > 0);
        assert!(eng.search("xhtml").is_empty());
        let hits = eng.search("UniqueNeedleToken");
        assert_eq!(hits.len(), 1);
        assert!(hits[0] > 0);
        let hl = eng.search_highlights(hits[0], "UniqueNeedleToken");
        assert_eq!(hl.len(), 1);
        assert!(hl[0].width > 0.0 && hl[0].height > 0.0);
        let img = eng.render_page(hits[0], 140.0, true, 0).unwrap();
        assert!(img.width > 100 && img.height > 100);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_pdf_render_search_highlights_and_save() {
        let tmp = std::env::temp_dir().join(format!("omadoc_pdf_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp);
        let pdf_path = tmp.join("sample.pdf");

        // Build a minimal valid single-page PDF with searchable text
        let stream = b"BT /F1 18 Tf 72 720 Td (Omadoc Rust GPUI Test) Tj ET";
        let mut pdf = Vec::new();
        pdf.extend_from_slice(b"%PDF-1.4\n");
        let o1 = pdf.len();
        pdf.extend_from_slice(b"1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n");
        let o2 = pdf.len();
        pdf.extend_from_slice(b"2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n");
        let o3 = pdf.len();
        pdf.extend_from_slice(b"3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >> endobj\n");
        let o4 = pdf.len();
        pdf.extend_from_slice(b"4 0 obj << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> endobj\n");
        let o5 = pdf.len();
        pdf.extend_from_slice(format!("5 0 obj << /Length {} >> stream\n", stream.len()).as_bytes());
        pdf.extend_from_slice(stream);
        pdf.extend_from_slice(b"\nendstream endobj\n");
        let xref = pdf.len();
        pdf.extend_from_slice(b"xref\n0 6\n0000000000 65535 f \n");
        for off in [o1, o2, o3, o4, o5] {
            pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(format!("trailer << /Size 6 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes());
        std::fs::write(&pdf_path, &pdf).unwrap();

        let mut eng = DocumentEngine::new();
        assert!(eng.load(&pdf_path));
        assert_eq!(eng.page_count(), 1);
        assert_eq!(eng.search("GPUI"), vec![0]);
        let hl = eng.search_highlights(0, "GPUI");
        assert_eq!(hl.len(), 1);
        assert!(hl[0].y < 0.3 && hl[0].width > 0.0 && hl[0].height > 0.0);

        let rendered = eng.render_page(0, 140.0, true, 90).unwrap();
        assert!(rendered.width > rendered.height);

        let copy_path = tmp.join("copy.pdf");
        eng.save_copy(&copy_path).unwrap();
        assert!(copy_path.exists());
        eng.save_copy(&pdf_path).unwrap();
        assert_eq!(eng.page_count(), 1);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}

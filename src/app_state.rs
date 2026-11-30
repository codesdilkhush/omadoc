use crate::backend::NormRect;
use crate::omarchy;
use crate::palette::Palette;
use crate::storage;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug)]
pub struct ThemeState {
    pub accent: u32,
    pub accent_is_light: bool,
    pub radius: f32,
    pub palette: Palette,
}

impl Default for ThemeState {
    fn default() -> Self {
        Self::from_accent_and_radius(omarchy::FALLBACK_ACCENT, 0.0)
    }
}

impl ThemeState {
    pub fn from_accent_and_radius(accent: u32, radius: f32) -> Self {
        let r = ((accent >> 16) & 0xFF) as f64 / 255.0;
        let g = ((accent >> 8) & 0xFF) as f64 / 255.0;
        let b = (accent & 0xFF) as f64 / 255.0;
        let lin = |c: f64| {
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        let lum = 0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b);
        Self {
            accent,
            accent_is_light: lum > 0.179,
            radius,
            palette: Palette::default(),
        }
    }

    pub fn load_live() -> Self {
        let colors = omarchy::read_colors(&omarchy::theme_dir().join("colors.toml"));
        let accent = colors.get("accent").copied().unwrap_or(omarchy::FALLBACK_ACCENT);
        let radius = query_hyprland_rounding().unwrap_or(0.0);
        Self {
            palette: Palette::from_theme(&colors),
            ..Self::from_accent_and_radius(accent, radius)
        }
    }

    /// The corner radius for small elements (fields, chips, list rows), which
    /// would look swollen at a large window rounding. Zero stays zero, so
    /// Omarchy's default square corners stay square.
    pub fn small_radius(&self) -> f32 {
        self.radius.min(4.0)
    }

    pub fn accent_foreground(&self) -> u32 {
        if self.accent_is_light {
            0x000000
        } else {
            0xFFFFFF
        }
    }
}

fn query_hyprland_rounding() -> Option<f32> {
    if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_none() {
        return None;
    }
    let out = Command::new("hyprctl")
        .args(["-j", "getoption", "decoration:rounding"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    v.get("int").and_then(|n| n.as_f64()).map(|n| n.max(0.0) as f32)
}

/// The translation catalogs compiled into the binary, keyed by language code.
/// `en.json` lists every string the interface translates.
pub const CATALOGS: &[(&str, &str)] = &[
    ("en", include_str!("i18n/en.json")),
    ("da", include_str!("i18n/da.json")),
];

/// Follows the language picked in Omarchy, falling back per string from a
/// regional variant (`pt-BR`) to its base (`pt`) and then to the English text.
pub struct Translator {
    language: String,
    catalogs: Vec<HashMap<String, String>>,
}

impl Translator {
    pub fn load() -> Self {
        Self::for_language(&omarchy::current_language())
    }

    pub fn for_language(code: &str) -> Self {
        let catalogs = omarchy::language_chain(code)
            .iter()
            .filter_map(|c| CATALOGS.iter().find(|(lang, _)| *lang == c.as_str()))
            .map(|(_, raw)| serde_json::from_str(raw).unwrap_or_default())
            .collect();
        Self {
            language: code.to_string(),
            catalogs,
        }
    }

    pub fn language(&self) -> &str {
        &self.language
    }

    pub fn tr<'a>(&'a self, key: &'a str) -> &'a str {
        self.catalogs
            .iter()
            .find_map(|c| c.get(key))
            .map(|s| s.as_str())
            .unwrap_or(key)
    }

    /// Translates `key` and fills its `%1`, `%2`, … placeholders, so word
    /// order stays the translator's choice rather than being glued in code.
    pub fn tr_args(&self, key: &str, args: &[&str]) -> String {
        let mut text = self.tr(key).to_string();
        for (i, arg) in args.iter().enumerate().rev() {
            text = text.replace(&format!("%{}", i + 1), arg);
        }
        text
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HighlightAnnotation {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub page: usize,
    pub ux: f64,
    pub uy: f64,
    pub uw: f64,
    pub uh: f64,
    pub color: String,
    #[serde(default)]
    pub created: String,
}

pub fn rendered_to_unrotated(rotation: i32, r: NormRect) -> NormRect {
    let rot = ((rotation % 360) + 360) % 360;
    let (ux, uy, uw, uh) = match rot {
        90 => (r.y, 1.0 - r.x - r.width, r.height, r.width),
        180 => (1.0 - r.x - r.width, 1.0 - r.y - r.height, r.width, r.height),
        270 => (1.0 - r.y - r.height, r.x, r.height, r.width),
        _ => (r.x, r.y, r.width, r.height),
    };
    let cx = ux.clamp(0.0, 1.0);
    let cy = uy.clamp(0.0, 1.0);
    NormRect {
        x: cx,
        y: cy,
        width: uw.clamp(0.0, 1.0 - cx),
        height: uh.clamp(0.0, 1.0 - cy),
    }
}

pub fn unrotated_to_rendered(rotation: i32, u: NormRect) -> NormRect {
    let rot = ((rotation % 360) + 360) % 360;
    let (rx, ry, rw, rh) = match rot {
        90 => (1.0 - u.y - u.height, u.x, u.height, u.width),
        180 => (1.0 - u.x - u.width, 1.0 - u.y - u.height, u.width, u.height),
        270 => (u.y, 1.0 - u.x - u.width, u.height, u.width),
        _ => (u.x, u.y, u.width, u.height),
    };
    let cx = rx.clamp(0.0, 1.0);
    let cy = ry.clamp(0.0, 1.0);
    NormRect {
        x: cx,
        y: cy,
        width: rw.clamp(0.0, 1.0 - cx),
        height: rh.clamp(0.0, 1.0 - cy),
    }
}

pub fn annotation_file_for(doc_path: &Path) -> PathBuf {
    let target = std::fs::canonicalize(doc_path).unwrap_or_else(|_| doc_path.to_path_buf());
    let mut hasher = Sha256::new();
    hasher.update(target.to_string_lossy().as_bytes());
    let hash = hex::encode(hasher.finalize());
    let dir = storage::data_dir().join("annotations");
    let _ = std::fs::create_dir_all(&dir);
    dir.join(format!("{hash}.json"))
}

pub fn load_annotations(doc_path: &Path) -> Vec<HighlightAnnotation> {
    let p = annotation_file_for(doc_path);
    let Ok(bytes) = std::fs::read(p) else {
        return Vec::new();
    };
    let Ok(arr) = serde_json::from_slice::<Vec<HighlightAnnotation>>(&bytes) else {
        return Vec::new();
    };
    arr.into_iter().filter(|a| a.kind != "sticky").collect()
}

pub fn save_annotations(doc_path: &Path, items: &[HighlightAnnotation]) -> std::io::Result<()> {
    let json = serde_json::to_vec_pretty(items)?;
    storage::write_atomic(&annotation_file_for(doc_path), &json)
}

pub fn new_highlight_annotation(
    page: usize,
    rendered: NormRect,
    rotation: i32,
    color: &str,
) -> HighlightAnnotation {
    let u = rendered_to_unrotated(rotation, rendered);
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    HighlightAnnotation {
        id: format!("hl_{ms}_{}", std::process::id()),
        kind: "highlight".to_string(),
        page,
        ux: u.x,
        uy: u.y,
        uw: u.width,
        uh: u.height,
        color: color.to_string(),
        created: format!("{ms}"),
    }
}

pub fn load_recent_files() -> Vec<PathBuf> {
    storage::read_recent_files()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Recent files are a convenience, so failing to remember them is not worth
/// interrupting the user over.
pub fn save_recent_files(recents: &[PathBuf]) {
    if let Ok(json) = serde_json::to_vec_pretty(recents) {
        let _ = storage::write_atomic(&storage::recent_files_path(), &json);
    }
}

/// Where a document was left, so reopening it continues from there.
#[derive(Serialize, Deserialize)]
struct ReadingPosition {
    path: PathBuf,
    page: usize,
    /// The document's page count when it was read, for showing progress.
    /// Positions saved before this was recorded have 0.
    #[serde(default)]
    pages: usize,
}

/// How many documents' positions are remembered, most recently read first.
const REMEMBERED_POSITIONS: usize = 200;

fn read_positions() -> Vec<ReadingPosition> {
    std::fs::read(storage::reading_positions_path())
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn position_key(doc_path: &Path) -> PathBuf {
    std::fs::canonicalize(doc_path).unwrap_or_else(|_| doc_path.to_path_buf())
}

/// The page (counted from 0) `doc_path` was last left open at.
pub fn load_reading_page(doc_path: &Path) -> Option<usize> {
    let key = position_key(doc_path);
    read_positions()
        .into_iter()
        .find(|p| p.path == key)
        .map(|p| p.page)
}

/// For each of `docs`, the page it was left at and its page count, if known.
pub fn reading_progress(docs: &[PathBuf]) -> Vec<Option<(usize, usize)>> {
    let positions = read_positions();
    docs.iter()
        .map(|doc| {
            let key = position_key(doc);
            positions
                .iter()
                .find(|p| p.path == key)
                .map(|p| (p.page, p.pages))
        })
        .collect()
}

/// Remembers the page `doc_path` is open at, out of `pages`. Losing this is
/// harmless, so a failed write is not reported.
pub fn save_reading_page(doc_path: &Path, page: usize, pages: usize) {
    let key = position_key(doc_path);
    let mut positions = read_positions();
    positions.retain(|p| p.path != key);
    positions.insert(0, ReadingPosition { path: key, page, pages });
    positions.truncate(REMEMBERED_POSITIONS);
    if let Ok(json) = serde_json::to_vec(&positions) {
        let _ = storage::write_atomic(&storage::reading_positions_path(), &json);
    }
}

pub fn parse_hex_color(hex: &str) -> u32 {
    let s = hex.trim().trim_start_matches('#');
    if s.len() == 6 {
        u32::from_str_radix(s, 16).unwrap_or(0xffe082)
    } else {
        0xffe082
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// Every literal key passed to `.tr("…")` or `.tr_args("…", …)` in `source`.
    fn translated_keys(source: &str) -> BTreeSet<String> {
        let mut keys = BTreeSet::new();
        for marker in [".tr(", ".tr_args(", ".tip("] {
            let mut rest = source;
            while let Some(at) = rest.find(marker) {
                rest = &rest[at + marker.len()..];
                let Some(body) = rest.trim_start().strip_prefix('"') else {
                    continue;
                };
                let mut key = String::new();
                let mut chars = body.chars();
                while let Some(c) = chars.next() {
                    match c {
                        '\\' => key.extend(chars.next()),
                        '"' => break,
                        c => key.push(c),
                    }
                }
                keys.insert(key);
            }
        }
        keys
    }

    fn catalog(code: &str) -> HashMap<String, String> {
        let raw = CATALOGS.iter().find(|(c, _)| *c == code).unwrap().1;
        serde_json::from_str(raw).unwrap()
    }

    fn placeholders(text: &str) -> BTreeSet<String> {
        (1..=9)
            .map(|n| format!("%{n}"))
            .filter(|p| text.contains(p.as_str()))
            .collect()
    }

    #[test]
    fn every_interface_string_is_in_the_english_catalog() {
        let used = translated_keys(include_str!("ui.rs"));
        assert!(
            used.len() > 20,
            "the scan found too few strings to be right"
        );
        let en = catalog("en");
        let missing: Vec<_> = used.iter().filter(|k| !en.contains_key(*k)).collect();
        assert!(missing.is_empty(), "add these to i18n/en.json: {missing:?}");
    }

    #[test]
    fn catalogs_translate_only_english_strings_and_keep_placeholders() {
        let en = catalog("en");
        for (code, _) in CATALOGS {
            for (key, text) in catalog(code) {
                assert!(
                    en.contains_key(&key),
                    "{code}.json has a string en.json lacks: {key}"
                );
                assert_eq!(placeholders(&key), placeholders(&text), "{code}.json: {key}");
            }
        }
    }

    #[test]
    fn the_chosen_language_is_used_with_english_as_the_fallback() {
        let da = Translator::for_language("da");
        assert_eq!(da.tr("Next page"), "Næste side");
        assert_eq!(da.tr_args("%1 of %2", &["3", "7"]), "3 af 7");
        assert_eq!(
            Translator::for_language("da-DK").tr("Next page"),
            "Næste side"
        );
        let unknown = Translator::for_language("xx");
        assert_eq!(unknown.tr("Next page"), "Next page");
        assert_eq!(unknown.tr_args("%1 of %2", &["1", "2"]), "1 of 2");
    }

    #[test]
    fn small_elements_never_round_more_than_the_windows() {
        let radius = |r| ThemeState::from_accent_and_radius(0x336699, r).small_radius();
        assert_eq!(radius(0.0), 0.0);
        assert_eq!(radius(2.0), 2.0);
        assert_eq!(radius(12.0), 4.0);
    }
}

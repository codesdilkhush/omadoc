//! What omadoc reads from the Omarchy desktop: the theme palette, the chosen
//! language, and the events that say either of them (or Hyprland's rounding)
//! has changed. It deliberately depends on nothing but the standard library
//! and libc, so it can be tested without a window.

use std::collections::HashMap;
use std::ffi::CString;
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::os::fd::FromRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The accent Omarchy apps use when no theme is installed.
pub const FALLBACK_ACCENT: u32 = 0xFFD60A;

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

pub(crate) fn xdg_dir(var: &str, fallback: &str) -> PathBuf {
    match std::env::var_os(var) {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => home().join(fallback),
    }
}

/// The directory of the theme Omarchy currently has applied. A theme switch
/// replaces this symlink, so it must be resolved again on every read.
pub fn theme_dir() -> PathBuf {
    home().join(".local/state/omarchy/current/theme")
}

/// Omarchy's own configuration directory. omadoc reads it and never writes to it.
pub fn config_dir() -> PathBuf {
    xdg_dir("XDG_CONFIG_HOME", ".config").join("omarchy")
}

/// The file Setup > Language writes the chosen language code to.
pub fn language_file() -> PathBuf {
    config_dir().join("language")
}

/// Parses a theme's `colors.toml` into `key -> 0xRRGGBB`. Theme files write
/// colors quoted, bare, or followed by a comment, and all three are accepted.
/// Lines that are not a six-digit hex color are skipped rather than failing
/// the whole palette.
pub fn parse_colors(text: &str) -> HashMap<String, u32> {
    let mut colors = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('[') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim().trim_matches(|c| c == '"' || c == '\'');
        let value = value.trim();
        let value = match value.chars().next() {
            Some(q @ ('"' | '\'')) => value[1..].split(q).next().unwrap_or(""),
            _ => value.split_whitespace().next().unwrap_or(""),
        };
        let hex = value.trim().trim_start_matches('#');
        // Some themes add an alpha channel; the color itself is the first six digits.
        if (hex.len() == 6 || hex.len() == 8) && hex.chars().all(|c| c.is_ascii_hexdigit()) {
            if let Ok(rgb) = u32::from_str_radix(&hex[..6], 16) {
                colors.insert(key.to_string(), rgb);
            }
        }
    }
    colors
}

pub fn read_colors(path: &Path) -> HashMap<String, u32> {
    std::fs::read_to_string(path)
        .map(|text| parse_colors(&text))
        .unwrap_or_default()
}

/// Normalizes a language code the way Omarchy writes it (`pt-BR`, `da`),
/// accepting POSIX locales (`pt_BR.UTF-8`) too.
pub fn normalize_language(raw: &str) -> Option<String> {
    let code = raw
        .trim()
        .split(['.', '@'])
        .next()?
        .trim()
        .replace('_', "-");
    if code.is_empty() || code == "C" || code == "POSIX" {
        return None;
    }
    Some(code)
}

/// The language the user picked in Omarchy, else the session locale, else English.
pub fn current_language() -> String {
    std::fs::read_to_string(language_file())
        .ok()
        .and_then(|text| text.lines().next().and_then(normalize_language))
        .or_else(|| {
            std::env::var("LANG")
                .ok()
                .and_then(|l| normalize_language(&l))
        })
        .unwrap_or_else(|| "en".to_string())
}

/// The catalogs to try for a language, most specific first: `pt-BR` falls
/// back to `pt`, and anything not found falls back to the English key itself.
pub fn language_chain(code: &str) -> Vec<String> {
    let code = code.to_ascii_lowercase();
    let mut chain = vec![code.clone()];
    if let Some((base, _)) = code.split_once('-') {
        chain.push(base.to_string());
    }
    chain
}

/// True for the Hyprland socket2 event that is sent once new config values
/// (such as `decoration:rounding`) are in effect.
pub fn is_config_reloaded(event: &str) -> bool {
    event.trim_end() == "configreloaded" || event.starts_with("configreloaded>>")
}

// --- Watching for changes -------------------------------------------------

extern "C" {
    fn inotify_init1(flags: i32) -> i32;
    fn inotify_add_watch(fd: i32, path: *const std::os::raw::c_char, mask: u32) -> i32;
}

const IN_CLOEXEC: i32 = 0o2_000_000;
const IN_MODIFY: u32 = 0x002;
const IN_ATTRIB: u32 = 0x004;
const IN_CLOSE_WRITE: u32 = 0x008;
const IN_MOVED_FROM: u32 = 0x040;
const IN_MOVED_TO: u32 = 0x080;
const IN_CREATE: u32 = 0x100;
const IN_DELETE: u32 = 0x200;
const IN_DELETE_SELF: u32 = 0x400;
const IN_MOVE_SELF: u32 = 0x800;
const WATCH_MASK: u32 = IN_MODIFY
    | IN_ATTRIB
    | IN_CLOSE_WRITE
    | IN_MOVED_FROM
    | IN_MOVED_TO
    | IN_CREATE
    | IN_DELETE
    | IN_DELETE_SELF
    | IN_MOVE_SELF;

/// The directories to watch so that any change to `targets` is seen: each
/// target itself when it exists (a symlinked theme directory is followed to
/// the real one), and the nearest existing ancestor, which sees the target
/// being created, deleted, or swapped for another symlink. Watching the
/// nearest existing ancestor also means installing Omarchy later is noticed
/// without restarting omadoc.
pub fn watch_set(targets: &[PathBuf]) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut push = |p: PathBuf| {
        if !dirs.contains(&p) {
            dirs.push(p);
        }
    };
    for target in targets {
        if target.is_dir() {
            push(target.clone());
        }
        let mut ancestor = target.parent();
        while let Some(dir) = ancestor {
            if dir.is_dir() {
                push(dir.to_path_buf());
                break;
            }
            ancestor = dir.parent();
        }
    }
    dirs
}

/// Calls `notify` whenever anything under `targets` changes, from a thread of
/// its own, until `notify` returns false. Every event re-arms the watches from
/// scratch, because a theme switch replaces the very symlink being watched.
pub fn spawn_file_watcher(targets: Vec<PathBuf>, notify: impl Fn() -> bool + Send + 'static) {
    std::thread::Builder::new()
        .name("omadoc-watch".into())
        .spawn(move || loop {
            let fd = unsafe { inotify_init1(IN_CLOEXEC) };
            if fd < 0 {
                // Without inotify (an exhausted instance limit) the only way
                // left to notice a change is to look again now and then.
                std::thread::sleep(Duration::from_secs(5));
                if !notify() {
                    return;
                }
                continue;
            }
            // The File owns the descriptor and closes it when this pass ends.
            let mut events = unsafe { File::from_raw_fd(fd) };
            let mut armed = 0;
            for dir in watch_set(&targets) {
                if let Ok(path) = CString::new(dir.as_os_str().as_bytes()) {
                    if unsafe { inotify_add_watch(fd, path.as_ptr(), WATCH_MASK) } >= 0 {
                        armed += 1;
                    }
                }
            }
            if armed == 0 {
                drop(events);
                std::thread::sleep(Duration::from_secs(5));
                continue;
            }
            let mut buf = [0u8; 4096];
            match events.read(&mut buf) {
                Ok(n) if n > 0 => {
                    drop(events);
                    // A theme switch is a burst of file operations; let it
                    // settle so the palette is read once, complete.
                    std::thread::sleep(Duration::from_millis(150));
                    if !notify() {
                        return;
                    }
                }
                _ => {
                    drop(events);
                    std::thread::sleep(Duration::from_secs(1));
                }
            }
        })
        .ok();
}

fn hyprland_event_socket() -> Option<PathBuf> {
    let signature = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE")?;
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")?;
    Some(
        PathBuf::from(runtime)
            .join("hypr")
            .join(signature)
            .join(".socket2.sock"),
    )
}

/// Calls `notify` whenever Hyprland reloads its config, and again after the
/// event socket reconnects (anything may have changed while it was down),
/// until `notify` returns false. Does nothing outside Hyprland.
pub fn spawn_hyprland_listener(notify: impl Fn() -> bool + Send + 'static) {
    if let Some(socket) = hyprland_event_socket() {
        spawn_socket_listener(socket, notify);
    }
}

fn spawn_socket_listener(socket: PathBuf, notify: impl Fn() -> bool + Send + 'static) {
    std::thread::Builder::new()
        .name("omadoc-hyprland".into())
        .spawn(move || {
            let mut reconnecting = false;
            loop {
                if let Ok(stream) = UnixStream::connect(&socket) {
                    if reconnecting && !notify() {
                        return;
                    }
                    for line in BufReader::new(stream).lines() {
                        let Ok(line) = line else { break };
                        if is_config_reloaded(&line) && !notify() {
                            return;
                        }
                    }
                }
                reconnecting = true;
                std::thread::sleep(Duration::from_secs(2));
            }
        })
        .ok();
}

/// Starts every watcher omadoc needs; `notify` runs after any change to the
/// theme, the language, or Hyprland's config, and should return false once
/// nobody is listening any more.
pub fn watch_desktop(notify: impl Fn() -> bool + Clone + Send + 'static) {
    spawn_file_watcher(vec![theme_dir(), language_file()], notify.clone());
    spawn_hyprland_listener(notify);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("omadoc_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn colors_are_read_quoted_bare_and_with_comments() {
        let colors = parse_colors(
            "# Tokyo Night\n\
             accent = \"#7aa2f7\"\n\
             background = #1a1b26 # the window\n\
             foreground='#C0CAF5'\n\
             selection = \"#28344a\" # quoted with comment\n\
             cursor = \"#ff00ff80\"\n\
             name = \"tokyo night\"\n\
             [section]\n",
        );
        assert_eq!(colors.get("accent"), Some(&0x7aa2f7));
        assert_eq!(colors.get("background"), Some(&0x1a1b26));
        assert_eq!(colors.get("foreground"), Some(&0xc0caf5));
        assert_eq!(colors.get("selection"), Some(&0x28344a));
        assert_eq!(colors.get("cursor"), Some(&0xff00ff));
        assert_eq!(colors.get("name"), None);
    }

    #[test]
    fn language_codes_are_normalized() {
        assert_eq!(normalize_language("da\n").as_deref(), Some("da"));
        assert_eq!(normalize_language("pt_BR.UTF-8").as_deref(), Some("pt-BR"));
        assert_eq!(normalize_language("C"), None);
        assert_eq!(normalize_language("  "), None);
    }

    #[test]
    fn regional_languages_fall_back_to_their_base() {
        assert_eq!(language_chain("pt-BR"), vec!["pt-br", "pt"]);
        assert_eq!(language_chain("da"), vec!["da"]);
    }

    #[test]
    fn only_config_reloads_count() {
        assert!(is_config_reloaded("configreloaded>>"));
        assert!(is_config_reloaded("configreloaded"));
        assert!(!is_config_reloaded("activewindow>>foot,~"));
    }

    #[test]
    fn hyprland_reloads_and_reconnects_are_reported() {
        use std::io::Write;
        use std::os::unix::net::UnixListener;
        let root = temp_dir("hypr");
        let socket = root.join(".socket2.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let seen = Arc::new(AtomicUsize::new(0));
        let counter = seen.clone();
        spawn_socket_listener(socket, move || {
            counter.fetch_add(1, Ordering::SeqCst);
            true
        });
        let (mut first, _) = listener.accept().unwrap();
        first
            .write_all(b"activewindow>>foot,~\nconfigreloaded>>\nworkspace>>2\n")
            .unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(seen.load(Ordering::SeqCst), 1);

        // Hyprland restarting drops the socket; reconnecting asks again.
        drop(first);
        let (_second, _) = listener.accept().unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(seen.load(Ordering::SeqCst), 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_targets_are_watched_through_their_nearest_ancestor() {
        let root = temp_dir("watchset");
        let theme = root.join("state/omarchy/current/theme");
        let lang = root.join("config/omarchy/language");
        std::fs::create_dir_all(root.join("config/omarchy")).unwrap();
        let dirs = watch_set(&[theme.clone(), lang]);
        assert_eq!(dirs, vec![root.clone(), root.join("config/omarchy")]);

        std::fs::create_dir_all(&theme).unwrap();
        let dirs = watch_set(&[theme.clone()]);
        assert_eq!(
            dirs,
            vec![theme.clone(), theme.parent().unwrap().to_path_buf()]
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_theme_switch_is_noticed_and_the_watch_rearms() {
        let root = temp_dir("watcher");
        let themes = root.join("themes");
        for (name, accent) in [("one", "#111111"), ("two", "#222222")] {
            std::fs::create_dir_all(themes.join(name)).unwrap();
            std::fs::write(
                themes.join(name).join("colors.toml"),
                format!("accent = \"{accent}\"\n"),
            )
            .unwrap();
        }
        let current = root.join("current");
        std::fs::create_dir_all(&current).unwrap();
        let link = current.join("theme");
        std::os::unix::fs::symlink(themes.join("one"), &link).unwrap();

        let seen = Arc::new(AtomicUsize::new(0));
        let counter = seen.clone();
        spawn_file_watcher(vec![link.clone()], move || {
            counter.fetch_add(1, Ordering::SeqCst);
            true
        });
        let wait_for = |n: usize| {
            for _ in 0..60 {
                if seen.load(Ordering::SeqCst) >= n {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            false
        };
        std::thread::sleep(Duration::from_millis(200));

        // Switch themes the way Omarchy does: replace the symlink.
        let tmp = current.join("theme.new");
        std::os::unix::fs::symlink(themes.join("two"), &tmp).unwrap();
        std::fs::rename(&tmp, &link).unwrap();
        assert!(wait_for(1), "the symlink swap was not noticed");
        assert_eq!(
            read_colors(&link.join("colors.toml")).get("accent"),
            Some(&0x222222)
        );

        // After re-arming, an edit inside the new theme is seen too.
        std::thread::sleep(Duration::from_millis(300));
        let before = seen.load(Ordering::SeqCst);
        std::fs::write(themes.join("two/colors.toml"), "accent = \"#333333\"\n").unwrap();
        assert!(
            wait_for(before + 1),
            "an edit after the switch was not noticed"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}

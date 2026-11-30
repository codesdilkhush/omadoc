//! The command line. Everything except `open` works without a display, so
//! scripts and coding agents can read documents through omadoc: each command
//! takes `--json`, prints results on stdout and errors on stderr, and exits 0
//! on success or 1 on failure.

use crate::backend::DocumentEngine;
use std::path::{Path, PathBuf};

const USAGE: &str = "\
Usage: omadoc [FILE]
       omadoc open [FILE]
       omadoc info FILE [--json]
       omadoc toc FILE [--json]
       omadoc search FILE QUERY [--json]
       omadoc skill install [--dir DIR]
       omadoc skill show

Reads PDF, EPUB, and comic books (CBZ, CBR, CBT, CB7).
Page numbers start at 1. Without a command, opens FILE in the viewer.

  -h, --help       show this help
  -V, --version    show the version
";

const AGENT_SKILL: &str = include_str!("agent-skill.md");

/// What `main` should do once the command line has been handled.
pub enum Outcome {
    OpenWindow(Option<PathBuf>),
    Exit(i32),
}

#[derive(Debug, PartialEq)]
enum Command {
    Help,
    Version,
    Open(Option<PathBuf>),
    Info {
        file: PathBuf,
        json: bool,
    },
    Toc {
        file: PathBuf,
        json: bool,
    },
    Search {
        file: PathBuf,
        query: String,
        json: bool,
    },
    SkillInstall {
        dir: Option<PathBuf>,
    },
    SkillShow,
}

fn parse(args: &[String]) -> Result<Command, String> {
    let json = args.iter().any(|a| a == "--json");
    let rest: Vec<&str> = args
        .iter()
        .map(String::as_str)
        .filter(|a| *a != "--json")
        .collect();
    let file = |i: usize, cmd: &str| {
        rest.get(i)
            .map(PathBuf::from)
            .ok_or_else(|| format!("{cmd} needs a FILE"))
    };
    match rest.as_slice() {
        [] => Ok(Command::Open(None)),
        ["-h" | "--help" | "help", ..] => Ok(Command::Help),
        ["-V" | "--version", ..] => Ok(Command::Version),
        ["open"] => Ok(Command::Open(None)),
        ["open", path] => Ok(Command::Open(Some(PathBuf::from(path)))),
        ["info", ..] => Ok(Command::Info {
            file: file(1, "info")?,
            json,
        }),
        ["toc", ..] => Ok(Command::Toc {
            file: file(1, "toc")?,
            json,
        }),
        ["search", _, query @ ..] if !query.is_empty() => Ok(Command::Search {
            file: file(1, "search")?,
            query: query.join(" "),
            json,
        }),
        ["search", ..] => Err("search needs a FILE and a QUERY".into()),
        ["skill", "install"] => Ok(Command::SkillInstall { dir: None }),
        ["skill", "install", "--dir", dir] => Ok(Command::SkillInstall {
            dir: Some(PathBuf::from(dir)),
        }),
        ["skill", "show"] => Ok(Command::SkillShow),
        ["skill", ..] => Err("skill takes `install [--dir DIR]` or `show`".into()),
        [flag, ..] if flag.starts_with('-') => Err(format!("unknown option {flag}")),
        [path] => Ok(Command::Open(Some(PathBuf::from(path)))),
        [_, extra, ..] => Err(format!("unexpected argument {extra}")),
    }
}

/// Handles `args` (without the program name) and says whether to open the window.
pub fn run(args: &[String]) -> Outcome {
    let command = match parse(args) {
        Ok(command) => command,
        Err(message) => {
            eprintln!("omadoc: {message}\n\n{USAGE}");
            return Outcome::Exit(1);
        }
    };
    let result = match command {
        Command::Open(file) => return Outcome::OpenWindow(file),
        Command::Help => {
            print!("{USAGE}");
            Ok(())
        }
        Command::Version => {
            println!("omadoc {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Command::Info { file, json } => load(&file).map(|engine| print_info(&engine, &file, json)),
        Command::Toc { file, json } => load(&file).map(|engine| print_toc(&engine, json)),
        Command::Search { file, query, json } => {
            load(&file).map(|mut engine| print_search(&mut engine, &query, json))
        }
        Command::SkillInstall { dir } => install_skill(dir),
        Command::SkillShow => {
            print!("{AGENT_SKILL}");
            Ok(())
        }
    };
    match result {
        Ok(()) => Outcome::Exit(0),
        Err(message) => {
            eprintln!("omadoc: {message}");
            Outcome::Exit(1)
        }
    }
}

fn load(file: &Path) -> Result<DocumentEngine, String> {
    if !file.is_file() {
        return Err(format!("no such file: {}", file.display()));
    }
    let mut engine = DocumentEngine::new();
    if engine.load(file) {
        Ok(engine)
    } else {
        Err(format!(
            "not a document omadoc can read: {}",
            file.display()
        ))
    }
}

fn print_info(engine: &DocumentEngine, file: &Path, json: bool) {
    let path = file.to_string_lossy();
    if json {
        println!(
            "{{\"file\":{},\"title\":{},\"author\":{},\"pages\":{}}}",
            json_string(&path),
            json_string(engine.title()),
            json_string(engine.author()),
            engine.page_count()
        );
    } else {
        println!("File:   {path}");
        println!("Title:  {}", engine.title());
        println!("Author: {}", engine.author());
        println!("Pages:  {}", engine.page_count());
    }
}

fn print_toc(engine: &DocumentEngine, json: bool) {
    let toc = engine.table_of_contents();
    if json {
        let entries: Vec<String> = toc
            .iter()
            .map(|e| {
                let page = e.page.map_or("null".to_string(), |p| (p + 1).to_string());
                format!(
                    "{{\"title\":{},\"depth\":{},\"page\":{page}}}",
                    json_string(&e.title),
                    e.depth
                )
            })
            .collect();
        println!("[{}]", entries.join(","));
    } else {
        for e in toc {
            let page = e.page.map_or(String::new(), |p| format!("  {}", p + 1));
            println!("{}{}{page}", "  ".repeat(e.depth), e.title);
        }
    }
}

fn print_search(engine: &mut DocumentEngine, query: &str, json: bool) {
    let pages: Vec<usize> = engine.search(query).into_iter().map(|p| p + 1).collect();
    if json {
        let list: Vec<String> = pages.iter().map(usize::to_string).collect();
        println!(
            "{{\"query\":{},\"pages\":[{}]}}",
            json_string(query),
            list.join(",")
        );
    } else if pages.is_empty() {
        println!("No matches");
    } else {
        for page in pages {
            println!("Page {page}");
        }
    }
}

/// Installs the agent skill bundled in the binary, by default where coding
/// agents look for skills (`~/.agents/skills/omadoc/SKILL.md`).
fn install_skill(dir: Option<PathBuf>) -> Result<(), String> {
    let dir = dir.unwrap_or_else(|| {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default()
            .join(".agents/skills/omadoc")
    });
    let target = dir.join("SKILL.md");
    crate::storage::write_atomic(&target, AGENT_SKILL.as_bytes())
        .map_err(|e| format!("could not write {}: {e}", target.display()))?;
    println!("Installed {}", target.display());
    Ok(())
}

/// A JSON string literal for `text`.
fn json_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_bare_file_or_open_starts_the_viewer() {
        assert_eq!(parse(&args(&[])), Ok(Command::Open(None)));
        assert_eq!(
            parse(&args(&["book.epub"])),
            Ok(Command::Open(Some("book.epub".into())))
        );
        assert_eq!(
            parse(&args(&["open", "a.pdf"])),
            Ok(Command::Open(Some("a.pdf".into())))
        );
    }

    #[test]
    fn commands_take_json_anywhere() {
        assert_eq!(
            parse(&args(&["--json", "info", "a.pdf"])),
            Ok(Command::Info {
                file: "a.pdf".into(),
                json: true
            })
        );
        assert_eq!(
            parse(&args(&["search", "a.pdf", "rust", "gpui", "--json"])),
            Ok(Command::Search {
                file: "a.pdf".into(),
                query: "rust gpui".into(),
                json: true
            })
        );
        assert_eq!(
            parse(&args(&["toc", "a.pdf"])),
            Ok(Command::Toc {
                file: "a.pdf".into(),
                json: false
            })
        );
    }

    #[test]
    fn mistakes_are_reported_not_guessed_at() {
        assert!(parse(&args(&["info"])).is_err());
        assert!(parse(&args(&["search", "a.pdf"])).is_err());
        assert!(parse(&args(&["--frobnicate"])).is_err());
        assert!(parse(&args(&["a.pdf", "b.pdf"])).is_err());
        assert!(parse(&args(&["skill", "remove"])).is_err());
        assert_eq!(parse(&args(&["--version"])), Ok(Command::Version));
        assert_eq!(parse(&args(&["-h"])), Ok(Command::Help));
    }

    #[test]
    fn json_strings_are_escaped() {
        assert_eq!(
            json_string("a \"b\"\\\n\u{1}"),
            "\"a \\\"b\\\"\\\\\\n\\u0001\""
        );
        assert_eq!(json_string("Ærø"), "\"Ærø\"");
    }

    #[test]
    fn the_skill_installs_where_asked() {
        let dir = std::env::temp_dir().join(format!("omadoc_skill_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        install_skill(Some(dir.clone())).unwrap();
        let written = std::fs::read_to_string(dir.join("SKILL.md")).unwrap();
        assert!(written.starts_with("---\nname: omadoc\n"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

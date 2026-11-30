# Omadoc

Fast, minimal document viewer for Omarchy: PDF, EPUB, and comic books (CBZ, CBR, CBT, CB7), built with Rust and GPUI.

- Keyboard first: every action has a key, and `?` lists them all
- Follows the Omarchy theme accent, window rounding, and language live, without a restart
- Night (inverted) reading mode, rotation, fit to width or page
- Table of contents and full-text search with highlighted matches
- Area highlights, kept beside the document so the original file is never changed
- A command line that reads documents without a window, for scripts and agents

## Keyboard shortcuts

| Key | Action |
|---|---|
| `Space`, `J`, `→`, `PgDn` | Next page |
| `Shift+Space`, `K`, `←`, `PgUp` | Previous page |
| `↑` / `↓` | Scroll the page |
| `Home` / `End` | First / last page |
| `+` / `-` / `0` | Zoom in / out / 100% |
| `W` / `P` | Fit to width / page |
| `R` / `Shift+R` | Rotate clockwise / anticlockwise |
| `D` | Night reading mode |
| `H` / `V` | Highlight an area / pan |
| `T` | Table of contents |
| `/` | Find in document |
| `N` / `Shift+N` | Next / previous match |
| `Ctrl+O`, `O` | Open a document |
| `Ctrl+S` | Save a copy |
| `?` | Show all shortcuts |
| `Esc` | Close the open panel |
| `Q` | Quit |

## Command line

```bash
omadoc [FILE]                      # open the viewer
omadoc info FILE [--json]          # title, author, page count
omadoc toc FILE [--json]           # table of contents
omadoc search FILE QUERY [--json]  # pages containing QUERY
omadoc skill install               # teach coding agents to use the commands above
```

Page numbers start at 1. Commands exit 0 on success and 1 on failure, with the reason on stderr.

## Where omadoc keeps things

| What | Where |
|---|---|
| Highlights | `~/.local/share/omadoc/annotations/` |
| Recent files | `~/.local/state/omadoc/recent.json` |

omadoc reads Omarchy's theme (`~/.local/state/omarchy/current/theme`) and language (`~/.config/omarchy/language`) but never writes to Omarchy's configuration.

## Build

Needs `rust`, `poppler-glib`, `libarchive`, `cairo`, and `pango`.

```bash
bin/build     # release binary in build/omadoc
bin/test      # cargo test
bin/install   # build and install the Arch package, so it shows in the app launcher
```

## Releases

GitHub Actions (`.github/workflows/ci.yml`) builds and tests every pull request and every push to `main` on Arch Linux. Each push to `main` then publishes a release with the Arch package, a binary tarball, and `SHA256SUMS`:

- **Stable**: the first push of a new version publishes `v<version>`. Bump it with `bin/release 0.3.0` (updates `Cargo.toml`, `Cargo.lock`, and the PKGBUILD, and commits), then `git push origin main`.
- **Nightly**: any other push replaces the `nightly` prerelease with a build of the latest `main`.

Install a downloaded release with `sudo pacman -U omadoc-*.pkg.tar.zst`.

# Omadoc

**A calm, fast place to read on Omarchy.** Open a PDF, an ebook, or a comic and it's on screen right away, in a window that looks like the rest of your desktop and stays out of your way.

Omadoc is a keyboard-first document viewer for [Omarchy](https://omarchy.org). It opens PDFs, EPUB ebooks, and comic and manga archives (CBZ, CBR, CBT, CB7). It takes on your theme's accent color, your window corners, and your language, and changes with them the moment you switch. No toolbars to dig through, no accounts, and no cloud: your documents and notes stay on your computer.

## What you can do

- **Read anything on your shelf.** PDFs, EPUB ebooks, and comic and manga archives all open in the same viewer.
- **Move without the mouse.** Page through with `Space`, jump to the start or end, zoom, fit to width or page, rotate. Press `?` at any time to see every shortcut, or `Tab` to step through the buttons.
- **Read at night.** Press `D` and the page turns dark, in your theme's own colors rather than harsh black and white.
- **Just the page.** Press `F` for focus mode: the controls disappear until you press `F` or `Esc` again. A thin line along the top always shows how far through you are.
- **Find your way around.** Open the table of contents with `T`, or search the whole document with `/` and step through the matches, which are highlighted on the page.
- **Mark what matters.** Press `H` and drag over a passage to highlight it in one of five colors. Highlights come back the next time you open the document.
- **Pick up where you left off.** Every document reopens at the page you were on. Your last eight documents wait on the start screen with their covers and how far you've read.
- **Fits your desktop.** Omadoc takes its colors from your Omarchy theme, light or dark, rounds its corners only when your windows are rounded, and speaks your language (English and Danish so far).

## Install

Omadoc runs on Omarchy and other Arch Linux systems (x86_64).

### From a release (recommended)

Download the latest package and install it with one command:

```bash
cd ~/Downloads
gh release download --repo codesdilkhush/omadoc --pattern 'omadoc-[0-9]*.pkg.tar.zst'
sudo pacman -U omadoc-*.pkg.tar.zst
```

No `gh`? Open the [latest release](https://github.com/codesdilkhush/omadoc/releases/latest), download the file ending in `.pkg.tar.zst` (not the `-debug` one), and run `sudo pacman -U` on it.

`pacman` installs everything Omadoc needs alongside it. Omadoc then appears in the app launcher (`Super + Space`).

Want the newest changes before they reach a release? The [nightly build](https://github.com/codesdilkhush/omadoc/releases/tag/nightly) is rebuilt every time `main` changes. It installs the same way, but expect the occasional rough edge.

### From source

```bash
sudo pacman -S --needed git rust poppler-glib libarchive cairo pango
git clone https://github.com/codesdilkhush/omadoc.git
cd omadoc
bin/install
```

`bin/install` builds Omadoc and installs it as a regular package, so it shows up in the app launcher and can be removed with `pacman`.

### Make Omadoc your default reader

So that double-clicking a PDF, ebook, or comic in your file manager opens Omadoc:

```bash
xdg-mime default omadoc.desktop application/pdf application/epub+zip \
  application/vnd.comicbook+zip application/vnd.comicbook-rar \
  application/x-cbz application/x-cbr application/x-cbt application/x-cb7
```

## Getting started

Open a document any of these ways:

- Launch **Omadoc** from the app launcher (`Super + Space`), then press `O` to pick a file
- Drag a file from your file manager onto the Omadoc window
- Choose one of your recent documents on the start screen
- From a terminal: `omadoc ~/Books/novel.epub`

Then just read: `Space` turns the page, `Shift+Space` goes back, and `?` shows everything else. Rest the pointer on any button to see what it does and its shortcut.

### Tips

- **Read with the mouse:** keep scrolling past the bottom of a page to turn to the next one (and past the top to go back). Hold `Ctrl` while scrolling to zoom.
- **Jump to a page:** click the page number at the bottom of the window, type the page, and press `Enter`.
- **Set an exact zoom:** click the zoom percentage at the top, type a value, and press `Enter`.
- **Remove a highlight:** hover over it and click the small ✕. The menu (⋮) can also clear every highlight on the page or in the whole document.
- **Know where you are:** the header shows the chapter you're in next to the title, and the contents sidebar (`T`) highlights it.
- **Rotate a page:** press `R` (or `Shift+R`), or use the menu (⋮).
- **Keep a copy:** `Ctrl+S` saves a copy of the document wherever you choose. Omadoc never changes your original file.

## Keyboard shortcuts

| Key | Action |
|---|---|
| `Space`, `J`, `→`, `Page Down` | Next page |
| `Shift+Space`, `K`, `←`, `Page Up` | Previous page |
| `↑` / `↓` | Scroll within the page |
| `Home` / `End` | First / last page |
| `+` / `-` / `0` | Zoom in / zoom out / actual size |
| `Ctrl` + scroll | Zoom with the mouse |
| `W` / `P` | Fit to width / fit the whole page |
| `R` / `Shift+R` | Rotate clockwise / anticlockwise |
| `D` | Night reading mode |
| `F` | Focus mode (hide the controls) |
| `T` | Table of contents |
| `/` | Search the document |
| `N` / `Shift+N` | Next / previous search match |
| `H` | Highlighter (drag over the page) |
| `V` | Back to the normal pointer |
| `O` or `Ctrl+O` | Open a document |
| `Ctrl+S` | Save a copy |
| `Ctrl+W` | Close the current document |
| `?` | Show all shortcuts |
| `Tab` / `Shift+Tab`, then `Enter` | Move between buttons and press one |
| `Esc` | Close whatever is open (search, menu, help) |
| `Q` | Quit |

## Your documents and notes

Everything stays on your computer. Omadoc doesn't connect to the internet.

- **Your files are never modified.** Highlights are stored separately, not written into the document, and "Save a copy" always writes a new file.
- **Highlights** are kept in `~/.local/share/omadoc/annotations/`, one small file per document. They're tied to the document's location, so moving or renaming a file starts it with no highlights. When you save a copy, its highlights come with it. Because they live in Omadoc rather than in the file, other apps won't show them.
- **Where you stopped reading** is remembered in `~/.local/state/omadoc/positions.json`, for the 200 documents you read most recently.
- **Recent documents** are listed in `~/.local/state/omadoc/recent.json`. To clear the list, click the ✕ next to *Recent Documents* on the start screen.

Omadoc reads your Omarchy theme and language but never changes any Omarchy setting.

## Updating and removing

To update, install the newer package the same way you installed the first one; `pacman -U` replaces the old version.

To remove Omadoc:

```bash
sudo pacman -R omadoc
rm -rf ~/.local/share/omadoc ~/.local/state/omadoc   # optional: also delete highlights and history
```

## Troubleshooting

**A document won't open.** Run `omadoc info path/to/file` in a terminal: it says why (file missing, or not a format Omadoc can read). Ebooks with DRM copy protection can't be opened.

**The colors or language didn't change.** Omadoc follows changes as they happen. If it didn't, close and reopen the window and it reads your current theme and language.

**Something else is wrong.** [Open an issue](https://github.com/codesdilkhush/omadoc/issues) with what you did, what you expected, and the output of `omadoc --version`.

## For scripts and AI agents

Omadoc can read documents without opening a window, which is handy in scripts or for coding agents:

```bash
omadoc info book.pdf                 # title, author, and page count
omadoc toc book.pdf                  # table of contents
omadoc search book.pdf "photosynthesis"   # which pages mention it
```

Add `--json` to any of them for machine-readable output. Page numbers start at 1. `omadoc skill install` teaches coding agents (Claude Code and others that read `~/.agents/skills`) how to use these commands. See `omadoc --help` for the full list.

## For developers

Omadoc is written in Rust with GPUI (the UI framework behind the Zed editor) and uses Poppler for PDFs, libarchive for comics, and Pango for ebooks.

```bash
bin/build     # release build in build/omadoc
bin/test      # run the tests
bin/install   # build and install the Arch package
```

Every pull request is built and tested on Arch Linux by GitHub Actions. Every push to `main` publishes a release:

- **Stable:** the first push of a new version publishes `v<version>`. Bump the version with `bin/release 0.3.0` (it updates `Cargo.toml`, `Cargo.lock`, and the PKGBUILD together and commits), then `git push origin main`.
- **Nightly:** any other push replaces the `nightly` prerelease with a build of the latest `main`.

Translations live in `src/i18n/`. `en.json` lists every string in the interface; to add a language, copy it to `<code>.json` (for example `de.json`), translate the values, and add the file to `CATALOGS` in `src/app_state.rs`.

## License

[MIT](LICENSE) © 2026 Dilkhush Kumar

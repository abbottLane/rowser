<p align="center">
  <img src="assets/logo.png" alt="Rowser Logo" width="144" />
</p>

<h1 align="center">Rowser</h1>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-00f0ff.svg" alt="MIT License" /></a>
  <a href="https://github.com/abbottLane/rowser/actions/workflows/ci.yml"><img src="https://github.com/abbottLane/rowser/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
</p>

<p align="center">
  A fast, Chromium-based desktop browser built in <strong>Rust</strong> (<code>cef-rs</code> + CEF Views) with persistent left-side nested tab folders, Cyberpunk Winamp skins, a live system-audio FFT visualizer, and a compact free-moving Window-in-Window (PiP) Mini Deck.
</p>

<p align="center">
  <img src="assets/screenshot.png" alt="Rowser UI Screenshot" width="100%" />
</p>

## Features

- **Real Chromium Engine**: Full GPU-accelerated Chromium 156 rendering, WebGL, DevTools (in-process on macOS with right-click **Inspect**; opt-in loopback inspector via `--devtools` on Linux), cookies, OAuth/SSO popup support, and persistent site storage via CEF Views (`RuntimeStyle::ALLOY`).
- **Live Audio FFT Visualizer & Now-Playing LCD**:
  - Real-time 24-band logarithmic FFT spectrum analyzer and zero-crossing-aligned oscilloscope driven by live system audio (`parec` PipeWire/PulseAudio `@DEFAULT_MONITOR@` on Linux) — dances automatically to **Spotify, YouTube, YouTube Music, Twitch, X**, or any playing audio with zero API keys or logins.
  - Queries MPRIS D-Bus (`org.mpris.MediaPlayer2.*`) to display `♪ SPOTIFY :: Artist — Track` or `♪ YOUTUBE :: Video Title` in the Winamp LCD ticker, falling back to your active tab title when paused.
  - Click the visualizer canvas to cycle **`BARS`** -> **`WAVE`** -> **`OFF`**.
- **Free-Moving Window-in-Window (PiP Mini Deck)**:
  - Automatically floats playing `<video>` tabs (**YouTube, X, Twitch, Netflix, Vimeo**, or any HTML5 video) into a compact in-browser floating Mini Deck (`CefWindow::add_overlay_view` with `DockingMode::CUSTOM`) the instant you switch tabs — zero video reload and never tiled by window managers like Hyprland.
  - Grab the dotted drag bar to move it freely anywhere inside the window, double-click the bar to dock back, or use the Play/Pause, Mute, Full-Bleed Video Focus, S/M/L size (`272×179`, `336×215`, `448×278`), and 4-corner snap (`↘` `↙` `↖` `↗`) buttons.
- **Cyberpunk Winamp Skin Engine & Dedicated Settings (`rowser://settings`)**:
  - 4 hot-swappable skin cartridges (`NEON DECK`, `WINAMP 2099`, `KURO GOLD`, `GHOST MATRIX`) configured in **`rowser://settings`** (gear icon or `Ctrl+,` / `Cmd+,`) alongside sidebar width/visibility, Auto-PiP corner & size presets, search engine presets/custom template, and background tab hibernation.
- **Persistent Left-Side Nested Tab Folders**:
  - Top-level folders and **nested subfolders** with custom color accents, drag-and-drop tab/folder reordering, inline creation & double-click renaming, right-click context menus, live search/filter, pinned tabs, undo-close (`Ctrl+Shift+T`), and collapsible sidebar (`Ctrl+B`).
  - Atomic crash-safe persistence (`workspace.json` + `.bak` recovery) via a dedicated coalesced background worker thread, plus lazy tab restoration and on-demand background tab hibernation.

---

## Terminal tabs and browser context

Click **+ Terminal** for a login shell in the active tab's sidebar folder, or right-click a folder and choose **New Terminal in Folder**. Rename, drag, pin and switch terminals like other tabs. The folder organizes tabs; it is not a filesystem path. Shells start in your home directory, or inherit the active terminal's last observed directory. Use `cd` to enter a project.

Rowser uses your OS account's default shell as an interactive login shell, even if the browser was launched from a different shell. Zsh loads your normal `.zshrc`, so Oh My Zsh themes, plugins and aliases work without a separate setup. Rowser does not source or modify your dotfiles itself.

When launched from Ghostty, or from the desktop with a Ghostty config present, Rowser asks Ghostty for its resolved colors, font and cursor settings as each shell starts. Installed Nerd Fonts are used as fallbacks for prompt symbols. Ghostty's bundled fonts aren't necessarily available to Rowser. If Ghostty isn't available, Rowser keeps its built-in terminal palette. Start a new shell to pick up theme changes.

Switching tabs or sleeping background pages leaves jobs running. Closing a terminal ends its PTY. **Reopen** and workspace restore start a fresh shell in the last recorded directory, not the old process. Rowser does not save terminal output or replay commands; normal shell history settings still apply.

### Let an agent read a web page

1. Select text in a browser tab, then switch to a terminal.
2. Click **Browser access**. Choose the last web tab, the terminal's direct folder (or Unfiled), or all web tabs. Access starts **off** and can be revoked with **Stop sharing**. A single-page grant is tied to that tab and URL. Folder grants follow direct membership and end if the terminal moves to another folder. New shells always start with sharing off.
3. In the terminal, try `rowser selection`, or tell a shell-capable agent: *Run `rowser selection` and compare the selected error with the current checkout.* No agent-specific plugin is required. If your shell replaces `PATH`, use `"$ROWSER_CLI"` instead of `rowser`.

```sh
rowser tabs            # JSON: shared HTTP(S) tab IDs, titles, URLs and load state
rowser selection       # selected text in the last web tab (up to 16k characters)
rowser read tab_abc    # selection and page text (up to 64k characters) for a shared ID
```

Both `read` and `selection` accept an optional ID. Without one they use the single shared page or the most recently viewed web tab if it is in scope. Open sleeping pages before reading them. Reads use the main document, not screenshots, cookies or browser storage. The bridge does not navigate, click, type or execute agent-provided scripts.

**Trust boundary:** sharing applies to programs in this shell, not just a specific agent. Page text and URLs can contain private data or misleading instructions. Grant only what the agent needs. The per-terminal Unix socket is local to your OS account; this is not a sandbox for local processes. A shell has your normal computer permissions, and an agent may send what it reads to its provider. Revocation cannot recall data already read.

The terminal UI bundles the MIT-licensed `@xterm/xterm` 6.0.0 and `@xterm/addon-fit` 0.11.0 distributions in `src/ui/vendor/` with their licenses. No CDN or npm installation is needed at runtime.

## Building on Linux

### Prerequisites

- **Rust** (stable, edition 2024 — via `rustup` or `mise`, see `mise.toml`)
- **CMake**, **Ninja**, and a **C++20 compiler** (`gcc` or `clang`) for building CEF's `libcef_dll_wrapper`
- **Audio visualizer (optional)**: `parec` (from `libpulse` / `pipewire-pulse`) and `busctl` (`systemd`) for live system audio FFT + MPRIS track metadata

On Arch Linux / Omarchy:
```bash
sudo pacman -S --needed base-devel cmake ninja clang libpulse
```

On Debian / Ubuntu:
```bash
sudo apt install build-essential cmake ninja-build clang pulseaudio-utils
```

### Option A: Quick Build (Stock CEF — VP8/VP9/AV1/Opus)

`cef-dll-sys` automatically downloads the pinned CEF `156.0.30` binary distribution into `$CEF_PATH` on first build:

```bash
export CEF_PATH="$HOME/.local/share/cef"
cargo build --release
./run.sh
```

> **Note:** Official CEF binaries from Spotify's CDN exclude patented codecs (`H.264/avc1` and `AAC/mp4a`), so WebM/VP9/AV1 sites like YouTube work out of the box while MP4/HLS timelines like X require Option B below.

### Option B: Full Media Codecs Build (H.264 + AAC + MP3 + VA-API Hardware Decode)

To play H.264/AAC videos (X, Instagram, Twitch, etc.) with VA-API hardware decoding, supply a CEF `156.0.30` build compiled with `proprietary_codecs=true ffmpeg_branding="Chrome" use_vaapi=true`.

On **Arch Linux (`x86_64`)**, you can assemble the prebuilt `cef-vaapi 156.0.30-3` release into `~/.local/share/cef-proprietary` (which `./run.sh` automatically prefers):

```bash
# 1. Fetch official CEF 156.0.30 once for CMakeLists.txt & cmake/ scripts (or copy from an existing CEF dir)
export CEF_PATH="$HOME/.local/share/cef"
cargo build --release

# 2. Download & verify Arch cef-vaapi 156.0.30-3 (proprietary_codecs + ffmpeg_branding=Chrome + VA-API)
mkdir -p "$HOME/.local/share/cef-proprietary/pkg"
curl -fL \
  -o "$HOME/.local/share/cef-proprietary/pkg/cef-vaapi-156.0.30-3-x86_64.pkg.tar.zst" \
  "https://github.com/bnema/cef-vaapi/releases/download/cef-vaapi-v156.0.30-3/cef-vaapi-156.0.30-3-x86_64.pkg.tar.zst"
echo "d98fa349b49e5316cd2b180196a3d6879005500d2346b13b8d3333c1ecb2d808  $HOME/.local/share/cef-proprietary/pkg/cef-vaapi-156.0.30-3-x86_64.pkg.tar.zst" | sha256sum -c -
bsdtar -xf "$HOME/.local/share/cef-proprietary/pkg/cef-vaapi-156.0.30-3-x86_64.pkg.tar.zst" -C "$HOME/.local/share/cef-proprietary/pkg"

# 3. Assemble into the layout expected by cef-dll-sys
DST="$HOME/.local/share/cef-proprietary/156.0.30/cef_linux_x86_64"
SRC="$HOME/.local/share/cef-proprietary/pkg/usr"
REF="$HOME/.local/share/cef/156.0.30/cef_linux_x86_64"
mkdir -p "$DST"
cp -a "$SRC/lib/cef/." "$DST/"
cp -a "$SRC/include/cef/include" "$DST/include"
cp -a "$SRC/src/cef/libcef_dll" "$DST/libcef_dll"
cp -a "$REF/CMakeLists.txt" "$REF/cmake" "$DST/"
cat > "$DST/archive.json" <<'EOF'
{
  "type": "minimal",
  "name": "cef_binary_156.0.30+g6028375+chromium-156.0.8078.93_linux64_minimal.tar.bz2",
  "sha1": "0000000000000000000000000000000000000000"
}
EOF
rm -rf "$HOME/.local/share/cef-proprietary/pkg"

# 4. Rebuild against proprietary-codecs CEF & launch
CEF_PATH="$HOME/.local/share/cef-proprietary" cargo build --release
./run.sh
```

On **other Linux distros**, you can compile CEF branch `156` from source via CEF's `automate-git.py` with:
```bash
export GN_DEFINES='is_official_build=true proprietary_codecs=true ffmpeg_branding="Chrome" use_vaapi=true'
```
and point `CEF_PATH` at the resulting minimal distribution directory.

### Optional: Install Linux Desktop Entry & App Icons

To add Rowser with its official logo to your desktop launcher (Rofi, Walker, GNOME, KDE, etc.):

```bash
./scripts/install-desktop.sh
```

This installs `assets/icon-*.png` and `rowser.desktop` into `${XDG_DATA_HOME:-$HOME/.local/share}`.

---

## Building on macOS

Rowser includes native macOS `AppKit` integration (`src/mac.rs` implementing `CefAppProtocol` / `CrAppControlProtocol`, dynamic `Chromium Embedded Framework.framework` loading via `cef::library_loader::LibraryLoader`, `Cmd` shortcuts, native window controls, and `~/Library/Application Support/Rowser` storage).

> **Note:** Build natively on a Mac (Apple Silicon `aarch64-apple-darwin` or Intel `x86_64-apple-darwin`), or download the pre-packaged `Rowser-macos-arm64` artifact from [GitHub Actions CI](https://github.com/abbottLane/rowser/actions/workflows/ci.yml).

### Prerequisites

```bash
xcode-select --install
brew install cmake ninja rustup
```

### Build & Package `Rowser.app`

```bash
export CEF_PATH="$HOME/Library/Caches/cef"
cargo build --release

# Package Rowser.app (with Chromium Embedded Framework.framework, helper bundles, and Rowser.icns)
./scripts/bundle-macos.sh --release
open target/release/Rowser.app
```

*(Optional)* For H.264/AAC proprietary codecs on macOS, compile CEF `156.0.30` with `GN_DEFINES='is_official_build=true proprietary_codecs=true ffmpeg_branding="Chrome"'` and point `CEF_PATH` to that build before running `cargo build --release` and `./scripts/bundle-macos.sh`.

---

## CLI Options & Storage

```bash
rowser [--data-dir <PATH>] [--url <URL>] [URL]
```

- `--data-dir <PATH>` (or `ROWSER_DATA_DIR` env var): Override where `workspace.json` and the Chromium `profile/` are stored.
  - Default on Linux: `$XDG_DATA_HOME/rowser` (fallback `~/.local/share/rowser`)
  - Default on macOS: `~/Library/Application Support/Rowser`
- `--url <URL>`: Open a URL in a new active tab on startup.

## Keyboard Shortcuts

| Shortcut (Linux / macOS) | Action |
|---|---|
| `Ctrl+T` / `Cmd+T` | New tab (in current folder) |
| `Ctrl+W` / `Cmd+W` | Close active tab |
| `Ctrl+Shift+T` / `Cmd+Shift+T` | Reopen last closed tab |
| `Ctrl+L` / `Cmd+L` | Focus address bar (omnibox) |
| `Ctrl+B` / `Cmd+B` | Toggle left sidebar |
| `Ctrl+Shift+F` / `Cmd+Shift+F` | New folder in sidebar |
| `Ctrl+Shift+P` / `Cmd+Shift+P` | Toggle Window-in-Window Mini Deck |
| `Ctrl+,` / `Cmd+,` | Open Settings (`rowser://settings`) |
| `Ctrl+R` / `Cmd+R` / `F5` | Reload active tab |
| `Alt+Left` / `Alt+Right` | Back / Forward |
| `Ctrl+Tab` / `Ctrl+Shift+Tab` | Next / Previous tab |
| `F12` / `Ctrl+Shift+I` | Open Chromium DevTools |

## Architecture

- `src/model/` — Pure Rust workspace state machine (`WorkspaceStore`), URL/search normalization, nested folder cycle protection, undo-close stack, and atomic crash-safe JSON persistence (`WorkspacePersistence` + `AsyncPersistenceWorker`).
- `src/audio.rs` — Pure-Rust Radix-2 FFT spectrum analyzer, zero-crossing oscilloscope, PipeWire/PulseAudio monitor capture, and MPRIS D-Bus Now-Playing metadata reader.
- `src/cef_app/` — CEF Views layout (`Window` + horizontal `BoxLayout` with left sidebar `BrowserView`, top toolbar `BrowserView`, `FillLayout` content tab stack, and free-moving `DockingMode::CUSTOM` PiP overlay), `rowser://` custom scheme handler, V8 renderer IPC bridge (`window.__rowserSend`), and browser controller.
- `src/mac.rs` — Native macOS `NSApplication` / `CefAppProtocol` delegate for clean event pumping and orderly shutdown.
- `src/ui/` — Self-contained Cyberpunk Winamp chrome (`skin.css`, `sidebar.html`, `toolbar.html`, `newtab.html`, `settings.html`, `pip_bar.html`) embedded into the binary via `include_str!`.

## Tests

```bash
CEF_PATH="$HOME/.local/share/cef" cargo test
```

## License

Rowser is licensed under the [MIT License](LICENSE).

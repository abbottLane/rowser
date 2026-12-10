<p align="center">
  <img src="assets/logo.png" alt="Rowser Logo" width="144" />
</p>

<h1 align="center">Rowser</h1>

<p align="center">
  A fast, Chromium-based desktop browser built in <strong>Rust</strong> (<code>cef-rs</code> + CEF Views) with persistent left-side nested tab folders, Cyberpunk Winamp skins, a live system-audio FFT visualizer, and a compact free-moving Window-in-Window (PiP) Mini Deck.
</p>

## Features

- **Real Chromium Engine**: Full GPU-accelerated Chromium 156 rendering, WebGL, DevTools (crash-safe loopback Alloy inspector), cookies, OAuth/SSO popup support, and persistent site storage via CEF Views (`RuntimeStyle::ALLOY`).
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

## Building on Linux

### Prerequisites

- **Rust** (stable, edition 2024 — e.g. via `rustup` or `mise`, see `mise.toml`)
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

---

## Building on macOS

> **Important:** macOS builds cannot be cross-compiled from Linux because `cef-dll-sys` compiles `libcef_dll_wrapper` against the macOS SDK (`AppKit`) and packages CEF into a `.app` bundle. Build natively on a Mac (Apple Silicon `aarch64-apple-darwin` or Intel `x86_64-apple-darwin`) or a macOS CI runner (e.g. GitHub Actions `macos-15`).

### Prerequisites

```bash
xcode-select --install
brew install cmake ninja rustup
```

### What Is Already Cross-Platform in Rowser

- **Storage path**: Automatically resolves to `~/Library/Application Support/Rowser` on macOS (`src/model/persistence.rs`).
- **Shortcuts & input**: Maps shortcuts to `Cmd` (`EVENTFLAG_COMMAND_DOWN`) and uses the macOS `os_event` signature (`src/cef_app/handlers.rs`).
- **Windowing & flags**: Linux-only Wayland/VA-API/Vulkan flags are guarded under `#[cfg(target_os = "linux")]` (`src/cef_app/mod.rs`), native macOS window controls (traffic lights) are preserved (`src/cef_app/window.rs`), and the PipeWire audio engine compiles as a clean no-op stub outside Linux (`src/audio.rs`).

### Completing a Native macOS `.app` Build

CEF on macOS requires an `AppKit` `NSApplication` delegate and `.app` bundle layout (for `Chromium Embedded Framework.framework` and helper subprocesses):

1. **Add macOS `AppKit` startup shim** (following `tauri-apps/cef-rs/examples/cefsimple/src/mac/mod.rs`):
   - Add `objc2`, `objc2-app-kit`, and `objc2-foundation` under `[target.'cfg(target_os = "macos")'.dependencies]` in `Cargo.toml`.
   - Load `Chromium Embedded Framework.framework` via `cef::library_loader::LibraryLoader` at the top of `main()` and subclass `NSApplication` to implement `CrAppControlProtocol`.
2. **Build & bundle `Rowser.app`**:
   ```bash
   export CEF_PATH="$HOME/Library/Caches/cef"
   cargo build --release

   # Package Rowser.app + Rowser Helper*.app bundles with cef-rs's bundler:
   cargo install bundle-cef-app
   bundle-cef-app --release
   open target/release/Rowser.app
   ```
3. *(Optional)* For H.264/AAC proprietary codecs on macOS, compile CEF `156.0.30` with `GN_DEFINES='is_official_build=true proprietary_codecs=true ffmpeg_branding="Chrome"'` and point `CEF_PATH` to that build before running `cargo build --release`.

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
- `src/ui/` — Self-contained Cyberpunk Winamp chrome (`skin.css`, `sidebar.html`, `toolbar.html`, `newtab.html`, `settings.html`, `pip_bar.html`) embedded into the binary via `include_str!`.

## Tests

```bash
CEF_PATH="$HOME/.local/share/cef-proprietary" cargo test
```

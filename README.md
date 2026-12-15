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

Click the full-width **Terminal** pin under **GitHub PRs** to open or return to your main shell. On upgrade, Rowser reuses a plain, unfiled terminal when available, retaining its directory and Herdr link. The permanent pin cannot be closed or unpinned. Use **+ Terminal** for additional shells in the active tab's sidebar folder, or right-click a folder and choose **New Terminal in Folder**. Rename, drag, pin and close these additional terminals like other tabs. The folder organizes tabs; it is not a filesystem path. Shells start in your home directory, or inherit the active terminal's last observed directory. Use `cd` to enter a project.

Rowser uses your OS account's default shell as an interactive login shell, even if the browser was launched from a different shell. Zsh loads your normal `.zshrc`, so Oh My Zsh themes, plugins and aliases work without a separate setup. Rowser does not source or modify your dotfiles itself.

Terminal colors follow Rowser’s active skin, including live skin changes. Ghostty can supply font and cursor settings, but not the palette. Installed Nerd Fonts are used as fallbacks for prompt symbols. For Herdr to use the host terminal palette, set `name = "terminal"` in `[theme]` in `~/.config/herdr/config.toml` and run `herdr server reload-config`. This preference applies to all Herdr clients; Rowser does not edit the config.

Switching tabs or sleeping background pages leaves jobs running. Closing a terminal ends its PTY. **Reopen** and workspace restore start a fresh shell in the last recorded directory, not the old process. Rowser does not save terminal output or replay commands; normal shell history settings still apply.

### Let a terminal agent use shared web tabs

1. Select text in a browser tab, then switch to a terminal.
2. Click **Browser access**. Optional: check **Capture viewport screenshots** or **Allow scrolling, waking tabs and requesting actions**. Then choose the last web tab, the terminal's direct folder (or Unfiled), or all web tabs. Re-select the scope to apply changed options. Sharing defaults to read-only. **Stop sharing** cancels pending requests. A single-page grant is tied to that tab and URL. Folder grants follow direct membership and end if the terminal moves to another folder. New shells always start with sharing off.
3. In the terminal, try `rowser selection`, or tell a shell-capable agent: *Run `rowser selection` and compare the selected error with the current checkout.* No agent-specific plugin is required. If your shell replaces `PATH`, use `"$ROWSER_CLI"` instead of `rowser`.

```sh
rowser status          # test the live connection, even when sharing is off
rowser tabs            # JSON: shared HTTP(S) tab IDs, titles, URLs, folders and load state
rowser recent          # shared open tabs viewed this run, most recent first
rowser folders         # JSON: shared sidebar folders (id, name, path, parent_id)
rowser selection       # selected text in the last web tab (up to 16k characters)
rowser read tab_abc    # selection and page text (up to 64k characters) for a shared ID
```

```sh
rowser snapshot                           # visible text, scroll state and up to 120 controls with refs
rowser screenshot --output view.png       # new file only; viewport (works on background tabs too)
rowser scroll down 600
rowser fill @abc123-1 'Example'           # substitute a ref from the latest snapshot
rowser click @abc123-2
rowser click-at 520 340 tab_abc           # CSS viewport click (use with screenshot for canvas apps)
rowser new-tab https://docs.new/ --folder Work  # returns a background tab ID (folder optional)
rowser move-tab tab_abc --folder Work     # move a shared tab into a folder (or 'unfiled')
rowser create-folder Research             # create a folder (optional --parent)
rowser snapshot tab_abc                   # use that ID, including after redirects
rowser insert @abc123-1 'Hello' tab_abc   # insert at caret (or @active after click-at)
rowser press @abc123-1 Mod+B tab_abc      # Cmd on macOS, Control on Linux (or @active)
rowser navigate https://example.com/
rowser reload
```

Use `rowser help` for optional tab IDs. Omit the ID to use the single shared page or the most recently viewed open tab in scope. With control on, requesting a sleeping shared tab loads it in the background. Listing tabs alone never wakes them. If it redirects, check the new URL and take another snapshot. Reads and snapshots include accessible same-origin frames (up to 24 documents), not cross-origin frames. Nested controls have a `frame` path and use the same @refs. After opening a dropdown, take a fresh snapshot: menu items and listbox options take priority over background controls. Scrolling a fixed-height app targets the scrollable panel under the center of the viewport. References expire after another snapshot of that page or navigation. Click, fill, insert, press, new-tab, navigate and reload require **Allow once** in the terminal; scroll and automatic wake need control permission but no separate confirmation. New tabs require folder or all-tabs sharing and don't change the active tab. Use the returned ID explicitly. Requests for navigation and native input are not proof of success: check the tab list, snapshot or screenshot before retrying. Don't send secrets. `insert` takes up to 16,000 characters; `press` accepts Enter, Tab, Escape, Space, arrows, Home, End, Backspace, Delete, Shift variants and Mod+A/B/I/U/Z or Mod+Shift+Z. No OS-wide keys or clipboard commands. The bridge accepts fixed commands, not scripts.

**Connection check:** The footer reports the last request, not just the sharing scope. Run `rowser status` in the agent's shell. Inside a linked Herdr workspace, both Pi and the `rowser` CLI (installed to `~/.local/bin/rowser` by `./scripts/install-desktop.sh`) resolve the live workspace link automatically even across Rowser restarts. Do not copy grants between shells.

### Native Pi tools and persistent panes

On Linux and macOS, install and configure the **Pi coding agent** on your login shell's `PATH` as usual. Rowser includes the integration in its executable. It does not install Pi. **+ Pi** works without changing your global Pi configuration; **Connect agents** can install the bundled extension for persistent Herdr panes.

1. Click **+ Pi** next to **+ Terminal** in the sidebar. This starts a fresh Pi process in a dedicated terminal, outside any previous Herdr or tmux server. **Connected · sharing off** means the integration is working but cannot yet see web content.
2. In that terminal's **Browser access** menu choose optional permissions, then select a page, folder or all web tabs. Ask Pi *Which tabs can you see?* or run `/rowser` to check access. No pairing or reload is needed for a fresh launch.
3. Pi checks permission metadata before each prompt so the agent knows when sharing changes. Titles, URLs, page content and screenshots aren't automatically attached.

Typing `pi` in **+ Terminal** also uses a terminal-local launcher if it is first on `PATH`. Use **+ Pi** if shell startup replaces `PATH`, an alias overrides `pi`, or `/tmp` is mounted `noexec`. `pi --no-extensions` opts out. A manually installed `extensions/rowser.ts` takes precedence; keep it up to date or remove that copy to use the bundled version. Workspace restore starts ordinary shells, not saved commands.

Pi started inside Rowser discovers `rowser_status`, `rowser_tabs` (including recent), `rowser_read` (including selection), `rowser_snapshot`, `rowser_screenshot`, `rowser_scroll`, `rowser_click`, `rowser_fill`, `rowser_insert`, `rowser_press`, `rowser_new_tab`, `rowser_navigate` and `rowser_reload`. These use the local socket directly. Screenshots arrive as image attachments without temporary files.

#### Persistent Herdr workspace

1. In **+ Terminal**, run `herdr` normally and focus the workspace you want to use.
2. Click **Connect agents** in the terminal header. Check the workspace name and ID. Rowser asks the default local server (`~/.config/herdr/herdr.sock`) which workspace is focused when the menu opens. It does not follow subsequent focus changes. If the name is wrong, close the menu, focus the right workspace and reopen it.
3. Choose optional permissions, then click **Last web tab**, **This folder** (or **All unfiled web tabs**), or **All web tabs**. This authorizes the shell and all Pi panes in the displayed workspace, replacing its previous terminal link. Opening the menu alone grants nothing.
4. Ask Pi *Which tabs can you see?* The header changes from **linked** to **connected** once Pi contacts Rowser. This indicates a successful request, not a live pane count. No code, slash command or Herdr restart is needed.

If `~/.pi/agent/extensions/rowser.ts` is missing, the menu tells you that connecting will install it. Start Pi after connecting on first use, or reload Pi instances that did not have the extension. Rowser never overwrites a different copy. Once loaded, Pi looks up the link on every request, including after detaching and reattaching. After restarting Rowser, open the **same terminal tab** and choose a scope again. Sharing never turns itself on.

**Manual fallback** for a different local server: use the current `integrations/pi/rowser.ts` in `~/.pi/agent/extensions/`, choose a sharing scope in **Browser access**, then reopen the menu and click **Link Herdr workspace**. In one Pi pane run `/rowser pair`, paste the two-minute code into the dialog (never chat) and confirm the workspace ID.

**Pause sharing** keeps the workspace linked. **Disconnect Herdr workspace** revokes the link but leaves direct shell access alone. **Stop sharing** revokes both. A terminal can link to one workspace or one Pi process. A process-only pairing takes precedence in that Pi instance. Unlike the single-process link, a workspace link has no 24-hour timeout.

The extension saves a private link file (0600) in `~/.pi/agent/rowser-herdr/` (0700), keyed by local Herdr server socket generation and workspace ID, not by project path or workspace name. Treat these files as private; do not sync them. Disconnecting invalidates the saved credential. If the **Herdr server itself** is replaced, disconnect the old link and link again: short workspace IDs can be reused. Native Pi tools in Herdr do not fall back to the server’s inherited shell permissions. This does not change what the shell or `rowser` CLI inherited, and is not isolation from other software running as your user.

#### Pair just one Pi process

**Reconnect a running Herdr or tmux pane:** These instructions are only for agents that outlive their original terminal. If Pi was launched outside Rowser and lacks `/rowser`, load `integrations/pi/rowser.ts` as a Pi extension first (e.g. `pi -e /absolute/path/to/rowser/integrations/pi/rowser.ts`).

1. In the Rowser terminal header, choose **Browser access**, select permissions and a scope. Open **Browser access** again and click **Pair Pi**.
2. Run `/rowser pair` in interactive Pi. Paste the one-time code into the dialog, **not into chat**. Codes expire in two minutes. A paired Pi gets the same access and approval checks as this terminal's shell.
3. On a Rowser restart, reopen the **same terminal tab** and choose a sharing scope again. The running Pi process finds that tab's new socket on its next request. Browser access always starts off; a link never enables it. No other terminal is selected automatically.

**Disconnect Pi** removes the link without changing direct shell access. **Stop sharing** also removes the link. Only one Pi instance can pair per terminal, for at most 24 hours. The token lives in the running Pi extension, not in chat, workspace state or shell configuration. Rowser stores a verifier, expiry and socket locator under `terminal-links/` in its data directory. If Pi itself restarts or reloads, disconnect the old link in Rowser before pairing again. Pairing does not modify the multiplexer environment or repair `rowser` commands in stale shells.

To run the optional clean-launch and reconnect tests with an npm installation of Pi, use `PI_ROOT="$(npm root -g)/@earendil-works/pi-coding-agent" cargo test --release -- --include-ignored` with the usual `CEF_PATH`.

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
| `Ctrl+1` / `Cmd+1` | Jump to permanent GitHub PRs pin |
| `Ctrl+2` / `Cmd+2` | Jump to permanent Terminal pin |
| `Ctrl++` / `Cmd++` (`=`) | Zoom in active tab |
| `Ctrl+-` / `Cmd+-` | Zoom out active tab |
| `Ctrl+0` / `Cmd+0` | Reset active tab zoom to 100% |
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

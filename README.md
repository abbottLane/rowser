<p align="center">
  <img src="assets/logo.png" alt="Rowser Logo" width="144" />
</p>

<h1 align="center">Rowser</h1>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-00f0ff.svg" alt="MIT License" /></a>
  <a href="https://github.com/abbottLane/rowser/actions/workflows/ci.yml"><img src="https://github.com/abbottLane/rowser/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <img src="https://img.shields.io/badge/Rust-2024-orange.svg" alt="Rust" />
  <img src="https://img.shields.io/badge/Chromium-156%20(CEF)-4285F4.svg" alt="Chromium 156" />
</p>

<p align="center">
  A fast, Chromium-based desktop browser built in <strong>Rust</strong> (<code>cef-rs</code> + CEF Views) for developers and AI-assisted workflows — combining persistent nested tab folders, a live GitHub PR dashboard, embedded skin-matched terminals with approval-gated agent browser control, a live audio FFT visualizer, and a free-moving Window-in-Window PiP deck.
</p>

<p align="center">
  <img src="assets/screenshot.png" alt="Rowser UI Screenshot" width="100%" />
</p>

---

## Features

### Browsing, Engine & Security
- **Real Chromium 156 Engine**: Full GPU-accelerated rendering via CEF Views (`RuntimeStyle::ALLOY`), WebGL, VA-API hardware video decode (with proprietary codecs build), cookies, OAuth/SSO popups, persistent site storage, and per-tab zoom (`Ctrl++` / `Ctrl+-` / `Ctrl+0`).
- **In-Process DevTools & Hardened Sandbox**: Right-click **Inspect** or press `F12` / `Ctrl+Shift+I` to open Chromium DevTools in-process (plus opt-in loopback remote inspector via `--devtools`). Runs with the Linux Chromium sandbox enabled, strict `rowser://` CSP & IPC boundaries, and toolbar permission prompts for camera, microphone, and screen sharing (including a native macOS `getDisplayMedia` screen/window source picker).

### Workspace, Folders & App Pins
- **Persistent Left-Side Nested Tab Folders**: Unlimited nested folders with custom color accents, drag-and-drop reordering, inline creation & double-click renaming, custom tab titles, live filter/search, undo-close (`Ctrl+Shift+T`), collapsible sidebar (`Ctrl+Shift+B`), and one-click background tab hibernation (`⚡ SLEEP`).
- **Permanent Built-In App Pins**: Instant top-of-sidebar pins for **GitHub PRs** (`Ctrl+1`) and your **Main Terminal** (`Ctrl+2`) alongside user-pinned tabs.
- **Crash-Safe Persistence**: Atomic `workspace.json` + `.bak` writes on a coalesced background worker thread with lazy tab restoration.

### Developer & AI Workflows
- **Built-In GitHub PRs Dashboard (`rowser://github`, `Ctrl+1`)**: Polls your open PRs and review requests every 60 seconds via your local `gh` CLI (`gh api graphql`) on a background thread — zero OAuth secrets stored by Rowser. **Reviews I’ve Started** puts your unfinished GitHub reviews first, followed by re-requests, new commits since your review, and dismissed reviews. **Needs Action** includes these follow-ups. Untouched requests and unchanged approvals have separate lists. Opening a PR alone does not start a review. Rowser checks the 30 most recently updated open PRs in each of GitHub’s requested and reviewed searches, so a private draft not returned by either search may not appear. Cards show CI, review decisions, mergeability, diff stats, branches and comments; filter by title, repo, branch or author.
- **Embedded Terminals (`Ctrl+2`, `+ Terminal`)**: Full interactive login shells powered by offline-bundled `@xterm/xterm` 6.0. Mouse-wheel and trackpad scrolling in alternate-screen TUIs (Pi, omp, `less`) moves one line per line scrolled, matching native terminals. Hover over a web URL or labeled hyperlink (OSC 8) to preview its destination, then click to open it in a new Rowser tab in the same folder. Automatically inherits your OS shell (`.zshrc` / Oh My Zsh / aliases), Nerd Font fallbacks, and live Rowser skin colors. Jobs keep running across tab switches and background tab sleep.
- **Agent Browser Control (`+ Pi`, `+ omp`, Herdr & `rowser` CLI)**: Scoped, approval-gated browser access lets terminal agents read, snapshot, screenshot (including background tabs), scroll, click, fill, and organize tabs/folders via a local Unix socket. Ships with one-click **`+ Pi`** and **`+ omp`** native tool integration, persistent **Herdr** workspace linking (`Connect agents`), and a standalone `rowser` CLI for any shell-capable agent.

### Media, Visualizer & Skins
- **Live Audio FFT Visualizer & Now-Playing LCD**: Real-time 24-band logarithmic FFT spectrum analyzer and zero-crossing oscilloscope driven by live system audio (`parec` PipeWire/PulseAudio `@DEFAULT_MONITOR@` on Linux) — reacts automatically to Spotify, YouTube, Twitch, X, or any playing audio with zero API keys. Queries MPRIS D-Bus for live `♪ Artist — Track` ticker metadata. Click the visualizer to cycle `BARS` → `WAVE` → `OFF`.
- **Free-Moving Window-in-Window (PiP Mini Deck, `Ctrl+Shift+P`)**: Automatically floats playing HTML5 `<video>` tabs into a compact in-browser overlay (`CefWindow::add_overlay_view` with `DockingMode::CUSTOM`, or detached pop-out) when switching tabs — zero video reload and never tiled by window managers like Hyprland. Includes drag bar, Play/Pause, Mute, Full-Bleed Video Focus, S/M/L presets (`272×179`, `336×215`, `448×278`), 4-corner snap, and an OS **Display Wake Lock** (`systemd-inhibit` / macOS power assertion) while PiP plays.
- **5 Hot-Swappable Skins & Settings (`rowser://settings`, `Ctrl+,`)**: Switch live between **`NEON DECK`**, **`WINAMP 2099`**, **`KURO GOLD`**, **`GHOST MATRIX`**, and **`FROSTED GLASS`** across the browser chrome, new-tab deck, settings, and embedded terminals. Configure sidebar layout, Auto-PiP defaults, search engine templates, tab hibernation, and agent auto-approve in `rowser://settings`.

---

## Terminal Tabs & Agent Browser Control

### Using Embedded Terminals
- Click the permanent **Terminal** pin (`Ctrl+2`) under **GitHub PRs** for your main shell, or click **`+ Terminal`** / right-click a folder → **New Terminal in Folder** for additional shells organized alongside your tabs.
- Shells start in your home directory (or inherit the active terminal's last observed working directory) using your OS login shell. Closing a terminal ends its PTY; **Reopen** and workspace restore launch a fresh shell in the last recorded directory without replaying commands.
- Terminal palettes track Rowser's active skin live (for Herdr to mirror the host terminal palette, set `name = "terminal"` under `[theme]` in `~/.config/herdr/config.toml` and run `herdr server reload-config`).

### Granting Browser Access to an Agent
By default (**Auto-Connect Agent Sessions** in `rowser://settings`), every new terminal or agent tab (`+ Pi`, `+ omp`, `+ Terminal`, or `Ctrl+2`) automatically shares **All web tabs** with **screenshots** and **control** enabled, and automatically links a running local **Herdr** workspace (installing/upgrading `rowser.ts` as needed). A glowing **green light** in the terminal header, sidebar tab, and Pi/omp status bar confirms when the Rowser plugin is connected.

1. Click the **Sharing** button in the terminal header anytime to narrow scope (**Last web tab**, **This folder**, or **All web tabs**) or adjust **screenshots**, **control**, and **auto-approve**.
2. Click **Stop sharing** anytime to revoke access and pause auto-connect for that session (or toggle **Auto-Connect Agent Sessions** off in `rowser://settings` for manual opt-in).

### `rowser` CLI Reference

No plugin is required — any shell-capable agent can invoke `rowser` (or `"$ROWSER_CLI"` if shell startup overwrites `PATH`):

```sh
# Inspection & reading (read-only)
rowser status                                    # test live connection (works even with sharing off)
rowser tabs                                      # JSON: shared HTTP(S) tab IDs, titles, URLs, folders, load state
rowser recent                                    # shared open tabs viewed this run, most recent first
rowser folders                                   # JSON: shared sidebar folders (id, name, path, parent_id)
rowser selection                                 # selected text in last web tab (up to 16k chars)
rowser read [tab_id]                             # selection + page text (up to 64k chars)
rowser snapshot [tab_id]                         # visible text, scroll state, up to 120 interactive @refs
rowser screenshot --output view.png [tab_id]     # capture viewport PNG (works on background tabs too)
rowser console [tab_id]                          # recent renderer console messages (level, message, source, line)
rowser requests [tab_id]                         # recent network requests (url, type, status, duration, size)
rowser extract 'h1,a[href]' [tab_id]             # structured data for CSS matches across frames/shadow DOM (never code)
rowser audit                                     # requests this terminal handled (time, client, command)
rowser note [tab_id]                             # read a tab's annotation (sticky note); null when unset
rowser annotate 'Reviewed — check CI' [tab_id]   # set a tab's annotation (requires control)
rowser annotate --clear [tab_id]                 # clear a tab's annotation

# Waiting (read-only; blocks until the condition holds or times out, default 30s, max 120s)
rowser wait --load [tab_id]                      # page finished loading
rowser wait --url-changed [tab_id]               # URL differs from now (optionally --url-changed=substring)
rowser wait --text 'Signed in' [tab_id]          # case-insensitive page text appears
rowser wait --selector 'button.confirm' [tab_id] # a visible element matches
rowser wait --load --timeout 60 [tab_id]         # combine conditions (AND) and set a timeout

# Interaction & organization (requires control permission; mutating actions prompt "Allow once" unless auto-approve is enabled)
rowser scroll down 600 [tab_id]
rowser click @ref [tab_id]                       # click element from latest snapshot
rowser click-at 520 340 [tab_id]                 # CSS viewport coordinate click (great for canvas apps)
rowser fill @ref 'Example' [tab_id]
rowser insert @ref 'Hello' [tab_id]              # insert at caret (up to 16k chars; supports @active after click-at)
rowser press @ref Mod+B [tab_id]                 # Enter/Tab/Escape/Space/arrows/Home/End/Backspace/Delete/Mod+A,B,I,U,Z
rowser navigate https://example.com/ [tab_id]
rowser reload [tab_id]
rowser new-tab https://docs.new/ --folder Work   # opens background tab (requires folder or all-tabs scope); safe local file:// documents accepted
rowser move-tab tab_abc --folder Work            # move shared tab into a folder or 'unfiled'
rowser create-folder Research [--parent Work]

# Workspace layout snapshots (save/restore/delete require control; listing/export are read-only)
rowser layouts                                    # saved layouts (name, created_at, folder & tab counts)
rowser save-layout 'Study session'                # snapshot the current folder + web-tab layout (terminals excluded)
rowser restore-layout 'Study session'             # restore a layout, replacing current folders + web tabs
rowser export-layout 'Study session'              # markdown export of a saved layout, grouped by folder
rowser delete-layout 'Study session'
```

> **Notes:** Same-origin iframes (up to 24 documents) are included in reads/snapshots; cross-origin frames are excluded. `@ref` handles refresh on every snapshot or navigation. Fixed commands only — no arbitrary script execution or OS-wide keystrokes. Agents may open safe local `file://` documents (`.html/.htm/.xhtml/.pdf/.svg/.png/.jpg/.jpeg/.webp`); arbitrary paths, dotfiles, and other extensions are rejected. Tab annotations and workspace layout snapshots persist with the workspace.

### Native Pi / omp Coding Agent & Herdr Integration

Rowser bundles one agent extension (`integrations/pi/rowser.ts`) directly inside its executable. It loads in both Pi and omp on macOS and Linux; you only need `pi` or `omp` on your login shell `PATH`:

- **One-click `+ Pi`:** Starts a fresh Pi session with native browser tools — reading (`rowser_status`, `rowser_tabs`, `rowser_folders`, `rowser_read`, `rowser_selection`, `rowser_snapshot`, `rowser_screenshot`), waiting & inspection (`rowser_wait`, `rowser_console`, `rowser_requests`, `rowser_extract`, `rowser_audit`), annotations & workspace layouts (`rowser_note`, `rowser_annotate`, `rowser_layouts`, `rowser_save_layout`, `rowser_restore_layout`, `rowser_delete_layout`, `rowser_export_layout`), and control (`rowser_scroll`, `rowser_click`, `rowser_click_at`, `rowser_fill`, `rowser_insert`, `rowser_press`, `rowser_new_tab`, `rowser_move_tab`, `rowser_close_tab`, `rowser_activate_tab`, `rowser_create_folder`, `rowser_navigate`, `rowser_reload`) talking directly over the local socket — screenshots arrive inline as image attachments with no temp files. Typing `pi` in `+ Terminal` also picks up the bundled launcher unless `--no-extensions` or a custom `~/.pi/agent/extensions/rowser.ts` is present.
- **One-click `+ omp`:** The same tools in a fresh omp session (also from the Terminal pin's context menu). Typing `omp` in any Rowser terminal loads them too, except with `--no-extensions`, `--no-tools`, `--trusted-extension`, or when `rowser.ts` is already in omp's agent `extensions/` directory (including `--profile` and `PI_CODING_AGENT_DIR` locations).
- **Persistent Herdr Workspaces (`Connect agents`):** Run `herdr` inside a terminal, focus your target workspace, click **Connect agents**, pick permissions and scope, and authorize all Pi and omp panes in that workspace (auto-installing `~/.pi/agent/extensions/rowser.ts`, plus `~/.omp/agent/extensions/rowser.ts` when `~/.omp` exists, if missing and linking `~/.local/bin/rowser` across restarts). Private link credentials are stored `0600` under `~/.pi/agent/rowser-herdr/`.
- **Single-Process Pairing (`Pair agent`):** For an external Pi or omp session in tmux/Herdr, load `integrations/pi/rowser.ts` (`pi -e` / `omp -e`), click **Pair agent**, and enter the 2-minute one-time code via `/rowser pair` (valid up to 24 hours; never paste codes into chat).

> **Trust boundary:** Sharing grants access to processes inside the authorized shell/workspace, and page content can include untrusted prompt-injection text. Grant the narrowest scope needed and never expose secrets to untrusted tabs.

---

## Building on Linux

### Prerequisites

- **Rust** (stable, edition 2024 — via `rustup` or `mise`, see `mise.toml`)
- **CMake**, **Ninja**, and a **C++20 compiler** (`gcc` or `clang`) for building CEF's `libcef_dll_wrapper`
- **Audio visualizer (optional)**: `parec` (`libpulse` / `pipewire-pulse`) and `busctl` (`systemd`)

```bash
# Arch Linux / Omarchy
sudo pacman -S --needed base-devel cmake ninja clang libpulse

# Debian / Ubuntu
sudo apt install build-essential cmake ninja-build clang pulseaudio-utils
```

### Option A: Quick Build (Stock CEF — VP8/VP9/AV1/Opus)

`cef-dll-sys` automatically downloads the pinned CEF `156.0.30` binary distribution into `$CEF_PATH` on first build:

```bash
export CEF_PATH="$HOME/.local/share/cef"
cargo build --release
./run.sh
```

> **Note:** Official CEF builds omit patented codecs (`H.264/avc1`, `AAC/mp4a`). WebM/VP9/AV1 sites like YouTube work out of the box; for MP4/HLS timelines (X, Twitch, Instagram) with VA-API hardware decode, use Option B.

### Option B: Full Media Codecs Build (H.264 + AAC + MP3 + VA-API)

On **Arch Linux (`x86_64`)**, assemble the prebuilt `cef-vaapi 156.0.30-3` release into `~/.local/share/cef-proprietary` (which `./run.sh` automatically prefers):

```bash
# 1. Fetch official CEF 156.0.30 once for CMakeLists.txt & cmake/ scripts
export CEF_PATH="$HOME/.local/share/cef"
cargo build --release

# 2. Download & verify Arch cef-vaapi 156.0.30-3
mkdir -p "$HOME/.local/share/cef-proprietary/pkg"
curl -fL \
  -o "$HOME/.local/share/cef-proprietary/pkg/cef-vaapi-156.0.30-3-x86_64.pkg.tar.zst" \
  "https://github.com/bnema/cef-vaapi/releases/download/cef-vaapi-v156.0.30-3/cef-vaapi-156.0.30-3-x86_64.pkg.tar.zst"
echo "d98fa349b49e5316cd2b180196a3d6879005500d2346b13b8d3333c1ecb2d808  $HOME/.local/share/cef-proprietary/pkg/cef-vaapi-156.0.30-3-x86_64.pkg.tar.zst" | sha256sum -c -
bsdtar -xf "$HOME/.local/share/cef-proprietary/pkg/cef-vaapi-156.0.30-3-x86_64.pkg.tar.zst" -C "$HOME/.local/share/cef-proprietary/pkg"

# 3. Assemble layout expected by cef-dll-sys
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

# 4. Rebuild & launch
CEF_PATH="$HOME/.local/share/cef-proprietary" cargo build --release
./run.sh
```

On other Linux distros, build CEF branch `156` with `GN_DEFINES='is_official_build=true proprietary_codecs=true ffmpeg_branding="Chrome" use_vaapi=true'` and point `CEF_PATH` at the resulting minimal distribution.

### Install Linux Desktop Entry, Icons & `rowser` CLI

```bash
./scripts/install-desktop.sh
```

Installs app icons, `rowser.desktop` into `${XDG_DATA_HOME:-$HOME/.local/share}`, and the `rowser` CLI symlink at `~/.local/bin/rowser`.

---

## Building on macOS

Rowser includes native macOS `AppKit` integration (`src/mac.rs` implementing `CefAppProtocol` / `CrAppControlProtocol`, dynamic `Chromium Embedded Framework.framework` loading, `Cmd` shortcuts, native screen-share picker, and `~/Library/Application Support/Rowser` storage). Pre-packaged `Rowser-macos-arm64` artifacts are also built by [GitHub Actions CI](https://github.com/abbottLane/rowser/actions/workflows/ci.yml).

```bash
xcode-select --install
brew install cmake ninja rustup

export CEF_PATH="$HOME/Library/Caches/cef"
cargo build --release
./scripts/bundle-macos.sh --release
open target/release/Rowser.app
```

---

## CLI Options & Storage

```bash
rowser [--data-dir <PATH>] [--url <URL>] [--devtools] [URL]
```

- `--data-dir <PATH>` (or `ROWSER_DATA_DIR`): Override where `workspace.json` and the Chromium `profile/` live (`$XDG_DATA_HOME/rowser` on Linux, `~/Library/Application Support/Rowser` on macOS).
- `--url <URL>`: Open a URL in a new active tab on startup.
- `--devtools`: Enable opt-in loopback remote debugging inspector.

---

## Keyboard Shortcuts

| Linux | macOS | Action |
|---|---|---|
| `Ctrl+1` | `⌘1` | Jump to permanent **GitHub PRs** pin |
| `Ctrl+2` | `⌘2` | Jump to permanent **Terminal** pin |
| `Ctrl+T` | `⌘T` | New tab (in current folder) |
| `Ctrl+W` | `⌘W` | Close active tab |
| `Ctrl+Shift+T` | `⇧⌘T` | Reopen last closed tab |
| `Ctrl+L` | `⌘L` | Focus address bar (omnibox) |
| `Ctrl+B` | `⌘B` | Switch back and forth between the last two viewed tabs, including terminals. On Linux this takes precedence over the shell or tmux binding. |
| `Ctrl+Shift+B` | `⇧⌘B` | Toggle left sidebar |
| `Ctrl+Shift+F` | `⇧⌘F` | New folder in sidebar |
| `Ctrl+Shift+P` | `⇧⌘P` | Toggle Window-in-Window PiP Mini Deck |
| `Ctrl++` / `Ctrl+-` / `Ctrl+0` | `⌘+` / `⌘-` / `⌘0` | Zoom in / Zoom out / Reset zoom to 100% |
| `Ctrl+,` | `⌘,` | Open Settings (`rowser://settings`) |
| `Ctrl+R` or `F5` | `⌘R` or `F5` | Reload active tab |
| `Alt+Left` / `Alt+Right` | `⌥←` / `⌥→` | Back / Forward |
| `Ctrl+Tab` / `Ctrl+Shift+Tab` | `⌘Tab` / `⇧⌘Tab` (normally intercepted by the macOS app switcher) | Next / Previous tab |
| `F12` or `Ctrl+Shift+I` | `F12` or `⇧⌘I` | Open in-process Chromium DevTools |

---

## Architecture

- `src/model/` — Pure Rust workspace state machine (`WorkspaceStore`), nested folder cycle protection, undo-close stack, URL normalization, and atomic crash-safe JSON persistence (`WorkspacePersistence`).
- `src/cef_app/` — CEF Views window & layout (`window.rs`, `controller.rs`, `handlers.rs`), `rowser://` custom scheme & strict CSP (`scheme.rs`), Window-in-Window PiP (`pip.rs`), site permissions (`permissions.rs`), macOS screen-share picker (`display_share.rs`), and the renderer IPC bridge for agent page extraction/screenshots (`bridge.rs`).
- `src/github.rs` — Background `gh api graphql` poller & parser for the permanent GitHub PRs dashboard.
- `src/terminal.rs` & `src/terminal/` — PTY session host, skin palette sync, local Unix socket CLI bridge, Herdr workspace linker, and one-time Pi pairing.
- `src/audio.rs` — Pure-Rust Radix-2 FFT spectrum analyzer, zero-crossing oscilloscope, PipeWire/PulseAudio monitor capture, and MPRIS D-Bus Now-Playing metadata reader.
- `src/wake_lock.rs` — Cross-platform display wake lock (`systemd-inhibit` / macOS power assertion) held during PiP playback.
- `src/mac.rs` — Native macOS `NSApplication` / `CefAppProtocol` delegate.
- `src/ui/` — Self-contained HTML/CSS/JS chrome (`skin.css`, `sidebar.html`, `toolbar.html`, `newtab.html`, `github.html`, `terminal.html`, `settings.html`, `pip_bar.html`, plus offline-bundled MIT-licensed `@xterm/xterm` 6.0.0, `@xterm/addon-fit` 0.11.0, and `@xterm/addon-web-links` 0.12.0).
- `integrations/pi/` — Bundled agent extension (`rowser.ts`, loaded by Pi and omp) and Pi launcher; `integrations/omp/` — omp launcher.

---

## Tests

```bash
CEF_PATH="$HOME/.local/share/cef" cargo test

# Optional: clean-launch & reconnect tests against installed Pi and omp agents
PI_ROOT="$(npm root -g)/@earendil-works/pi-coding-agent" cargo test --release -- --include-ignored
```

## License

Rowser is licensed under the [MIT License](LICENSE).

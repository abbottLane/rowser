use cef::*;

pub const PIP_BAR_URL: &str = "rowser://ui/pip_bar.html";
pub const PIP_BAR_HEIGHT: i32 = 26;

// Browser <-> Renderer internal ProcessMessage channel names
pub const MSG_PROBE_VIDEO: &str = "rowser_probe_video";
pub const MSG_VIDEO_PROBE_RESULT: &str = "rowser_video_probe_result";
pub const MSG_PIP_CSS_ENTER: &str = "rowser_pip_css_enter";
pub const MSG_PIP_CSS_EXIT: &str = "rowser_pip_css_exit";
pub const MSG_PIP_TOGGLE_PLAY: &str = "rowser_pip_toggle_play";
pub const MSG_PIP_PAUSE: &str = "rowser_pip_pause";

/// Maps a persisted size preset (`"sm"`, `"md"`, `"lg"`) to `(width, height)` in DIPs
/// (16:9 video frame + 26px Cyberpunk Winamp Mini Deck header bar).
pub fn pip_dimensions(size_preset: &str) -> Size {
    match size_preset {
        "sm" => Size {
            width: 272,
            height: 179,
        },
        "lg" => Size {
            width: 448,
            height: 278,
        },
        _ => Size {
            width: 336,
            height: 215,
        },
    }
}

/// Scales the PiP size down gracefully when the host window is small (e.g. a narrow Hyprland tile)
/// so the floating player never crowds out the page you're browsing.
pub fn pip_clamped_size(size_preset: &str, win_size: &Size) -> Size {
    let base = pip_dimensions(size_preset);
    if win_size.width <= 0 || win_size.height <= 0 {
        return base;
    }
    let max_w = ((win_size.width as f32) * 0.52).round() as i32;
    let max_h = ((win_size.height as f32) * 0.58).round() as i32;
    let w = base.width.min(max_w.max(220)).max(220);
    let video_h = ((w as f32) * 9.0 / 16.0).round() as i32;
    let h = (video_h + PIP_BAR_HEIGHT).min(max_h.max(150)).max(150);
    Size {
        width: w,
        height: h,
    }
}

/// Computes the snapped corner position in parent window coordinates, avoiding the
/// 48px top toolbar and left sidebar.
pub fn pip_corner_position(
    corner: &str,
    win_size: &Size,
    pip_size: &Size,
    sidebar_collapsed: bool,
    sidebar_width: i32,
) -> Point {
    let margin = 14;
    let left_x = if sidebar_collapsed {
        margin
    } else {
        sidebar_width + margin
    };
    let right_x = (win_size.width - pip_size.width - margin).max(margin);
    let top_y = 48 + margin;
    let bottom_y = (win_size.height - pip_size.height - margin).max(top_y);

    let raw = match corner {
        "bottom-left" => Point {
            x: left_x,
            y: bottom_y,
        },
        "top-left" => Point {
            x: left_x,
            y: top_y,
        },
        "top-right" => Point {
            x: right_x,
            y: top_y,
        },
        _ => Point {
            x: right_x,
            y: bottom_y,
        },
    };
    clamp_pip_position(&raw, win_size, pip_size)
}

/// Clamps any free-dragged PiP position cleanly inside the Rowser window bounds so the
/// drag bar can never be lost off-screen.
pub fn clamp_pip_position(pos: &Point, win_size: &Size, pip_size: &Size) -> Point {
    if win_size.width <= 0 || win_size.height <= 0 {
        return pos.clone();
    }
    let pad = 4;
    let max_x = (win_size.width - pip_size.width - pad).max(pad);
    let max_y = (win_size.height - pip_size.height - pad).max(pad);
    Point {
        x: pos.x.clamp(pad, max_x),
        y: pos.y.clamp(pad, max_y),
    }
}

wrap_browser_view_delegate! {
    pub struct PipBarViewDelegate {}

    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size {
                width: 360,
                height: PIP_BAR_HEIGHT,
            }
        }

        fn minimum_size(&self, _view: Option<&mut View>) -> Size {
            Size {
                width: 200,
                height: PIP_BAR_HEIGHT,
            }
        }

        fn maximum_size(&self, _view: Option<&mut View>) -> Size {
            Size {
                width: 2000,
                height: PIP_BAR_HEIGHT,
            }
        }
    }

    impl BrowserViewDelegate {
        fn browser_runtime_style(&self) -> RuntimeStyle {
            RuntimeStyle::ALLOY
        }
    }
}

/// Evaluated in the renderer via `V8Context::eval` (isolated from untrusted web scripts).
/// Returns `"1"` if the document currently has an actively playing, non-tiny `<video>`.
pub const JS_PROBE_PLAYING_VIDEO: &str = r#"(function(){
  try {
    function collectVideos(root, out) {
      if (!root || !root.querySelectorAll) return;
      var list = root.querySelectorAll('video');
      for (var i = 0; i < list.length; i++) out.push(list[i]);
      var all = root.querySelectorAll('*');
      for (var j = 0; j < all.length; j++) {
        if (all[j].shadowRoot) collectVideos(all[j].shadowRoot, out);
      }
      var frames = root.querySelectorAll('iframe');
      for (var k = 0; k < frames.length; k++) {
        try {
          if (frames[k].contentDocument) collectVideos(frames[k].contentDocument, out);
        } catch (_) {}
      }
    }
    var videos = [];
    collectVideos(document, videos);
    for (var i = 0; i < videos.length; i++) {
      var v = videos[i];
      if (!v.paused && !v.ended && v.readyState >= 2) {
        var r = v.getBoundingClientRect();
        var vw = v.videoWidth || r.width;
        var vh = v.videoHeight || r.height;
        if (vw >= 160 && vh >= 90 && r.width >= 140 && r.height >= 75) {
          return "1";
        }
      }
    }
    return "0";
  } catch (_) {
    return "0";
  }
})()"#;

/// Injects reversible full-bleed video focus styling for YouTube, Netflix, Twitch,
/// X, Disney+, Prime Video, Hulu, Vimeo, and any generic HTML5 `<video>` player.
///
/// Marks only the playing `<video>` and its actual DOM ancestor chain so sibling
/// wrappers (such as YouTube's `#primary-inner`) can never paint over the video.
pub const JS_ENTER_PIP_VIDEO_FOCUS: &str = r#"(function(){
  try {
    var existing = document.getElementById('__rowser_pip_style__');
    if (existing) existing.remove();
    document.querySelectorAll('[data-rowser-pip-video]').forEach(function(el){ el.removeAttribute('data-rowser-pip-video'); });
    document.querySelectorAll('[data-rowser-pip-ancestor]').forEach(function(el){ el.removeAttribute('data-rowser-pip-ancestor'); });

    function collectVideos(root, out) {
      if (!root || !root.querySelectorAll) return;
      var list = root.querySelectorAll('video');
      for (var i = 0; i < list.length; i++) out.push(list[i]);
      var all = root.querySelectorAll('*');
      for (var j = 0; j < all.length; j++) {
        if (all[j].shadowRoot) collectVideos(all[j].shadowRoot, out);
      }
    }
    var videos = [];
    collectVideos(document, videos);
    if (!videos.length) return "0";

    var best = null;
    var bestScore = -1;
    for (var i = 0; i < videos.length; i++) {
      var v = videos[i];
      var r = v.getBoundingClientRect();
      var area = Math.max(1, r.width * r.height);
      var playingBonus = (!v.paused && !v.ended && v.readyState >= 2) ? 1e9 : 0;
      var score = playingBonus + area;
      if (score > bestScore) { bestScore = score; best = v; }
    }
    if (!best) return "0";

    best.setAttribute('data-rowser-pip-video', '1');
    var cur = best.parentElement;
    while (cur && cur !== document.documentElement) {
      cur.setAttribute('data-rowser-pip-ancestor', '1');
      cur = cur.parentElement;
    }

    var css = [
      'html, body { overflow: hidden !important; background: #000 !important; }',
      '#cinematics, #cinematics-container { visibility: hidden !important; }',
      '[data-rowser-pip-ancestor="1"] {',
      '  position: static !important; overflow: visible !important; contain: none !important;',
      '  clip: auto !important; clip-path: none !important; transform: none !important;',
      '  filter: none !important; perspective: none !important; isolation: auto !important;',
      '  z-index: auto !important; visibility: visible !important; opacity: 1 !important;',
      '}',
      '[data-rowser-pip-video="1"] {',
      '  position: fixed !important; inset: 0 !important; left: 0 !important; top: 0 !important;',
      '  width: 100vw !important; height: 100vh !important;',
      '  max-width: 100vw !important; max-height: 100vh !important;',
      '  min-width: 0 !important; min-height: 0 !important;',
      '  margin: 0 !important; padding: 0 !important;',
      '  object-fit: contain !important; background: #000 !important;',
      '  z-index: 2147483647 !important; visibility: visible !important; opacity: 1 !important;',
      '}'
    ].join('\n');

    var style = document.createElement('style');
    style.id = '__rowser_pip_style__';
    style.textContent = css;
    (document.head || document.documentElement).appendChild(style);
    if (best.paused && !best.ended && best.readyState >= 2) {
      try { best.play().catch(function(){}); } catch (_) {}
    }
    return "1";
  } catch (_) {
    return "0";
  }
})()"#;

/// Restores the full page layout cleanly when docking back from Window-in-Window.
pub const JS_EXIT_PIP_VIDEO_FOCUS: &str = r#"(function(){
  try {
    var existing = document.getElementById('__rowser_pip_style__');
    if (existing) existing.remove();
    document.querySelectorAll('[data-rowser-pip-video]').forEach(function(el){ el.removeAttribute('data-rowser-pip-video'); });
    document.querySelectorAll('[data-rowser-pip-ancestor]').forEach(function(el){ el.removeAttribute('data-rowser-pip-ancestor'); });
  } catch (_) {}
})()"#;

/// Toggles play/pause on the primary video element.
pub const JS_TOGGLE_PLAY_VIDEO: &str = r#"(function(){
  try {
    var v = document.querySelector('[data-rowser-pip-video="1"]');
    if (!v) {
      var list = document.querySelectorAll('video');
      var bestArea = -1;
      for (var i = 0; i < list.length; i++) {
        var r = list[i].getBoundingClientRect();
        var a = r.width * r.height + (!list[i].paused ? 1e8 : 0);
        if (a > bestArea) { bestArea = a; v = list[i]; }
      }
    }
    if (v) {
      if (v.paused) { v.play().catch(function(){}); }
      else { v.pause(); }
    }
  } catch (_) {}
})()"#;

/// Pauses all playing `<video>` elements (used when closing the mini-window with `×`).
pub const JS_PAUSE_ALL_VIDEOS: &str = r#"(function(){
  try {
    document.querySelectorAll('video').forEach(function(v){
      try { if (!v.paused) v.pause(); } catch (_) {}
    });
  } catch (_) {}
})()"#;

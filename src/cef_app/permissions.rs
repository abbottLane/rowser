//! Camera / microphone / screen-share permission requests (e.g. Google Meet's
//! getUserMedia and getDisplayMedia).
//!
//! With Alloy-style browsers CEF denies media access unless the client handles it, so
//! web tabs route both CEF hooks here: `on_show_permission_prompt` (CAMERA_STREAM /
//! MIC_STREAM content permissions) and `on_request_media_access_permission` (the actual
//! device capture). Undecided requests wait for the user to answer the toolbar prompt;
//! camera/mic answers are remembered per origin until Rowser quits. Screen sharing is
//! asked every time (like Chrome's picker); Alloy-style CEF has no source picker, so an
//! approved getDisplayMedia shares the entire main screen.

use cef::*;
use std::collections::HashMap;

use std::time::{Duration, Instant};

use super::display_share::{self, DisplaySource};
use crate::model::PermissionPrompt;

/// How long a picked screen-share source pre-approves the page's follow-up capture request.
const PICK_APPROVAL_WINDOW: Duration = Duration::from_secs(30);

const MEDIA_AUDIO: u32 = sys::cef_media_access_permission_types_t::CEF_MEDIA_PERMISSION_DEVICE_AUDIO_CAPTURE as u32;
const MEDIA_VIDEO: u32 = sys::cef_media_access_permission_types_t::CEF_MEDIA_PERMISSION_DEVICE_VIDEO_CAPTURE as u32;
const DESKTOP_AUDIO: u32 =
    sys::cef_media_access_permission_types_t::CEF_MEDIA_PERMISSION_DESKTOP_AUDIO_CAPTURE as u32;
const DESKTOP_VIDEO: u32 =
    sys::cef_media_access_permission_types_t::CEF_MEDIA_PERMISSION_DESKTOP_VIDEO_CAPTURE as u32;
const PROMPT_CAMERA: u32 = sys::cef_permission_request_types_t::CEF_PERMISSION_TYPE_CAMERA_STREAM as u32;
const PROMPT_CAMERA_PTZ: u32 =
    sys::cef_permission_request_types_t::CEF_PERMISSION_TYPE_CAMERA_PAN_TILT_ZOOM as u32;
const PROMPT_MIC: u32 = sys::cef_permission_request_types_t::CEF_PERMISSION_TYPE_MIC_STREAM as u32;

/// Which capture devices a request wants.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MediaKinds {
    pub camera: bool,
    pub microphone: bool,
    /// getDisplayMedia (screen sharing).
    pub screen: bool,
}

impl MediaKinds {
    /// Bits from `on_request_media_access_permission`: device capture (getUserMedia) or
    /// screen capture (getDisplayMedia, which always includes desktop video). Returns
    /// `None` for anything else, which keeps CEF's default handling (deny).
    pub fn from_media_mask(mask: u32) -> Option<Self> {
        if mask & DESKTOP_VIDEO != 0 {
            if mask & !(DESKTOP_VIDEO | DESKTOP_AUDIO) != 0 {
                return None;
            }
            return Some(Self { camera: false, microphone: false, screen: true });
        }
        if mask == 0 || mask & !(MEDIA_AUDIO | MEDIA_VIDEO) != 0 {
            return None;
        }
        Some(Self {
            camera: mask & MEDIA_VIDEO != 0,
            microphone: mask & MEDIA_AUDIO != 0,
            screen: false,
        })
    }

    /// Permission-prompt bits from `on_show_permission_prompt`. Returns `None` if the
    /// prompt includes non-media permissions (left to CEF's default handling).
    pub fn from_prompt_mask(mask: u32) -> Option<Self> {
        let camera_bits = PROMPT_CAMERA | PROMPT_CAMERA_PTZ;
        if mask == 0 || mask & !(camera_bits | PROMPT_MIC) != 0 {
            return None;
        }
        Some(Self {
            camera: mask & camera_bits != 0,
            microphone: mask & PROMPT_MIC != 0,
            screen: false,
        })
    }
}

/// How to answer CEF once the user (or a remembered decision) has decided.
pub enum PermissionReply {
    Media { callback: MediaAccessCallback, mask: u32 },
    Prompt { callback: PermissionPromptCallback, prompt_id: u64 },
    /// Rowser's own screen-share picker (display_share.rs): answered over IPC with the
    /// chosen source id, or "" when cancelled.
    DisplayPick { frame: Frame, request_id: i32, chosen: Option<String> },
}

impl PermissionReply {
    /// Must be called without holding the controller lock: CEF may re-enter.
    pub fn answer(self, allow: bool) {
        match self {
            // getDisplayMedia: grant screen video only (CEF shares the entire main screen;
            // system audio is skipped). It may return a subset as long as video is in it.
            Self::Media { callback, mask } if allow && mask & DESKTOP_VIDEO != 0 => {
                callback.cont(DESKTOP_VIDEO)
            }
            // getUserMedia requires the allowed set to equal the requested set.
            Self::Media { callback, mask } if allow => callback.cont(mask),
            Self::Media { callback, .. } => callback.cancel(),
            Self::Prompt { callback, .. } => callback.cont(if allow {
                PermissionRequestResult::ACCEPT
            } else {
                PermissionRequestResult::DENY
            }),
            Self::DisplayPick { frame, request_id, chosen } => {
                let source = if allow { chosen.unwrap_or_default() } else { String::new() };
                display_share::reply_to_page(&frame, request_id, &source);
            }
        }
    }
}

struct Pending {
    id: u64,
    tab_id: String,
    browser_id: i32,
    origin: String,
    kinds: MediaKinds,
    reply: PermissionReply,
    sources: Vec<DisplaySource>,
}

/// Per-origin, per-device answers for this session (`None` = not asked yet).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Decision {
    camera: Option<bool>,
    microphone: Option<bool>,
}

impl Decision {
    /// `Some(allowed)` once every requested device has an answer.
    fn verdict(&self, kinds: MediaKinds) -> Option<bool> {
        if kinds.screen {
            return None; // screen sharing is never remembered
        }
        let mut allowed = true;
        for (wanted, answer) in [(kinds.camera, self.camera), (kinds.microphone, self.microphone)] {
            if wanted {
                allowed &= answer?;
            }
        }
        Some(allowed)
    }
}

/// Normalizes `https://meet.google.com/` and `https://meet.google.com` to one key.
pub fn origin_key(origin: &str) -> String {
    origin.trim().trim_end_matches('/').to_ascii_lowercase()
}

#[derive(Default)]
pub struct MediaPermissions {
    pending: Vec<Pending>,
    decisions: HashMap<String, Decision>,
    next_id: u64,
    /// Browsers whose next desktop-capture request was just approved in the picker.
    picked: HashMap<i32, Instant>,
}

impl MediaPermissions {
    /// Queues a request, or returns its reply with the remembered answer to send now.
    pub fn request(
        &mut self,
        tab_id: &str,
        browser_id: i32,
        origin: &str,
        kinds: MediaKinds,
        reply: PermissionReply,
    ) -> Option<(PermissionReply, bool)> {
        let origin = origin_key(origin);
        if kinds.screen
            && self
                .picked
                .remove(&browser_id)
                .is_some_and(|at| at.elapsed() < PICK_APPROVAL_WINDOW)
        {
            return Some((reply, true)); // the source was just chosen in Rowser's picker
        }
        if let Some(allow) = self.decisions.get(&origin).and_then(|d| d.verdict(kinds)) {
            return Some((reply, allow));
        }
        self.push(tab_id, browser_id, origin, kinds, reply, Vec::new());
        None
    }

    /// Queues a screen-share picker prompt (always asked, never remembered).
    pub fn request_display_pick(
        &mut self,
        tab_id: &str,
        browser_id: i32,
        origin: &str,
        frame: Frame,
        request_id: i32,
        sources: Vec<DisplaySource>,
    ) {
        // Prevent a page from flooding pending display-pick prompts: allow at most 1 per browser.
        if self
            .pending
            .iter()
            .any(|p| p.browser_id == browser_id && p.kinds.screen)
        {
            display_share::reply_to_page(&frame, request_id, "");
            return;
        }
        let kinds = MediaKinds { camera: false, microphone: false, screen: true };
        let reply = PermissionReply::DisplayPick { frame, request_id, chosen: None };
        self.push(tab_id, browser_id, origin_key(origin), kinds, reply, sources);
    }

    fn push(
        &mut self,
        tab_id: &str,
        browser_id: i32,
        origin: String,
        kinds: MediaKinds,
        reply: PermissionReply,
        sources: Vec<DisplaySource>,
    ) {
        self.next_id += 1;
        self.pending.push(Pending {
            id: self.next_id,
            tab_id: tab_id.to_string(),
            browser_id,
            origin,
            kinds,
            reply,
            sources,
        });
    }

    /// True if pending prompt `id` is a screen-share request.
    pub fn is_screen_request(&self, id: u64) -> bool {
        self.pending.iter().any(|p| p.id == id && p.kinds.screen)
    }

    /// Records the user's answer to prompt `id` and returns every pending reply that is
    /// now decided (other camera/mic requests from the same site are answered together;
    /// a screen-share answer applies to that request only).
    pub fn resolve(
        &mut self,
        id: u64,
        allow: bool,
        source_id: Option<&str>,
    ) -> Vec<(PermissionReply, bool)> {
        let Some(index) = self.pending.iter().position(|p| p.id == id) else {
            return Vec::new();
        };
        if self.pending[index].kinds.screen {
            let p = self.pending.remove(index);
            let mut reply = p.reply;
            let mut allow = allow;
            if let PermissionReply::DisplayPick { chosen, .. } = &mut reply {
                // Only accept a source that was actually offered.
                let source = source_id.filter(|s| {
                    display_share::is_valid_source_id(s) && p.sources.iter().any(|o| o.id == *s)
                });
                allow &= source.is_some();
                if allow {
                    *chosen = source.map(str::to_string);
                    self.picked.insert(p.browser_id, Instant::now());
                }
            }
            return vec![(reply, allow)];
        }
        let p = &self.pending[index];
        let (origin, kinds) = (p.origin.clone(), p.kinds);
        let decision = self.decisions.entry(origin).or_default();
        if kinds.camera {
            decision.camera = Some(allow);
        }
        if kinds.microphone {
            decision.microphone = Some(allow);
        }
        self.take_where(|p, decisions| {
            decisions.get(&p.origin).and_then(|d| d.verdict(p.kinds))
        })
    }

    /// CEF dismissed a prompt itself (navigation, tab closed): forget it without replying.
    pub fn dismiss_prompt(&mut self, prompt_id: u64) -> bool {
        let before = self.pending.len();
        self.pending.retain(|p| {
            !matches!(p.reply, PermissionReply::Prompt { prompt_id: id, .. } if id == prompt_id)
        });
        self.pending.len() != before
    }

    /// A browser is closing or navigated to a new document: deny everything it was still
    /// waiting on.
    pub fn browser_closed(&mut self, browser_id: i32) -> Vec<(PermissionReply, bool)> {
        self.take_where(|p, _| (p.browser_id == browser_id).then_some(false))
    }

    /// The prompt to show in the toolbar for `tab_id`, if it has one waiting.
    pub fn prompt_for_tab(&self, tab_id: Option<&str>) -> Option<PermissionPrompt> {
        let tab_id = tab_id?;
        let p = self.pending.iter().find(|p| p.tab_id == tab_id)?;
        let mut kinds = p.kinds;
        if !kinds.screen {
            for other in self.pending.iter().filter(|o| {
                o.tab_id == tab_id && o.origin == p.origin && !o.kinds.screen
            }) {
                kinds.camera |= other.kinds.camera;
                kinds.microphone |= other.kinds.microphone;
            }
        }
        Some(PermissionPrompt {
            id: p.id,
            tab_id: p.tab_id.clone(),
            origin: p.origin.clone(),
            camera: kinds.camera,
            microphone: kinds.microphone,
            screen: kinds.screen,
            sources: p.sources.clone(),
        })
    }

    fn take_where(
        &mut self,
        mut verdict: impl FnMut(&Pending, &HashMap<String, Decision>) -> Option<bool>,
    ) -> Vec<(PermissionReply, bool)> {
        let mut out = Vec::new();
        let mut keep = Vec::with_capacity(self.pending.len());
        for p in self.pending.drain(..) {
            match verdict(&p, &self.decisions) {
                Some(allow) => out.push((p.reply, allow)),
                None => keep.push(p),
            }
        }
        self.pending = keep;
        out
    }
}

/// macOS: makes sure Rowser may record the screen before a share starts. Without the
/// Screen Recording permission the capture fails ("Could not start video source"), and
/// recent macOS no longer lets apps prompt for it, so if it's missing, register the
/// request and open System Settings > Privacy & Security > Screen & System Audio
/// Recording, where the user can enable Rowser (it takes effect after Rowser restarts).
/// Returns whether access is currently granted.
#[cfg(target_os = "macos")]
pub fn ensure_screen_capture_access() -> bool {
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGPreflightScreenCaptureAccess() -> bool;
        fn CGRequestScreenCaptureAccess() -> bool;
    }
    if unsafe { CGPreflightScreenCaptureAccess() || CGRequestScreenCaptureAccess() } {
        return true;
    }
    let _ = std::process::Command::new("open")
        .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture")
        .spawn();
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_map_to_devices_and_reject_other_permissions() {
        assert_eq!(
            MediaKinds::from_media_mask(MEDIA_AUDIO | MEDIA_VIDEO),
            Some(MediaKinds { camera: true, microphone: true, screen: false })
        );
        assert_eq!(
            MediaKinds::from_media_mask(MEDIA_AUDIO),
            Some(MediaKinds { camera: false, microphone: true, screen: false })
        );
        let screen = Some(MediaKinds { camera: false, microphone: false, screen: true });
        assert_eq!(MediaKinds::from_media_mask(DESKTOP_VIDEO), screen);
        assert_eq!(MediaKinds::from_media_mask(DESKTOP_VIDEO | DESKTOP_AUDIO), screen);
        // Desktop audio alone or mixed with device capture isn't a valid getDisplayMedia.
        assert_eq!(MediaKinds::from_media_mask(DESKTOP_AUDIO), None);
        assert_eq!(MediaKinds::from_media_mask(DESKTOP_VIDEO | MEDIA_AUDIO), None);
        assert_eq!(MediaKinds::from_media_mask(0), None);

        assert_eq!(
            MediaKinds::from_prompt_mask(PROMPT_CAMERA_PTZ | PROMPT_MIC),
            Some(MediaKinds { camera: true, microphone: true, screen: false })
        );
        let notifications = sys::cef_permission_request_types_t::CEF_PERMISSION_TYPE_NOTIFICATIONS as u32;
        assert_eq!(MediaKinds::from_prompt_mask(notifications), None);
        assert_eq!(MediaKinds::from_prompt_mask(PROMPT_CAMERA | notifications), None);
    }

    #[test]
    fn decisions_combine_per_device() {
        let both = MediaKinds { camera: true, microphone: true, screen: false };
        let mic = MediaKinds { camera: false, microphone: true, screen: false };
        let screen = MediaKinds { camera: false, microphone: false, screen: true };
        let undecided = Decision::default();
        assert_eq!(undecided.verdict(both), None);
        let mic_only = Decision { camera: None, microphone: Some(true) };
        assert_eq!(mic_only.verdict(mic), Some(true));
        assert_eq!(mic_only.verdict(both), None);
        let camera_blocked = Decision { camera: Some(false), microphone: Some(true) };
        assert_eq!(camera_blocked.verdict(both), Some(false));
        // Screen sharing is never auto-answered from camera/mic decisions.
        let all_allowed = Decision { camera: Some(true), microphone: Some(true) };
        assert_eq!(all_allowed.verdict(screen), None);
        assert_eq!(origin_key("HTTPS://meet.google.com/"), "https://meet.google.com");
    }
}

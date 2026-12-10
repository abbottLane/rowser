//! Camera / microphone permission requests (e.g. Google Meet's getUserMedia).
//!
//! With Alloy-style browsers CEF denies media access unless the client handles it, so
//! web tabs route both CEF hooks here: `on_show_permission_prompt` (CAMERA_STREAM /
//! MIC_STREAM content permissions) and `on_request_media_access_permission` (the actual
//! device capture). Undecided requests wait for the user to answer the toolbar prompt;
//! answers are remembered per origin until Rowser quits.

use cef::*;
use std::collections::HashMap;

use crate::model::PermissionPrompt;

const MEDIA_AUDIO: u32 = sys::cef_media_access_permission_types_t::CEF_MEDIA_PERMISSION_DEVICE_AUDIO_CAPTURE as u32;
const MEDIA_VIDEO: u32 = sys::cef_media_access_permission_types_t::CEF_MEDIA_PERMISSION_DEVICE_VIDEO_CAPTURE as u32;
const PROMPT_CAMERA: u32 = sys::cef_permission_request_types_t::CEF_PERMISSION_TYPE_CAMERA_STREAM as u32;
const PROMPT_CAMERA_PTZ: u32 =
    sys::cef_permission_request_types_t::CEF_PERMISSION_TYPE_CAMERA_PAN_TILT_ZOOM as u32;
const PROMPT_MIC: u32 = sys::cef_permission_request_types_t::CEF_PERMISSION_TYPE_MIC_STREAM as u32;

/// Which capture devices a request wants.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MediaKinds {
    pub camera: bool,
    pub microphone: bool,
}

impl MediaKinds {
    /// Device capture bits from `on_request_media_access_permission`. Returns `None` if
    /// anything else (e.g. desktop/screen capture, which Alloy can't pick) is requested.
    pub fn from_media_mask(mask: u32) -> Option<Self> {
        if mask == 0 || mask & !(MEDIA_AUDIO | MEDIA_VIDEO) != 0 {
            return None;
        }
        Some(Self {
            camera: mask & MEDIA_VIDEO != 0,
            microphone: mask & MEDIA_AUDIO != 0,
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
        })
    }
}

/// How to answer CEF once the user (or a remembered decision) has decided.
pub enum PermissionReply {
    Media { callback: MediaAccessCallback, mask: u32 },
    Prompt { callback: PermissionPromptCallback, prompt_id: u64 },
}

impl PermissionReply {
    /// Must be called without holding the controller lock: CEF may re-enter.
    pub fn answer(self, allow: bool) {
        match self {
            // getUserMedia requires the allowed set to equal the requested set.
            Self::Media { callback, mask } if allow => callback.cont(mask),
            Self::Media { callback, .. } => callback.cancel(),
            Self::Prompt { callback, .. } => callback.cont(if allow {
                PermissionRequestResult::ACCEPT
            } else {
                PermissionRequestResult::DENY
            }),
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
        if let Some(allow) = self.decisions.get(&origin).and_then(|d| d.verdict(kinds)) {
            return Some((reply, allow));
        }
        self.next_id += 1;
        self.pending.push(Pending {
            id: self.next_id,
            tab_id: tab_id.to_string(),
            browser_id,
            origin,
            kinds,
            reply,
        });
        None
    }

    /// Records the user's answer to prompt `id` and returns every pending reply that is
    /// now decided (other requests from the same site are answered together).
    pub fn resolve(&mut self, id: u64, allow: bool) -> Vec<(PermissionReply, bool)> {
        let Some(p) = self.pending.iter().find(|p| p.id == id) else {
            return Vec::new();
        };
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
        for other in self.pending.iter().filter(|o| o.tab_id == tab_id && o.origin == p.origin) {
            kinds.camera |= other.kinds.camera;
            kinds.microphone |= other.kinds.microphone;
        }
        Some(PermissionPrompt {
            id: p.id,
            tab_id: p.tab_id.clone(),
            origin: p.origin.clone(),
            camera: kinds.camera,
            microphone: kinds.microphone,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_map_to_devices_and_reject_other_permissions() {
        assert_eq!(
            MediaKinds::from_media_mask(MEDIA_AUDIO | MEDIA_VIDEO),
            Some(MediaKinds { camera: true, microphone: true })
        );
        assert_eq!(
            MediaKinds::from_media_mask(MEDIA_AUDIO),
            Some(MediaKinds { camera: false, microphone: true })
        );
        let desktop = sys::cef_media_access_permission_types_t::CEF_MEDIA_PERMISSION_DESKTOP_VIDEO_CAPTURE as u32;
        assert_eq!(MediaKinds::from_media_mask(desktop | MEDIA_AUDIO), None);
        assert_eq!(MediaKinds::from_media_mask(0), None);

        assert_eq!(
            MediaKinds::from_prompt_mask(PROMPT_CAMERA_PTZ | PROMPT_MIC),
            Some(MediaKinds { camera: true, microphone: true })
        );
        let notifications = sys::cef_permission_request_types_t::CEF_PERMISSION_TYPE_NOTIFICATIONS as u32;
        assert_eq!(MediaKinds::from_prompt_mask(notifications), None);
        assert_eq!(MediaKinds::from_prompt_mask(PROMPT_CAMERA | notifications), None);
    }

    #[test]
    fn decisions_combine_per_device() {
        let both = MediaKinds { camera: true, microphone: true };
        let mic = MediaKinds { camera: false, microphone: true };
        let undecided = Decision::default();
        assert_eq!(undecided.verdict(both), None);
        let mic_only = Decision { camera: None, microphone: Some(true) };
        assert_eq!(mic_only.verdict(mic), Some(true));
        assert_eq!(mic_only.verdict(both), None);
        let camera_blocked = Decision { camera: Some(false), microphone: Some(true) };
        assert_eq!(camera_blocked.verdict(both), Some(false));
        assert_eq!(origin_key("HTTPS://meet.google.com/"), "https://meet.google.com");
    }
}

//! Display wake lock held while a Picture-in-Picture video is playing.
//!
//! Chromium only holds its own "Video Wake Lock" while the page is visible. Rowser's PiP
//! lives in Rowser's window (or its pop-out), so once Rowser is hidden, covered, or on
//! another Space, Chromium drops the lock and the display can idle-sleep and lock (Slack
//! and similar apps then mark the user away). Chrome's floating PiP window keeps its lock
//! while the video plays, so Rowser mirrors that with an explicit lock.

/// Keeps the display (and therefore the session) from idling while held.
#[derive(Default)]
pub struct DisplayWakeLock {
    #[cfg(target_os = "macos")]
    assertion: Option<u32>,
    #[cfg(target_os = "linux")]
    inhibitor: Option<std::process::Child>,
}

impl DisplayWakeLock {
    pub fn is_held(&self) -> bool {
        #[cfg(target_os = "macos")]
        return self.assertion.is_some();
        #[cfg(target_os = "linux")]
        return self.inhibitor.is_some();
        #[allow(unreachable_code)]
        false
    }

    /// Acquires the lock if it isn't held yet (`reason` is shown by `pmset -g assertions`
    /// / `systemd-inhibit --list`).
    pub fn acquire(&mut self, reason: &str) {
        if self.is_held() {
            return;
        }
        #[cfg(target_os = "macos")]
        {
            self.assertion = macos::create_display_assertion(reason);
        }
        #[cfg(target_os = "linux")]
        {
            self.inhibitor = linux::spawn_idle_inhibitor(reason);
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        let _ = reason;
    }

    pub fn release(&mut self) {
        #[cfg(target_os = "macos")]
        if let Some(id) = self.assertion.take() {
            macos::release_assertion(id);
        }
        #[cfg(target_os = "linux")]
        if let Some(mut child) = self.inhibitor.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for DisplayWakeLock {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use objc2_foundation::NSString;

    type IOPMAssertionID = u32;
    type IOReturn = i32;
    const IOPM_ASSERTION_LEVEL_ON: u32 = 255;

    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        fn IOPMAssertionCreateWithName(
            assertion_type: *const NSString,
            level: u32,
            name: *const NSString,
            id: *mut IOPMAssertionID,
        ) -> IOReturn;
        fn IOPMAssertionRelease(id: IOPMAssertionID) -> IOReturn;
    }

    /// The same assertion type Chrome uses for its "Video Wake Lock".
    pub fn create_display_assertion(reason: &str) -> Option<IOPMAssertionID> {
        let kind = NSString::from_str("PreventUserIdleDisplaySleep");
        let name = NSString::from_str(reason);
        let mut id: IOPMAssertionID = 0;
        // NSString is toll-free bridged to CFStringRef.
        let status = unsafe {
            IOPMAssertionCreateWithName(&*kind, IOPM_ASSERTION_LEVEL_ON, &*name, &mut id)
        };
        (status == 0).then_some(id)
    }

    pub fn release_assertion(id: IOPMAssertionID) {
        unsafe {
            IOPMAssertionRelease(id);
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::process::{Child, Command, Stdio};

    /// Blocks logind/idle-daemon (e.g. hypridle) idle actions via `systemd-inhibit`. The
    /// inhibitor's command exits on its own if Rowser dies, so a crash can't leave it behind.
    pub fn spawn_idle_inhibitor(reason: &str) -> Option<Child> {
        let rowser_pid = std::process::id().to_string();
        Command::new("systemd-inhibit")
            .args([
                "--what=idle",
                "--who=Rowser",
                &format!("--why={reason}"),
                "--mode=block",
                "sh",
                "-c",
                "while kill -0 \"$0\" 2>/dev/null; do sleep 5; done",
                &rowser_pid,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok()
    }
}

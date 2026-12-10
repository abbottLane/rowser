//! macOS AppKit / `NSApplication` integration required by CEF.
//!
//! Chromium / CEF requires the host process's `NSApplication` singleton to
//! implement `CefAppProtocol` (`CrAppProtocol` + `CrAppControlProtocol`) so
//! Chromium's message pump can track re-entrant `sendEvent:` calls and perform
//! orderly shutdown on `terminate:`.

use std::cell::Cell;

use cef::application_mac::{CefAppProtocol, CrAppControlProtocol, CrAppProtocol};
use objc2::{
    ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, extern_methods,
    msg_send,
    rc::Retained,
    runtime::{AnyObject, Bool, NSObject, NSObjectProtocol, ProtocolObject},
};
use objc2_app_kit::{
    NSApp, NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate,
    NSApplicationTerminateReply, NSEvent,
};

#[derive(Default)]
pub struct RowserApplicationIvars {
    handling_send_event: Cell<Bool>,
}

define_class!(
    #[unsafe(super(NSApplication))]
    #[ivars = RowserApplicationIvars]
    pub struct RowserApplication;

    impl RowserApplication {
        #[unsafe(method(sendEvent:))]
        unsafe fn send_event(&self, event: &NSEvent) {
            let was_sending_event = self.is_handling_send_event();
            if !was_sending_event {
                self.set_handling_send_event(true);
            }

            let _: () = msg_send![super(self), sendEvent: event];

            if !was_sending_event {
                self.set_handling_send_event(false);
            }
        }

        /// Override `terminate:` so Cmd+Q / Dock Quit exits CEF's message loop
        /// cleanly and flushes cookies/storage in `cef::shutdown()`.
        #[unsafe(method(terminate:))]
        unsafe fn terminate(&self, _sender: Option<&AnyObject>) {
            cef::quit_message_loop();
        }
    }

    unsafe impl CrAppControlProtocol for RowserApplication {
        #[unsafe(method(setHandlingSendEvent:))]
        unsafe fn _set_handling_send_event(&self, handling_send_event: Bool) {
            self.ivars().handling_send_event.set(handling_send_event);
        }
    }

    unsafe impl CrAppProtocol for RowserApplication {
        #[unsafe(method(isHandlingSendEvent))]
        unsafe fn _is_handling_send_event(&self) -> Bool {
            self.ivars().handling_send_event.get()
        }
    }

    unsafe impl CefAppProtocol for RowserApplication {}
);

impl RowserApplication {
    extern_methods! {
        #[unsafe(method(sharedApplication))]
        fn shared_application() -> Retained<Self>;

        #[unsafe(method(setHandlingSendEvent:))]
        fn set_handling_send_event(&self, handling_send_event: bool);

        #[unsafe(method(isHandlingSendEvent))]
        fn is_handling_send_event(&self) -> bool;
    }
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    pub struct RowserAppDelegate;

    unsafe impl NSObjectProtocol for RowserAppDelegate {}

    unsafe impl NSApplicationDelegate for RowserAppDelegate {
        #[unsafe(method(applicationShouldTerminate:))]
        unsafe fn application_should_terminate(
            &self,
            _sender: &NSApplication,
        ) -> NSApplicationTerminateReply {
            NSApplicationTerminateReply::TerminateNow
        }

        #[unsafe(method(applicationSupportsSecureRestorableState:))]
        unsafe fn application_supports_secure_restorable_state(
            &self,
            _sender: &NSApplication,
        ) -> Bool {
            Bool::YES
        }
    }
);

impl RowserAppDelegate {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = RowserAppDelegate::alloc(mtm).set_ivars(());
        unsafe { msg_send![super(this), init] }
    }
}

/// Registers `RowserApplication` as the process's `NSApplication` singleton.
/// Must be called on the main thread before `cef::initialize()`.
pub fn setup_application() {
    let _ = RowserApplication::shared_application();
    let mtm = MainThreadMarker::new().expect("Rowser must initialize on the main thread");
    let app = NSApp(mtm);
    assert!(app.isKindOfClass(RowserApplication::class()));
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
}

/// Installs the `NSApplicationDelegate` and keeps it alive for the duration of
/// the message loop.
pub fn setup_app_delegate() -> Retained<RowserAppDelegate> {
    let mtm = MainThreadMarker::new().expect("Rowser must initialize on the main thread");
    let delegate = RowserAppDelegate::new(mtm);
    let proto = ProtocolObject::<dyn NSApplicationDelegate>::from_retained(delegate.clone());
    let app = NSApp(mtm);
    assert!(app.isKindOfClass(RowserApplication::class()));
    app.setDelegate(Some(&proto));
    delegate
}

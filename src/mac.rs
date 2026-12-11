//! macOS AppKit / `NSApplication` integration required by CEF.
//!
//! Chromium / CEF requires the host process's `NSApplication` singleton to
//! implement `CefAppProtocol` (`CrAppProtocol` + `CrAppControlProtocol`) so
//! Chromium's message pump can track re-entrant `sendEvent:` calls and perform
//! orderly shutdown on `terminate:`.

use std::cell::Cell;
use std::sync::Mutex;

use cef::application_mac::{CefAppProtocol, CrAppControlProtocol, CrAppProtocol};
use objc2::{
    ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, extern_methods,
    msg_send,
    rc::Retained,
    runtime::{AnyObject, Bool, NSObject, NSObjectProtocol, ProtocolObject, Sel},
    sel,
};
use objc2_app_kit::{
    NSApp, NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate,
    NSApplicationTerminateReply, NSEvent, NSEventModifierFlags, NSMenu, NSMenuItem,
};
use objc2_foundation::{NSArray, NSString, NSURL};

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

        /// Links (and HTML files) opened from other apps while Rowser is the default browser.
        /// macOS delivers these here, including the link that launched Rowser.
        #[unsafe(method(application:openURLs:))]
        unsafe fn application_open_urls(&self, _application: &NSApplication, urls: &NSArray<NSURL>) {
            for url in urls.iter() {
                if let Some(s) = url.absoluteString() {
                    deliver_open_url(s.to_string());
                }
            }
        }
    }
);

/// Where links opened by other apps go: queued until the browser installs its handler.
enum OpenUrlSink {
    Pending(Vec<String>),
    Ready(Box<dyn Fn(String) + Send>),
}

static OPEN_URL_SINK: Mutex<OpenUrlSink> = Mutex::new(OpenUrlSink::Pending(Vec::new()));

fn deliver_open_url(url: String) {
    let mut sink = OPEN_URL_SINK.lock().expect("open-url sink poisoned");
    match &mut *sink {
        OpenUrlSink::Pending(queue) => queue.push(url),
        OpenUrlSink::Ready(handler) => handler(url),
    }
}

/// Installs the handler for links opened by other apps and replays any that arrived first.
pub fn set_open_url_handler(handler: impl Fn(String) + Send + 'static) {
    let mut sink = OPEN_URL_SINK.lock().expect("open-url sink poisoned");
    if let OpenUrlSink::Pending(queue) = &mut *sink {
        for url in queue.drain(..) {
            handler(url);
        }
    }
    *sink = OpenUrlSink::Ready(Box::new(handler));
}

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
    install_main_menu(&app, mtm);
}

/// Builds the standard macOS menu bar. Actions travel the responder chain, so Chromium's
/// focused web view handles the Edit items (clipboard shortcuts need these key equivalents)
/// and `terminate:` reaches `RowserApplication` for an orderly CEF shutdown.
/// Close Window is Shift+Cmd+W, matching Chrome; Cmd+W stays "close tab".
fn install_main_menu(app: &NSApplication, mtm: MainThreadMarker) {
    fn item(
        menu: &NSMenu,
        mtm: MainThreadMarker,
        title: &str,
        action: Option<Sel>,
        key: &str,
        modifiers: Option<NSEventModifierFlags>,
    ) {
        let item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str(title),
                action,
                &NSString::from_str(key),
            )
        };
        if let Some(modifiers) = modifiers {
            item.setKeyEquivalentModifierMask(modifiers);
        }
        menu.addItem(&item);
    }
    fn submenu(bar: &NSMenu, mtm: MainThreadMarker, title: &str) -> Retained<NSMenu> {
        let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(title));
        let holder = NSMenuItem::new(mtm);
        holder.setSubmenu(Some(&menu));
        bar.addItem(&holder);
        menu
    }
    let separator = |menu: &NSMenu| menu.addItem(&NSMenuItem::separatorItem(mtm));
    let cmd_opt = NSEventModifierFlags::Command | NSEventModifierFlags::Option;

    let bar = NSMenu::new(mtm);

    let app_menu = submenu(&bar, mtm, "Rowser");
    item(&app_menu, mtm, "About Rowser", Some(sel!(orderFrontStandardAboutPanel:)), "", None);
    separator(&app_menu);
    item(&app_menu, mtm, "Hide Rowser", Some(sel!(hide:)), "h", None);
    item(&app_menu, mtm, "Hide Others", Some(sel!(hideOtherApplications:)), "h", Some(cmd_opt));
    item(&app_menu, mtm, "Show All", Some(sel!(unhideAllApplications:)), "", None);
    separator(&app_menu);
    item(&app_menu, mtm, "Quit Rowser", Some(sel!(terminate:)), "q", None);

    let edit_menu = submenu(&bar, mtm, "Edit");
    item(&edit_menu, mtm, "Undo", Some(sel!(undo:)), "z", None);
    item(&edit_menu, mtm, "Redo", Some(sel!(redo:)), "Z", None);
    separator(&edit_menu);
    item(&edit_menu, mtm, "Cut", Some(sel!(cut:)), "x", None);
    item(&edit_menu, mtm, "Copy", Some(sel!(copy:)), "c", None);
    item(&edit_menu, mtm, "Paste", Some(sel!(paste:)), "v", None);
    item(&edit_menu, mtm, "Select All", Some(sel!(selectAll:)), "a", None);

    let window_menu = submenu(&bar, mtm, "Window");
    item(&window_menu, mtm, "Minimize", Some(sel!(performMiniaturize:)), "m", None);
    item(&window_menu, mtm, "Zoom", Some(sel!(performZoom:)), "", None);
    item(&window_menu, mtm, "Close Window", Some(sel!(performClose:)), "W", None);
    separator(&window_menu);
    item(&window_menu, mtm, "Bring All to Front", Some(sel!(arrangeInFront:)), "", None);

    app.setMainMenu(Some(&bar));
    app.setWindowsMenu(Some(&window_menu));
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

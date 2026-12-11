use cef::*;
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};

use super::assistant::ASSISTANT_URL;
use super::controller::{BrowserController, SIDEBAR_URL, TOOLBAR_URL};
use super::handlers::{ChromeRole, ChromeUiClient};
use crate::ui::{APP_ICON_64_PNG, APP_ICON_128_PNG};

pub const TOOLBAR_HEIGHT: i32 = 48;
pub const INITIAL_WINDOW_WIDTH: i32 = 1280;
pub const INITIAL_WINDOW_HEIGHT: i32 = 780;

/// ARGB background color `#111318` matching Rowser's dark chrome theme.
pub const CHROME_BG_COLOR: u32 = 0xFF11_1318;

fn apply_rowser_window_icon(window: &Window) {
    if let Some(mut img) = image_create() {
        let _ = img.add_png(1.0, Some(APP_ICON_64_PNG));
        let _ = img.add_png(2.0, Some(APP_ICON_128_PNG));
        window.set_window_icon(Some(&mut img));
        window.set_window_app_icon(Some(&mut img));
    }
}

wrap_panel_delegate! {
    pub struct EmptyPanelDelegate {}

    impl ViewDelegate {}
    impl PanelDelegate {}
}

wrap_browser_view_delegate! {
    pub struct SidebarViewDelegate {
        width: Arc<AtomicI32>,
        collapsed: Arc<AtomicBool>,
    }

    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            if self.collapsed.load(Ordering::Relaxed) {
                return Size { width: 1, height: 1 };
            }
            let w = self.width.load(Ordering::Relaxed).max(200);
            // Both width and height MUST be > 0 or Chromium's gfx::Size::IsEmpty()
            // ignores preferred_size and falls back to default BrowserView size.
            Size { width: w, height: 900 }
        }

        fn minimum_size(&self, _view: Option<&mut View>) -> Size {
            if self.collapsed.load(Ordering::Relaxed) {
                return Size { width: 1, height: 1 };
            }
            let w = self.width.load(Ordering::Relaxed).max(200);
            Size { width: w, height: 100 }
        }

        fn maximum_size(&self, _view: Option<&mut View>) -> Size {
            if self.collapsed.load(Ordering::Relaxed) {
                return Size { width: 1, height: 1 };
            }
            let w = self.width.load(Ordering::Relaxed).max(200);
            Size { width: w, height: 10000 }
        }
    }

    impl BrowserViewDelegate {
        fn browser_runtime_style(&self) -> RuntimeStyle {
            RuntimeStyle::ALLOY
        }
    }
}

wrap_browser_view_delegate! {
    pub struct ToolbarViewDelegate {}

    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size {
                width: 600,
                height: TOOLBAR_HEIGHT,
            }
        }

        fn minimum_size(&self, _view: Option<&mut View>) -> Size {
            Size {
                width: 200,
                height: TOOLBAR_HEIGHT,
            }
        }

        fn maximum_size(&self, _view: Option<&mut View>) -> Size {
            Size {
                width: 10000,
                height: TOOLBAR_HEIGHT,
            }
        }
    }

    impl BrowserViewDelegate {
        fn browser_runtime_style(&self) -> RuntimeStyle {
            RuntimeStyle::ALLOY
        }
    }
}

wrap_browser_view_delegate! {
    pub struct TabBrowserViewDelegate {}

    impl ViewDelegate {}

    impl BrowserViewDelegate {
        fn delegate_for_popup_browser_view(
            &self,
            _browser_view: Option<&mut BrowserView>,
            _settings: Option<&BrowserSettings>,
            _client: Option<&mut Client>,
            is_devtools: i32,
        ) -> Option<BrowserViewDelegate> {
            if is_devtools != 0 {
                None
            } else {
                Some(TabBrowserViewDelegate::new())
            }
        }

        fn on_popup_browser_view_created(
            &self,
            _browser_view: Option<&mut BrowserView>,
            popup_browser_view: Option<&mut BrowserView>,
            is_devtools: i32,
        ) -> i32 {
            if is_devtools != 0 {
                // DevTools uses Chromium's Chrome runtime style; let CEF create its native window.
                return 0;
            }
            let mut delegate = PopupWindowDelegate::new(
                RefCell::new(popup_browser_view.cloned()),
                "Rowser".to_string(),
                560,
                700,
            );
            window_create_top_level(Some(&mut delegate));
            1
        }

        fn browser_runtime_style(&self) -> RuntimeStyle {
            RuntimeStyle::ALLOY
        }
    }
}

/// Opens a standalone, crash-proof Alloy top-level window loading `url`
/// (used for Chromium DevTools Inspector via `remote_debugging_port`).
pub fn open_alloy_popup_url(url: &str, title: &str, width: i32, height: i32) {
    let mut client = super::handlers::PopupBrowserClient::new();
    let mut bv_delegate = TabBrowserViewDelegate::new();
    let settings = BrowserSettings {
        background_color: CHROME_BG_COLOR,
        ..Default::default()
    };
    let cef_url = CefString::from(url);
    if let Some(bv) = browser_view_create(
        Some(&mut client),
        Some(&cef_url),
        Some(&settings),
        None,
        None,
        Some(&mut bv_delegate),
    ) {
        let mut win_delegate = PopupWindowDelegate::new(
            RefCell::new(Some(bv)),
            title.to_string(),
            width,
            height,
        );
        window_create_top_level(Some(&mut win_delegate));
    }
}

wrap_window_delegate! {
    pub struct PopupWindowDelegate {
        browser_view: RefCell<Option<BrowserView>>,
        title: String,
        width: i32,
        height: i32,
    }

    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size {
                width: self.width,
                height: self.height,
            }
        }

        fn minimum_size(&self, _view: Option<&mut View>) -> Size {
            Size {
                width: 360,
                height: 300,
            }
        }
    }

    impl PanelDelegate {}

    impl WindowDelegate {
        fn on_window_created(&self, window: Option<&mut Window>) {
            let Some(window) = window else { return };
            let title = CefString::from(self.title.as_str());
            window.set_title(Some(&title));
            apply_rowser_window_icon(window);
            window.set_background_color(CHROME_BG_COLOR);
            let _ = window.set_to_fill_layout();

            if let Some(bv) = self.browser_view.borrow().as_ref() {
                let mut view = View::from(bv);
                window.add_child_view(Some(&mut view));
            }
            window.layout();
            window.show();
        }

        fn on_window_destroyed(&self, _window: Option<&mut Window>) {
            *self.browser_view.borrow_mut() = None;
        }

        fn can_close(&self, _window: Option<&mut Window>) -> i32 {
            let bv = self.browser_view.borrow();
            if let Some(bv) = bv.as_ref()
                && let Some(browser) = bv.browser()
                && let Some(host) = browser.host()
            {
                return host.try_close_browser();
            }
            1
        }

        fn can_resize(&self, _window: Option<&mut Window>) -> i32 {
            1
        }

        fn can_maximize(&self, _window: Option<&mut Window>) -> i32 {
            1
        }

        fn can_minimize(&self, _window: Option<&mut Window>) -> i32 {
            1
        }

        // cef-rs defaults this to 0 (C++ defaults to !IsFrameless), which strips the macOS
        // traffic-light close/minimize/zoom buttons from popup windows.
        fn with_standard_window_buttons(&self, _window: Option<&mut Window>) -> i32 {
            1
        }

        fn window_runtime_style(&self) -> RuntimeStyle {
            RuntimeStyle::ALLOY
        }
    }
}

wrap_window_delegate! {
    pub struct PipPopoutWindowDelegate {
        controller: Arc<Mutex<BrowserController>>,
        panel: Panel,
        initial_bounds: Rect,
        allow_close: Arc<AtomicBool>,
    }

    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size {
                width: self.initial_bounds.width.max(220),
                height: self.initial_bounds.height.max(150),
            }
        }

        fn minimum_size(&self, _view: Option<&mut View>) -> Size {
            Size {
                width: 220,
                height: 150,
            }
        }
    }

    impl PanelDelegate {}

    impl WindowDelegate {
        fn on_window_created(&self, window: Option<&mut Window>) {
            let Some(window) = window else { return };
            let title = CefString::from("Rowser PiP");
            window.set_title(Some(&title));
            apply_rowser_window_icon(window);
            window.set_background_color(CHROME_BG_COLOR);
            let _ = window.set_to_fill_layout();
            let mut panel_view = View::from(&self.panel);
            window.add_child_view(Some(&mut panel_view));
            window.set_always_on_top(1);
            window.set_bounds(Some(&self.initial_bounds));
            window.layout();
            window.show();
            BrowserController::attach_pip_popout_window(
                &self.controller,
                window.clone(),
                self.allow_close.clone(),
            );
        }

        fn can_close(&self, _window: Option<&mut Window>) -> i32 {
            if self.allow_close.load(Ordering::Relaxed) {
                return 1;
            }
            // Closing the pop-out window via WM docks the playing video back into Rowser.
            BrowserController::post_command(
                &self.controller,
                crate::model::UiCommand::ExitPip { activate: true },
            );
            0
        }

        fn can_resize(&self, _window: Option<&mut Window>) -> i32 {
            1
        }

        fn can_maximize(&self, _window: Option<&mut Window>) -> i32 {
            0
        }

        fn can_minimize(&self, _window: Option<&mut Window>) -> i32 {
            1
        }

        fn is_frameless(&self, _window: Option<&mut Window>) -> i32 {
            if cfg!(target_os = "linux") { 1 } else { 0 }
        }

        fn with_standard_window_buttons(&self, _window: Option<&mut Window>) -> i32 {
            if cfg!(target_os = "linux") { 0 } else { 1 }
        }

        fn window_runtime_style(&self) -> RuntimeStyle {
            RuntimeStyle::ALLOY
        }
    }
}

wrap_window_delegate! {
    pub struct RowserWindowDelegate {
        controller: Arc<Mutex<BrowserController>>,
    }

    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size {
                width: INITIAL_WINDOW_WIDTH,
                height: INITIAL_WINDOW_HEIGHT,
            }
        }

        fn minimum_size(&self, _view: Option<&mut View>) -> Size {
            Size {
                width: 640,
                height: 400,
            }
        }
    }

    impl PanelDelegate {}

    impl WindowDelegate {
        fn on_window_created(&self, window: Option<&mut Window>) {
            let Some(window) = window else { return };

            let title = CefString::from("Rowser");
            window.set_title(Some(&title));
            apply_rowser_window_icon(window);
            window.set_background_color(CHROME_BG_COLOR);

            let (
                sidebar_width_atomic,
                sidebar_collapsed_atomic,
                initial_collapsed,
                assistant_width_atomic,
                assistant_collapsed_atomic,
                initial_assistant_collapsed,
            ) = {
                let ctrl = self.controller.lock().expect("controller lock poisoned");
                (
                    ctrl.sidebar_width_shared(),
                    ctrl.sidebar_collapsed_shared(),
                    ctrl.is_sidebar_collapsed(),
                    ctrl.assistant_width_shared(),
                    ctrl.assistant_collapsed_shared(),
                    ctrl.is_assistant_collapsed(),
                )
            };

            // Root horizontal BoxLayout: [ Sidebar | RightPanel ]
            let root_settings = BoxLayoutSettings {
                horizontal: 1,
                between_child_spacing: 0,
                main_axis_alignment: AxisAlignment::START,
                cross_axis_alignment: AxisAlignment::STRETCH,
                ..Default::default()
            };
            let root_layout = window
                .set_to_box_layout(Some(&root_settings))
                .expect("failed to configure root BoxLayout");

            // 1. Left Sidebar BrowserView
            let browser_settings = BrowserSettings {
                background_color: CHROME_BG_COLOR,
                ..Default::default()
            };
            let mut sidebar_client =
                ChromeUiClient::new(self.controller.clone(), ChromeRole::Sidebar);
            let mut sidebar_delegate = SidebarViewDelegate::new(
                sidebar_width_atomic,
                sidebar_collapsed_atomic,
            );
            let sidebar_url = CefString::from(SIDEBAR_URL);
            let sidebar_view = browser_view_create(
                Some(&mut sidebar_client),
                Some(&sidebar_url),
                Some(&browser_settings),
                None,
                None,
                Some(&mut sidebar_delegate),
            )
            .expect("failed to create sidebar BrowserView");
            sidebar_view.set_background_color(CHROME_BG_COLOR);

            // 2. Right container Panel with vertical BoxLayout: [ Toolbar / ContentStack ]
            let mut right_panel_delegate = EmptyPanelDelegate::new();
            let right_panel =
                panel_create(Some(&mut right_panel_delegate)).expect("failed to create right panel");
            right_panel.set_background_color(CHROME_BG_COLOR);
            let right_settings = BoxLayoutSettings {
                horizontal: 0,
                between_child_spacing: 0,
                main_axis_alignment: AxisAlignment::START,
                cross_axis_alignment: AxisAlignment::STRETCH,
                ..Default::default()
            };
            let right_layout = right_panel
                .set_to_box_layout(Some(&right_settings))
                .expect("failed to configure right BoxLayout");

            // 2a. Top Toolbar BrowserView
            let mut toolbar_client =
                ChromeUiClient::new(self.controller.clone(), ChromeRole::Toolbar);
            let mut toolbar_delegate = ToolbarViewDelegate::new();
            let toolbar_url = CefString::from(TOOLBAR_URL);
            let toolbar_view = browser_view_create(
                Some(&mut toolbar_client),
                Some(&toolbar_url),
                Some(&browser_settings),
                None,
                None,
                Some(&mut toolbar_delegate),
            )
            .expect("failed to create toolbar BrowserView");
            toolbar_view.set_background_color(CHROME_BG_COLOR);

            // 2b. Content Stack Panel (FillLayout stacking all web tab BrowserViews)
            let mut content_panel_delegate = EmptyPanelDelegate::new();
            let content_panel = panel_create(Some(&mut content_panel_delegate))
                .expect("failed to create content panel");
            content_panel.set_background_color(CHROME_BG_COLOR);
            let _fill = content_panel.set_to_fill_layout();

            // Assemble RightPanel
            let mut toolbar_as_view = View::from(&toolbar_view);
            right_panel.add_child_view(Some(&mut toolbar_as_view));
            right_layout.set_flex_for_view(Some(&mut toolbar_as_view), 0);

            let mut content_as_view = View::from(&content_panel);
            right_panel.add_child_view(Some(&mut content_as_view));
            right_layout.set_flex_for_view(Some(&mut content_as_view), 1);

            // 3. Right collapsible Gemini Assistant BrowserView
            let mut assistant_client =
                ChromeUiClient::new(self.controller.clone(), ChromeRole::Assistant);
            let mut assistant_delegate = SidebarViewDelegate::new(
                assistant_width_atomic,
                assistant_collapsed_atomic,
            );
            let assistant_url = CefString::from(ASSISTANT_URL);
            let assistant_view = browser_view_create(
                Some(&mut assistant_client),
                Some(&assistant_url),
                Some(&browser_settings),
                None,
                None,
                Some(&mut assistant_delegate),
            )
            .expect("failed to create assistant BrowserView");
            assistant_view.set_background_color(CHROME_BG_COLOR);

            // Assemble Root Window: [ Sidebar | CenterPanel | Assistant ]
            let mut sidebar_as_view = View::from(&sidebar_view);
            window.add_child_view(Some(&mut sidebar_as_view));
            root_layout.set_flex_for_view(Some(&mut sidebar_as_view), 0);

            let mut right_as_view = View::from(&right_panel);
            window.add_child_view(Some(&mut right_as_view));
            root_layout.set_flex_for_view(Some(&mut right_as_view), 1);

            let mut assistant_as_view = View::from(&assistant_view);
            window.add_child_view(Some(&mut assistant_as_view));
            root_layout.set_flex_for_view(Some(&mut assistant_as_view), 0);

            if initial_collapsed {
                sidebar_view.set_visible(0);
            }
            if initial_assistant_collapsed {
                assistant_view.set_visible(0);
            }

            // Attach views to controller (outside any lock while calling CEF APIs)
            BrowserController::attach_window(
                &self.controller,
                window.clone(),
                sidebar_view,
                toolbar_view,
                content_panel,
                assistant_view,
            );

            window.layout();
            window.show();
        }

        fn on_window_destroyed(&self, _window: Option<&mut Window>) {
            BrowserController::on_window_destroyed(&self.controller);
        }

        fn on_window_bounds_changed(&self, _window: Option<&mut Window>, _new_bounds: Option<&Rect>) {
            BrowserController::on_window_bounds_changed(&self.controller);
        }

        fn can_close(&self, _window: Option<&mut Window>) -> i32 {
            BrowserController::handle_window_close_request(&self.controller)
        }

        fn can_resize(&self, _window: Option<&mut Window>) -> i32 {
            1
        }

        fn can_maximize(&self, _window: Option<&mut Window>) -> i32 {
            1
        }

        fn can_minimize(&self, _window: Option<&mut Window>) -> i32 {
            1
        }

        fn is_frameless(&self, _window: Option<&mut Window>) -> i32 {
            // Frameless integrates cleanly with Linux tiling WMs (Hyprland/Sway);
            // keep native titlebar/traffic-light window controls on macOS/Windows.
            if cfg!(target_os = "linux") { 1 } else { 0 }
        }

        // Native macOS traffic lights (cef-rs defaults this to 0; ignored off macOS).
        fn with_standard_window_buttons(&self, _window: Option<&mut Window>) -> i32 {
            if cfg!(target_os = "linux") { 0 } else { 1 }
        }

        fn window_runtime_style(&self) -> RuntimeStyle {
            RuntimeStyle::ALLOY
        }
    }
}

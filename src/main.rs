mod audio;
mod cef_app;
mod downloads;
mod github;
#[cfg(target_os = "macos")]
mod mac;
mod model;
mod terminal;
mod ui;
mod wake_lock;

use cef::*;
use std::net::TcpListener;
use std::path::PathBuf;

use crate::cef_app::RowserApp;
use crate::cef_app::controller::BrowserController;
use crate::model::persistence::WorkspacePersistence;

struct CliOptions {
    data_dir: Option<PathBuf>,
    initial_url: Option<String>,
    enable_devtools: bool,
    show_help: bool,
}

fn parse_cli_options() -> CliOptions {
    let mut opts = CliOptions {
        data_dir: None,
        initial_url: None,
        enable_devtools: false,
        show_help: false,
    };
    let mut iter = std::env::args().skip(1).peekable();
    while let Some(arg) = iter.next() {
        if arg == "--help" || arg == "-h" {
            opts.show_help = true;
        } else if arg == "--devtools" {
            opts.enable_devtools = true;
        } else if let Some(val) = arg.strip_prefix("--data-dir=") {
            if !val.is_empty() {
                opts.data_dir = Some(PathBuf::from(val));
            }
        } else if arg == "--data-dir" {
            if let Some(val) = iter.next() {
                opts.data_dir = Some(PathBuf::from(val));
            }
        } else if let Some(val) = arg.strip_prefix("--url=") {
            if !val.is_empty() {
                opts.initial_url = Some(val.to_string());
            }
        } else if arg == "--url" {
            if let Some(val) = iter.next() {
                opts.initial_url = Some(val);
            }
        } else if !arg.starts_with('-') && opts.initial_url.is_none() {
            opts.initial_url = Some(arg);
        }
    }
    opts
}

fn print_help() {
    println!(
        "Rowser — Chromium-based browser in Rust with persistent left-side tab folders\n\n\
         USAGE:\n  rowser [OPTIONS] [URL]\n\n\
         OPTIONS:\n  --data-dir <PATH>   Override workspace & Chromium profile storage directory\n  \
         --url <URL>         Open URL in a new active tab on launch\n  \
         --devtools          Enable loopback DevTools remote debugging port (otherwise\n                      DevTools opens in-process)\n  \
         -h, --help          Show this help message\n\n\
         KEYBOARD SHORTCUTS:"
    );
    for (keys, action) in [
        ("Ctrl+1", "Jump to GitHub PRs pin"),
        ("Ctrl+2", "Jump to Terminal pin"),
        ("Ctrl++ / Ctrl+-", "Zoom in / out active tab"),
        ("Ctrl+0", "Reset active tab zoom"),
        ("Ctrl+T", "New tab"),
        ("Ctrl+W", "Close active tab"),
        ("Ctrl+Shift+T", "Reopen last closed tab"),
        ("Ctrl+L", "Focus address bar"),
        ("Ctrl+B", "Switch to last viewed tab"),
        ("Ctrl+Shift+B", "Toggle left sidebar"),
        ("Ctrl+Shift+F", "New folder in sidebar"),
        ("Ctrl+Shift+P", "Toggle Window-in-Window Mini Deck"),
        ("Ctrl+,", "Open Settings (skins, PiP, search engine)"),
        ("Ctrl+J", "Open Downloads manager"),
        ("Ctrl+R / F5", "Reload active tab"),
        ("Alt+Left / Alt+Right", "Back / Forward"),
        ("Ctrl+Tab", "Next tab"),
        ("Ctrl+Shift+Tab", "Previous tab"),
        ("F12 / Ctrl+Shift+I", "Open DevTools"),
    ] {
        println!("  {:<22}{action}", ui::shortcut_labels(keys));
    }
}

fn pick_loopback_devtools_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .ok()
        .and_then(|l| l.local_addr().ok())
        .map(|addr| addr.port())
        .unwrap_or(9229)
}

#[cfg(target_os = "linux")]
fn linux_userns_sandbox_available() -> bool {
    if std::env::args().any(|a| a == "--no-sandbox") {
        return false;
    }
    if let Ok(val) = std::fs::read_to_string("/proc/sys/kernel/unprivileged_userns_clone")
        && val.trim() == "0"
    {
        return false;
    }
    if let Ok(val) = std::fs::read_to_string("/proc/sys/user/max_user_namespaces")
        && val.trim().parse::<u64>().ok() == Some(0)
    {
        return false;
    }
    if let Ok(val) = std::fs::read_to_string("/proc/sys/kernel/apparmor_restrict_unprivileged_userns")
        && val.trim() == "1"
    {
        return false;
    }
    true
}

#[cfg(unix)]
fn ensure_private_dir(path: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
}

fn main() {
    // Handle --help cleanly before initializing CEF.
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let is_subprocess_hint = raw_args.iter().any(|a| a.starts_with("--type="));
    let in_herdr = std::env::var("HERDR_ENV").ok().as_deref() == Some("1");
    if !is_subprocess_hint
        && (std::env::var_os("ROWSER_SOCKET").is_some()
            || (in_herdr && terminal::is_cli_invocation(&raw_args)))
    {
        if let Err(e) = terminal::cli(&raw_args) {
            eprintln!("rowser: {e}");
            std::process::exit(1);
        }
        return;
    }
    if !is_subprocess_hint && raw_args.iter().any(|a| a == "--help" || a == "-h") {
        print_help();
        return;
    }

    // On macOS, load `Chromium Embedded Framework.framework` dynamically before
    // invoking any CEF API functions and keep the loader alive until exit.
    #[cfg(target_os = "macos")]
    let _cef_library = {
        let exe_path = std::env::current_exe().expect("failed to resolve current executable path");
        let is_helper =
            is_subprocess_hint || exe_path.to_string_lossy().contains(".app/Contents/Frameworks/");
        let loader = cef::library_loader::LibraryLoader::new(&exe_path, is_helper);
        assert!(
            loader.load(),
            "[rowser] failed to load Chromium Embedded Framework.framework"
        );
        loader
    };

    // Initialize the CEF API version hash before calling any CEF functions.
    let _ = api_hash(sys::CEF_API_VERSION_LAST, 0);

    let args = cef::args::Args::new();
    let Some(cmd_line) = args.as_cmd_line() else {
        eprintln!("[rowser] failed to parse command-line arguments");
        std::process::exit(1);
    };

    let type_switch = CefString::from("type");
    let is_browser_process = cmd_line.has_switch(Some(&type_switch)) == 0;

    if is_browser_process {
        #[cfg(target_os = "macos")]
        mac::setup_application();

        let cli = parse_cli_options();
        if cli.show_help {
            print_help();
            return;
        }

        let data_dir = WorkspacePersistence::resolve_data_dir(cli.data_dir.as_deref());
        let persistence = WorkspacePersistence::new(data_dir.clone());
        let profile_dir = persistence.profile_dir();
        #[cfg(unix)]
        {
            if let Err(err) = ensure_private_dir(&data_dir) {
                eprintln!(
                    "[rowser] warning: could not secure data directory {}: {err}",
                    data_dir.display()
                );
            }
            if let Err(err) = ensure_private_dir(&profile_dir) {
                eprintln!(
                    "[rowser] warning: could not create profile directory {}: {err}",
                    profile_dir.display()
                );
            }
        }
        #[cfg(not(unix))]
        if let Err(err) = std::fs::create_dir_all(&profile_dir) {
            eprintln!(
                "[rowser] warning: could not create profile directory {}: {err}",
                profile_dir.display()
            );
        }

        let devtools_port = if cli.enable_devtools {
            pick_loopback_devtools_port()
        } else {
            0
        };
        let controller = BrowserController::new(persistence, cli.initial_url, devtools_port);
        #[cfg(target_os = "macos")]
        {
            // Links from other apps when Rowser is the default browser.
            let controller = controller.clone();
            mac::set_open_url_handler(move |url| BrowserController::open_external_url(&controller, url));
        }
        let mut app = RowserApp::new(Some(controller.clone()));

        let ret = execute_process(Some(args.as_main_args()), Some(&mut app), std::ptr::null_mut());
        if ret >= 0 {
            std::process::exit(ret);
        }

        let root_cache_path = CefString::from(profile_dir.to_string_lossy().as_ref());
        let cache_path = CefString::from(profile_dir.to_string_lossy().as_ref());
        // Enable Chromium's user-namespace + seccomp-bpf sandbox on Linux whenever the kernel
        // supports unprivileged user namespaces. macOS CEF sandbox requires helper initialization
        // with `libcef_sandbox.dylib` inside each helper app bundle, so keep no_sandbox on macOS
        // until bundled helpers initialize it.
        #[cfg(target_os = "linux")]
        let no_sandbox = if linux_userns_sandbox_available() { 0 } else { 1 };
        #[cfg(not(target_os = "linux"))]
        let no_sandbox = 1;
        let settings = Settings {
            no_sandbox,
            root_cache_path,
            cache_path,
            persist_session_cookies: 1,
            remote_debugging_port: devtools_port as i32,
            log_severity: LogSeverity::WARNING,
            ..Default::default()
        };

        let ok = initialize(
            Some(args.as_main_args()),
            Some(&settings),
            Some(&mut app),
            std::ptr::null_mut(),
        );
        if ok != 1 {
            eprintln!("[rowser] failed to initialize CEF");
            std::process::exit(1);
        }

        #[cfg(target_os = "macos")]
        let _app_delegate = mac::setup_app_delegate();

        run_message_loop();
        BrowserController::stop_terminals(&controller);
        shutdown();
    } else {
        // Subprocess (renderer, GPU, utility, zygote, etc.)
        let mut app = RowserApp::new(None);
        let ret = execute_process(Some(args.as_main_args()), Some(&mut app), std::ptr::null_mut());
        std::process::exit(ret.max(0));
    }
}

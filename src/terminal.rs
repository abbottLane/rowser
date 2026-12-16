//! A terminal owns one login shell and one private, permission-scoped browser socket.
//! Nothing in this module interprets page content as input to the shell.
pub mod appearance;
mod client;
mod output;
mod pairing;
pub use client::{cli, is_cli_invocation};
pub use pairing::{Pairing, herdr::Target as HerdrTarget};

use output::Output;

use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::BorrowedFd;
use std::os::unix::{
    fs::symlink,
    net::{UnixListener, UnixStream},
};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

const SOCKET: &str = "ROWSER_SOCKET";
const GRANT: &str = "ROWSER_CONTEXT_GRANT";
const MAX_REQUEST: u64 = 64 * 1024;
pub(crate) const EXTENSION: &[u8] = include_bytes!("../integrations/pi/rowser.ts");

/// Coding agents Rowser starts with its browser tools loaded. Both run the same extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Agent {
    Pi,
    Omp,
}

impl Agent {
    const ALL: [Self; 2] = [Self::Pi, Self::Omp];

    pub fn title(self) -> &'static str {
        match self {
            Self::Pi => "Pi",
            Self::Omp => "omp",
        }
    }

    /// The command name, shadowed in each terminal by a launcher that adds the extension.
    fn command(self) -> &'static str {
        match self {
            Self::Pi => "pi",
            Self::Omp => "omp",
        }
    }

    fn launcher(self) -> &'static [u8] {
        match self {
            Self::Pi => include_bytes!("../integrations/pi/launch.sh"),
            Self::Omp => include_bytes!("../integrations/omp/launch.sh"),
        }
    }

    fn launcher_env(self) -> &'static str {
        match self {
            Self::Pi => "ROWSER_PI_LAUNCHER",
            Self::Omp => "ROWSER_OMP_LAUNCHER",
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Query {
    Status,
    Tabs,
    Recent,
    Folders,
    Read(Option<String>),
    Selection(Option<String>),
    Snapshot(Option<String>),
    Screenshot(Option<String>),
    Wait(Option<String>, WaitSpec),
    Console(Option<String>),
    Requests(Option<String>),
    Extract(Option<String>, String),
    Audit,
    /// Read a tab's annotation (read-only).
    Note(Option<String>),
    /// Set or clear a tab's annotation; `None` text clears (requires control).
    Annotate(Option<String>, Option<String>),
    /// List saved workspace layouts (read-only).
    Layouts,
    /// Save the current folder + web-tab layout under a name (requires control).
    SaveLayout(String),
    /// Restore a saved layout, replacing current folders + web tabs (requires control).
    RestoreLayout(String),
    /// Delete a saved layout (requires control).
    DeleteLayout(String),
    /// Markdown export of a saved layout (read-only).
    ExportLayout(String),
    Act(Option<String>, Action),
}

/// Blocking conditions for `Query::Wait`. All listed conditions must hold.
#[derive(Debug, Serialize, Deserialize, Clone, Default)]
pub struct WaitSpec {
    /// Page finished loading (no navigation in flight).
    #[serde(default)]
    pub load: bool,
    /// URL differs from the one at wait start. `Some(pattern)`: the new URL must contain it.
    #[serde(default)]
    pub url_changed: Option<String>,
    /// Case-insensitive page text (all frames) contains this string.
    #[serde(default)]
    pub text: Option<String>,
    /// A visible element matches this CSS selector.
    #[serde(default)]
    pub selector: Option<String>,
    /// Milliseconds to wait before giving up. Bounded to 1–120 s by the CLI.
    #[serde(default)]
    pub timeout_ms: u64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Action {
    #[serde(rename = "new_tab")]
    NewTab {
        url: String,
        #[serde(default)]
        folder: Option<String>,
        #[serde(default)]
        activate: bool,
    },
    #[serde(rename = "move_tab")]
    MoveTab {
        #[serde(default)]
        folder: Option<String>,
    },
    #[serde(rename = "close_tab")]
    CloseTab,
    #[serde(rename = "activate_tab")]
    ActivateTab,
    #[serde(rename = "create_folder")]
    CreateFolder {
        name: String,
        #[serde(default)]
        parent: Option<String>,
    },
    #[serde(rename = "click_at")]
    ClickAt {
        x: i32,
        y: i32,
        #[serde(default)]
        button: Option<String>,
        #[serde(default)]
        clicks: Option<u8>,
    },
    Insert {
        #[serde(default)]
        target: Option<String>,
        text: String,
    },
    Press {
        #[serde(default)]
        target: Option<String>,
        key: String,
    },
    Click { target: String },
    Fill { target: String, value: String },
    Scroll { pixels: i32 },
    Navigate { url: String },
    Reload,
}

pub enum Client {
    Shell,
    Pair(String, Option<String>),
    Paired(String),
}

pub struct Request {
    pub client: Client,
    pub query: Query,
    pub deadline: std::time::Instant,
    pub reply: Sender<Value>,
}

struct Bridge {
    _dir: tempfile::TempDir,
    _stop: Sender<()>,
    requests: Receiver<Request>,
}

impl Bridge {
    fn new(cmd: &mut CommandBuilder) -> io::Result<Self> {
        use std::os::unix::fs::PermissionsExt;
        // Short private path (macOS has a 104-byte Unix socket path limit).
        let dir = tempfile::Builder::new()
            .prefix("rowser-")
            .rand_bytes(8)
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")?;
        let socket = dir.path().join("context");
        let listener = UnixListener::bind(&socket)?;
        let cli = dir.path().join("rowser");
        symlink(std::env::current_exe()?, &cli)?;
        // Ship the extension inside the executable. No global agent install, repo
        // checkout at runtime, or change to the user's shell startup files.
        std::fs::write(dir.path().join("rowser.ts"), EXTENSION)?;
        for agent in Agent::ALL {
            let launcher = dir.path().join(agent.command());
            std::fs::write(&launcher, agent.launcher())?;
            std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o700))?;
            cmd.env(agent.launcher_env(), launcher);
        }
        let path = cmd
            .get_env("PATH")
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| "/usr/local/bin:/usr/bin:/bin".into());
        let paths = std::iter::once(dir.path().to_owned()).chain(std::env::split_paths(&path));
        cmd.env(
            "PATH",
            std::env::join_paths(paths).map_err(io::Error::other)?,
        );
        cmd.env("ROWSER_CLI", cli);
        cmd.env(SOCKET, socket);
        // A second shell under the same account shouldn't gain a different
        // terminal's sharing scope merely by pointing at its socket path.
        let grant = uuid::Uuid::new_v4().to_string();
        cmd.env(GRANT, &grant);
        listener.set_nonblocking(true)?;
        let (stop, closed) = mpsc::channel();
        let (tx, requests) = mpsc::channel();
        std::thread::Builder::new().name("rowser-context".into()).spawn(move || {
            // One outstanding read per session; never block the CEF thread on a client.
            loop {
                let mut conn = match listener.accept() {
                    Ok((conn, _)) => conn,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        if !matches!(closed.recv_timeout(Duration::from_millis(40)), Err(mpsc::RecvTimeoutError::Timeout)) { break; }
                        continue;
                    }
                    Err(_) => break,
                };
                if conn.set_nonblocking(false).is_err() { continue; }
                let _ = conn.set_read_timeout(Some(Duration::from_secs(2)));
                let _ = conn.set_write_timeout(Some(Duration::from_secs(2)));
                let mut line = String::new();
                if !matches!(BufReader::new((&conn).take(MAX_REQUEST)).read_line(&mut line), Ok(n) if n > 0) { continue; }
                let Ok((provided, query)) = serde_json::from_str::<(String, Query)>(&line) else { continue };
                let client = if aws_lc_rs::constant_time::verify_slices_are_equal(
                    provided.as_bytes(),
                    grant.as_bytes(),
                )
                .is_ok()
                {
                    Client::Shell
                } else if let Some(pin) = provided.strip_prefix("pair:") && matches!(query, Query::Status) {
                    Client::Pair(pin.into(), None)
                } else if let Some(rest) = provided.strip_prefix("herdr:") && matches!(query, Query::Status) {
                    let Some((workspace, pin)) = rest.split_once(':') else { continue };
                    Client::Pair(pin.into(), Some(workspace.into()))
                } else if let Some(token) = provided.strip_prefix("pi:") {
                    Client::Paired(token.into())
                } else { continue; };
                let (reply, rx) = mpsc::channel();
                let timeout = Duration::from_secs(match &query {
                    Query::Act(..) => 50,
                    // Friendly timeout replies land ~4.5 s after the spec deadline; see poll_wait.
                    Query::Wait(_, spec) => (spec.timeout_ms / 1000).clamp(1, 120) + 5,
                    _ => 8,
                });
                let deadline = std::time::Instant::now() + timeout;
                if tx.send(Request { client, query, reply, deadline }).is_err() { break; }
                let result = rx.recv_timeout(timeout)
                    .unwrap_or_else(|_| json!({"error":"Page unavailable or permission revoked"}));
                let _ = serde_json::to_writer(&mut conn, &result);
            }
        })?;
        Ok(Self {
            _dir: dir,
            _stop: stop,
            requests,
        })
    }
}

pub struct Shell {
    master: Box<dyn MasterPty + Send>,
    io: File,
    output: Output,
    child: Option<Box<dyn Child + Send + Sync>>,
    input: VecDeque<u8>,
    bridge: Bridge,
}

fn size(cols: u16, rows: u16) -> PtySize {
    PtySize {
        rows: rows.clamp(1, 1000),
        cols: cols.clamp(2, 2000),
        ..Default::default()
    }
}

impl Shell {
    pub fn start(cwd: &Path, cols: u16, rows: u16, agent: Option<Agent>) -> Result<Self, String> {
        // Ignore the launcher's SHELL (e.g. bash launching Rowser on a zsh
        // account). portable-pty then resolves the account shell, sets SHELL
        // and supplies login argv[0]. The PTY makes it interactive, so zsh
        // loads .zshrc and Oh My Zsh itself, exactly once.
        let mut cmd = CommandBuilder::new_default_prog();
        cmd.env_remove("SHELL");
        if let Some(agent) = agent {
            // Start a dedicated process, never inject text into an existing PTY.
            // Use an explicit interpreter so + Pi / + omp also work with noexec /tmp.
            cmd = CommandBuilder::new(cmd.get_shell());
            cmd.env_remove("SHELL");
            let script = format!(r#"exec /bin/sh "${}""#, agent.launcher_env());
            cmd.args(["-l", "-i", "-c", &script]);
        }
        // Finder may not supply a locale. Keep Unicode prompt glyphs intact
        // without overriding an explicit user locale.
        if ["LANG", "LC_ALL", "LC_CTYPE"]
            .iter()
            .all(|key| cmd.get_env(key).is_none_or(|v| v.is_empty()))
        {
            cmd.env(
                "LANG",
                if cfg!(target_os = "macos") {
                    "en_US.UTF-8"
                } else {
                    "C.UTF-8"
                },
            );
        }
        Self::spawn(cmd, cwd, cols, rows)
    }

    fn spawn(mut cmd: CommandBuilder, cwd: &Path, cols: u16, rows: u16) -> Result<Self, String> {
        let pty = native_pty_system()
            .openpty(size(cols, rows))
            .map_err(|e| e.to_string())?;
        let fd = pty.master.as_raw_fd().ok_or("No PTY descriptor")?;
        // SAFETY: master owns fd for the lifetime of the borrow. The duplicate is
        // close-on-exec. Nonblocking writes keep a busy/stopped shell off the UI thread.
        let io = unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFL);
            if flags < 0 || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
                return Err(io::Error::last_os_error().to_string());
            }
            File::from(
                BorrowedFd::borrow_raw(fd)
                    .try_clone_to_owned()
                    .map_err(|e| e.to_string())?,
            )
        };
        if cwd.is_dir() {
            cmd.cwd(cwd);
        } else if let Some(home) = std::env::var_os("HOME") {
            cmd.cwd(home);
        }
        // A new PTY is not inside the Herdr pane that launched Rowser. Keep
        // user settings such as HERDR_CONFIG_PATH, but not the pane identity.
        for key in [
            "HERDR_ENV",
            "HERDR_PANE_ID",
            "HERDR_TAB_ID",
            "HERDR_WORKSPACE_ID",
            "HERDR_SOCKET_PATH",
            "HERDR_STARTUP_CWD",
        ] {
            cmd.env_remove(key);
        }
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        cmd.env("TERM_PROGRAM", "Rowser");
        let bridge = Bridge::new(&mut cmd).map_err(|e| e.to_string())?;
        let output = io
            .try_clone()
            .and_then(Output::start)
            .map_err(|e| e.to_string())?;
        let child = pty.slave.spawn_command(cmd).map_err(|e| e.to_string())?;
        Ok(Self {
            master: pty.master,
            io,
            output,
            child: Some(child),
            input: VecDeque::new(),
            bridge,
        })
    }

    pub fn endpoint(&self) -> &str {
        self.bridge
            ._dir
            .path()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .strip_prefix("rowser-")
            .unwrap()
    }

    pub fn bridge_ready(&self) -> bool {
        use std::os::unix::fs::FileTypeExt;
        let path = self.bridge._dir.path();
        path.join("rowser").is_file()
            && path
                .join("context")
                .metadata()
                .is_ok_and(|m| m.file_type().is_socket())
    }

    pub fn request(&self) -> Option<Request> {
        self.bridge.requests.try_recv().ok()
    }
    pub fn resize(&self, cols: u16, rows: u16) {
        let _ = self.master.resize(size(cols, rows));
    }
    pub fn cwd(&self) -> Option<PathBuf> {
        process_cwd(self.child.as_ref()?.process_id()?)
    }

    pub fn enqueue(&mut self, bytes: &[u8]) -> bool {
        if self.input.len() + bytes.len() > 4 * 1024 * 1024 {
            return false;
        }
        // Deliver clicks and keystrokes without waiting for the next display tick.
        // On a short or failed write the pump retries the queued suffix in order.
        let sent = if self.input.is_empty() {
            self.io.write(bytes).unwrap_or(0)
        } else {
            0
        };
        self.input.extend(&bytes[sent..]);
        true
    }

    // Bound work per UI turn, including large pastes and continuous output.
    pub fn pump(&mut self, output: Option<&mut Vec<u8>>) -> io::Result<()> {
        if !self.input.is_empty() {
            match self.io.write(self.input.as_slices().0) {
                Ok(n) => {
                    self.input.drain(..n);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => (),
                Err(e) => return Err(e),
            }
        }
        if let Some(batch) = output {
            self.output.drain(batch)?;
            // A background process can keep the slave open after the login shell exits.
            if batch.is_empty()
                && let Some(child) = self.child.as_mut()
                && child.try_wait()?.is_some()
            {
                self.child = None;
                self.output.finish();
            }
        }
        Ok(())
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            std::thread::spawn(move || {
                if matches!(child.try_wait(), Ok(None)) {
                    let _ = child.kill();
                }
                let _ = child.wait();
            });
        }
    }
}

#[cfg(target_os = "linux")]
fn process_cwd(pid: u32) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
}

#[cfg(target_os = "macos")]
fn process_cwd(pid: u32) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let mut info = std::mem::MaybeUninit::<libc::proc_vnodepathinfo>::uninit();
    let size = std::mem::size_of_val(&info) as i32;
    // SAFETY: only read the fixed-size buffer after a full successful proc_pidinfo call.
    let path = unsafe {
        if libc::proc_pidinfo(
            pid as i32,
            libc::PROC_PIDVNODEPATHINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        ) != size
        {
            return None;
        }
        info.assume_init().pvi_cdir.vip_path
    };
    let bytes = path
        .into_iter()
        .flatten()
        .take_while(|&b| b != 0)
        .map(|b| b as u8)
        .collect();
    Some(std::ffi::OsString::from_vec(bytes).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A bridge whose PATH holds a stub for each agent that prints its arguments.
    fn launcher_fixture() -> (tempfile::TempDir, CommandBuilder, Bridge) {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let bin = home.path().join("bin with spaces");
        std::fs::create_dir(&bin).unwrap();
        for agent in Agent::ALL {
            let real = bin.join(agent.command());
            std::fs::write(&real, "#!/bin/sh\nprintf '%s\\n' \"$@\"\n").unwrap();
            std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let mut cmd = CommandBuilder::new_default_prog();
        cmd.env("PATH", &bin);
        let bridge = Bridge::new(&mut cmd).unwrap();
        (home, cmd, bridge)
    }

    fn launch(home: &Path, cmd: &CommandBuilder, agent: Agent, env: &[(&str, &str)], args: &[&str]) -> String {
        // Run by name, as typed in the terminal, so PATH must resolve to the launcher.
        let output = std::process::Command::new("/bin/sh")
            .args(["-c", &format!(r#"exec {} "$@""#, agent.command()), "sh"])
            .args(args)
            .env_clear()
            .env("HOME", home)
            .env("PATH", cmd.get_env("PATH").unwrap())
            .envs(env.iter().copied())
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap()
    }

    #[test]
    fn pi_launcher_is_terminal_local_and_preserves_arguments() {
        let (home, cmd, bridge) = launcher_fixture();
        let home = home.path();
        let extension = bridge._dir.path().join("rowser.ts");
        let run = |args: &[&str]| launch(home, &cmd, Agent::Pi, &[], args);
        assert_eq!(
            run(&["--continue", "a ' b"]),
            format!("--extension\n{}\n--continue\na ' b\n", extension.display())
        );
        assert_eq!(run(&["--no-extensions"]), "--no-extensions\n");
        assert_eq!(run(&["update"]), "update\n");
        assert!(!home.join(".pi").exists());
        drop(bridge);
        assert!(!extension.exists());
    }

    #[test]
    fn omp_launcher_adds_extension_unless_opted_out_or_installed() {
        let (home, cmd, bridge) = launcher_fixture();
        let home = home.path();
        let extension = bridge._dir.path().join("rowser.ts");
        let run = |env: &[(&str, &str)], args: &[&str]| launch(home, &cmd, Agent::Omp, env, args);
        let with = |args: &str| format!("-e\n{}\n{args}", extension.display());
        assert_eq!(run(&[], &["--continue", "a ' b"]), with("--continue\na ' b\n"));
        assert_eq!(run(&[], &[]), with(""));
        // omp dispatches subcommands after a leading -e.
        assert_eq!(run(&[], &["config", "list"]), with("config\nlist\n"));
        for opt_out in [&["--no-extensions"][..], &["--no-tools"], &["--trusted-extension", "/x.ts"]] {
            assert_eq!(run(&[], opt_out), opt_out.iter().map(|a| format!("{a}\n")).collect::<String>());
        }
        assert_eq!(run(&[], &["--", "--no-tools"]), with("--\n--no-tools\n"));
        // A user-level copy (installed for Herdr) already loads; never register the tools twice.
        let installed = |dir: &Path| {
            std::fs::create_dir_all(dir.join("extensions")).unwrap();
            std::fs::write(dir.join("extensions/rowser.ts"), EXTENSION).unwrap();
        };
        installed(&home.join(".omp/profiles/work/agent"));
        assert_eq!(run(&[], &["--profile", "work"]), "--profile\nwork\n");
        assert_eq!(run(&[], &["--profile=work"]), "--profile=work\n");
        assert_eq!(run(&[], &["--profile", "other"]), with("--profile\nother\n"));
        installed(&home.join("custom-agent"));
        let custom = home.join("custom-agent");
        // The stub prints one empty line for no arguments.
        assert_eq!(run(&[("PI_CODING_AGENT_DIR", custom.to_str().unwrap())], &[]), "\n");
        installed(&home.join(".omp/agent"));
        assert_eq!(run(&[], &["-p", "hi"]), "-p\nhi\n");
        assert!(!home.join(".pi").exists());
    }

    #[test]
    #[ignore = "requires the Pi coding agent on PATH"]
    fn clean_pi_discovers_tools_and_checks_its_own_bridge() {
        clean_agent_discovers_tools_and_checks_its_own_bridge(
            Agent::Pi,
            "exec pi --offline --no-session --mode rpc -e ./probe.ts",
        );
    }

    #[test]
    #[ignore = "requires omp on PATH"]
    fn clean_omp_discovers_tools_and_checks_its_own_bridge() {
        clean_agent_discovers_tools_and_checks_its_own_bridge(
            Agent::Omp,
            "exec omp --offline --no-session --mode rpc -e ./probe.ts",
        );
    }

    fn clean_agent_discovers_tools_and_checks_its_own_bridge(agent: Agent, command: &str) {
        use std::process::{Command, Stdio};
        let tmp = tempfile::tempdir().unwrap();
        // Probe Pi's actual tool registry without making a provider request.
        std::fs::write(
            tmp.path().join("probe.ts"),
            r#"
            import { writeFileSync } from 'node:fs';
            export default function probe(pi) {
              pi.on('session_start', (_,ctx) => {
                const names=pi.getActiveTools().filter(n=>n.startsWith('rowser_'));
                writeFileSync('tools.json', JSON.stringify(names));
                ctx.shutdown();
              });
            }
        "#,
        )
        .unwrap();
        let mut cmd = CommandBuilder::new_default_prog();
        let bridge = Bridge::new(&mut cmd).unwrap();
        let mut process = Command::new("/bin/sh");
        process
            .current_dir(tmp.path())
            .args(["-c", command])
            .env_remove("HERDR_ENV")
            // Both agents honour this, so a user-level copy of the extension can't mask the launcher.
            .env("PI_CODING_AGENT_DIR", tmp.path().join("clean-agent"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped());
        for name in ["PATH", SOCKET, GRANT] {
            process.env(name, cmd.get_env(name).unwrap());
        }
        let child = process.spawn().unwrap();
        let req = bridge
            .requests
            .recv_timeout(Duration::from_secs(12))
            .unwrap();
        assert!(matches!(req.client, Client::Shell) && matches!(req.query, Query::Status));
        req.reply
            .send(json!({"connected":true,"scope":"off","shared_tabs":0}))
            .unwrap();
        let result = child.wait_with_output().unwrap();
        assert!(result.status.success(), "{agent:?} exited with {:?}", result.status);
        let names: Vec<String> =
            serde_json::from_slice(&std::fs::read(tmp.path().join("tools.json")).unwrap()).unwrap();
        assert_eq!(names.len(), 31);
        for name in [
            "rowser_new_tab",
            "rowser_close_tab",
            "rowser_activate_tab",
            "rowser_folders",
            "rowser_move_tab",
            "rowser_create_folder",
            "rowser_click_at",
            "rowser_insert",
            "rowser_press",
            "rowser_save_layout",
            "rowser_restore_layout",
            "rowser_export_layout",
        ] {
            assert!(names.iter().any(|n| n == name));
        }
        assert!(names.iter().any(|n| n == "rowser_status"));
    }

    #[test]
    fn new_pty_drops_herdr_pane_identity_but_keeps_config() {
        let tmp = tempfile::tempdir().unwrap();
        let mut cmd = CommandBuilder::new("/bin/sh");
        for key in [
            "ENV",
            "PANE_ID",
            "TAB_ID",
            "WORKSPACE_ID",
            "SOCKET_PATH",
            "STARTUP_CWD",
        ] {
            cmd.env(format!("HERDR_{key}"), "parent");
        }
        cmd.env("HERDR_CONFIG_PATH", "/custom/config.toml");
        cmd.args([
            "-c",
            r#"
            test -z "${HERDR_ENV+x}${HERDR_PANE_ID+x}${HERDR_TAB_ID+x}" || exit 1
            test -z "${HERDR_WORKSPACE_ID+x}${HERDR_SOCKET_PATH+x}${HERDR_STARTUP_CWD+x}" || exit 1
            printf '%s' "$HERDR_CONFIG_PATH:$TERM_PROGRAM" > result
        "#,
        ]);
        let mut shell = Shell::spawn(cmd, tmp.path(), 80, 24).unwrap();
        assert!(shell.child.take().unwrap().wait().unwrap().success());
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("result")).unwrap(),
            "/custom/config.toml:Rowser"
        );
    }

    #[test]
    fn real_pty_accepts_input_and_resize_and_tracks_cwd() {
        let tmp = tempfile::tempdir().unwrap();
        let mut shell = Shell::spawn(CommandBuilder::new("/bin/sh"), tmp.path(), 80, 24).unwrap();
        shell.resize(97, 34);
        assert!(shell.enqueue(b"stty size\n"));
        let mut out = String::new();
        for _ in 0..300 {
            let mut buf = Vec::new();
            shell.pump(Some(&mut buf)).unwrap();
            out.push_str(&String::from_utf8_lossy(&buf));
            if out.contains("34 97") {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(out.contains("34 97"), "{out}");
        assert_eq!(
            shell.cwd().unwrap().canonicalize().unwrap(),
            tmp.path().canonicalize().unwrap()
        );
    }

    #[test]
    fn a_redraw_and_click_progress_between_display_ticks() {
        let tmp = tempfile::tempdir().unwrap();
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.args(["-c", "stty -echo; dd if=/dev/zero bs=1024 count=32 2>/dev/null; touch ready; read key; printf %s \"$key\" > reply"]);
        let mut shell = Shell::spawn(cmd, tmp.path(), 80, 24).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let wait = || {
            assert!(std::time::Instant::now() < deadline, "PTY stalled");
            std::thread::sleep(Duration::from_millis(5));
        };
        while !tmp.path().join("ready").exists() {
            wait();
        }
        assert!(shell.enqueue(b"tab2\n"));
        while std::fs::read(tmp.path().join("reply")).unwrap_or_default() != b"tab2" {
            wait();
        }

        shell.pump(None).unwrap();
        let mut output = Vec::new();
        let mut batch = Vec::new();
        loop {
            match shell.pump(Some(&mut batch)) {
                Ok(()) => output.extend_from_slice(&batch),
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => break,
                Err(e) => panic!("{e}"),
            }
            wait();
        }
        assert_eq!(output, vec![0; 32 * 1024]);
    }

    #[test]
    fn context_socket_is_private_per_shell_and_removed_on_close() {
        use std::os::unix::fs::PermissionsExt;
        let mut cmd = CommandBuilder::new_default_prog();
        let bridge = Bridge::new(&mut cmd).unwrap();
        let path = PathBuf::from(cmd.get_env(SOCKET).unwrap());
        assert_eq!(
            path.parent()
                .unwrap()
                .metadata()
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        let mut other = UnixStream::connect(&path).unwrap();
        writeln!(other, "{}", json!(["other", "Tabs"])).unwrap();
        let grant = cmd.get_env(GRANT).unwrap().to_str().unwrap();
        let mut stream = UnixStream::connect(&path).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        writeln!(
            stream,
            "{}",
            serde_json::to_string(&(grant, Query::Selection(None))).unwrap()
        )
        .unwrap();
        let request = bridge
            .requests
            .recv_timeout(Duration::from_secs(3))
            .unwrap();
        assert!(matches!(request.query, Query::Selection(None)));
        request.reply.send(json!({"selection":"known"})).unwrap();
        let response: Value = serde_json::from_reader(stream).unwrap();
        assert_eq!(response["selection"], "known");
        drop(bridge);
        assert!(!path.exists());
    }
}

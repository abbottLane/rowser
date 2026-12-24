//! Discover the focused workspace on the local default server. The renderer
//! gets a display name and opaque choice, never a socket path or agent link.
use super::*;
use crate::terminal::EXTENSION;
use std::os::unix::fs::{FileTypeExt, MetadataExt};

const UNAVAILABLE: &str = "No local Herdr workspace found. Run herdr in this terminal, focus a workspace and try again. For another server, use Browser access and pair manually.";
const CHANGED: &str = "Herdr changed. Open Connect agents again to check the workspace.";
const INSTALL: &str = "Could not install the Rowser agent extension. Check rowser.ts in ~/.pi/agent/extensions (and ~/.omp/agent/extensions if you use omp). Rowser won't overwrite a different copy.";
const SAVE: &str =
    "Could not save the workspace link. Check permissions on ~/.pi/agent/rowser-herdr.";
const DISCONNECTED: &str = "Rowser Herdr workspace not connected. Click Connect agents in the Rowser terminal header and choose a sharing scope.";
const EXTENSION_HEADER: &[u8] = b"// Rowser's per-terminal protocol, not a shell command.";

type Result<T> = std::result::Result<T, &'static str>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExtensionState {
    Current,
    Missing,
    Upgrade,
}

fn read_private_json(path: &Path) -> std::result::Result<Value, &'static str> {
    let meta = fs::symlink_metadata(path).map_err(|_| DISCONNECTED)?;
    if !meta.is_file()
        || meta.uid() != unsafe { libc::getuid() }
        || (meta.mode() & 0o077) != 0
        || meta.len() > 4096
    {
        return Err(DISCONNECTED);
    }
    let bytes = fs::read(path).map_err(|_| DISCONNECTED)?;
    serde_json::from_slice(&bytes).map_err(|_| DISCONNECTED)
}

fn valid_route_path(path: &Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    let Some(parent) = path.parent().and_then(|p| p.file_name()) else {
        return false;
    };
    let Some(file) = path.file_name().and_then(|f| f.to_str()) else {
        return false;
    };
    let Some(stem) = file.strip_suffix(".json") else {
        return false;
    };
    parent == "terminal-links"
        && stem.len() == 64
        && stem.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn valid_token(token: &str) -> bool {
    token.len() == 36
        && token
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f' | b'-'))
}

fn valid_endpoint(endpoint: &str) -> bool {
    endpoint.len() == 8 && endpoint.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// Resolves the live Rowser socket and auth token for the current Herdr workspace
/// using the same private link protocol as the bundled Pi extension.
pub fn resolve_link() -> io::Result<(PathBuf, String)> {
    let socket_path = std::env::var_os("HERDR_SOCKET_PATH")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or_else(|| io::Error::other(DISCONNECTED))?;
    let ws_id = std::env::var("HERDR_WORKSPACE_ID")
        .ok()
        .filter(|id| valid_workspace(id))
        .ok_or_else(|| io::Error::other(DISCONNECTED))?;
    let pane_id = std::env::var("HERDR_PANE_ID").map_err(|_| io::Error::other(DISCONNECTED))?;
    if !pane_id.starts_with(&format!("{ws_id}:")) {
        return Err(io::Error::other(DISCONNECTED));
    }
    let home = std::env::home_dir().ok_or_else(|| io::Error::other(DISCONNECTED))?;
    resolve_link_in(&socket_path, &ws_id, &home.join(".pi/agent"))
        .map_err(io::Error::other)
}

fn resolve_link_in(
    herdr_socket: &Path,
    ws_id: &str,
    agent_dir: &Path,
) -> std::result::Result<(PathBuf, String), &'static str> {
    let ws_key = key(herdr_socket, ws_id).map_err(|_| DISCONNECTED)?;
    let link_file = agent_dir.join("rowser-herdr").join(format!("{ws_key}.json"));
    let link = read_private_json(&link_file)?;
    let route_str = link["route"].as_str().ok_or(DISCONNECTED)?;
    let token = link["token"].as_str().ok_or(DISCONNECTED)?;
    let route_path = Path::new(route_str);
    if !valid_route_path(route_path) || !valid_token(token) {
        return Err(DISCONNECTED);
    }
    let route = read_private_json(route_path)?;
    if route["herdr"].as_str() != Some(ws_id)
        || route["verifier"].as_str() != Some(verifier(token).as_str())
    {
        return Err(DISCONNECTED);
    }
    let endpoint = route["endpoint"].as_str().ok_or(DISCONNECTED)?;
    if !valid_endpoint(endpoint) {
        return Err(DISCONNECTED);
    }
    let dir = PathBuf::from(format!("/tmp/rowser-{endpoint}"));
    let sock = dir.join("context");
    let uid = unsafe { libc::getuid() };
    let dir_meta = fs::symlink_metadata(&dir).map_err(|_| DISCONNECTED)?;
    let sock_meta = fs::symlink_metadata(&sock).map_err(|_| DISCONNECTED)?;
    if !dir_meta.is_dir()
        || dir_meta.uid() != uid
        || (dir_meta.mode() & 0o077) != 0
        || !sock_meta.file_type().is_socket()
        || sock_meta.uid() != uid
    {
        return Err(DISCONNECTED);
    }
    Ok((sock, format!("pi:{token}")))
}

#[derive(Deserialize)]
struct Workspace {
    workspace_id: String,
    #[serde(default)]
    label: Option<String>,
    focused: bool,
}

pub struct Target {
    socket: PathBuf,
    /// Pi's agent directory. Both agents' extension copies read workspace links from here.
    agent: PathBuf,
    /// Where each installed agent auto-discovers user extensions.
    extensions: Vec<PathBuf>,
    workspace: Workspace,
    key: String,
    choice: String,
    install: bool,
}

// Keep in sync with workspace() in integrations/pi/rowser.ts. Node uses 0
// when the filesystem has no birth time. A replacement server must not
// inherit the previous generation's workspace IDs.
fn key(path: &Path, id: &str) -> Result<String> {
    let meta = fs::symlink_metadata(path).map_err(|_| UNAVAILABLE)?;
    if !meta.file_type().is_socket() || meta.uid() != unsafe { libc::getuid() } {
        return Err(UNAVAILABLE);
    }
    let birth = meta
        .created()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    Ok(verifier(&format!(
        "{}\0{}:{}:{}\0{}",
        path.to_str().ok_or(UNAVAILABLE)?,
        meta.dev(),
        meta.ino(),
        birth,
        id
    )))
}

fn extension_state(path: &Path) -> Result<ExtensionState> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(ExtensionState::Missing),
        Ok(m) if m.is_file() && m.uid() == unsafe { libc::getuid() } && m.len() <= 256 * 1024 => {
            let Ok(data) = fs::read(path) else {
                return Err(INSTALL);
            };
            if data == EXTENSION {
                Ok(ExtensionState::Current)
            } else if data.starts_with(EXTENSION_HEADER) {
                Ok(ExtensionState::Upgrade)
            } else {
                Err(INSTALL)
            }
        }
        _ => Err(INSTALL),
    }
}

impl Target {
    /// Silently upgrades any already-installed Rowser-managed `rowser.ts` extension copies
    /// under `~/.pi/agent/extensions` or `~/.omp/agent/extensions` without creating new files
    /// or overwriting user-customized copies.
    pub fn upgrade_installed_extensions() {
        let Some(home) = std::env::home_dir() else {
            return;
        };
        Self::upgrade_installed_extensions_in(&home);
    }

    fn upgrade_installed_extensions_in(home: &Path) {
        for dir in [
            home.join(".pi/agent/extensions"),
            home.join(".omp/agent/extensions"),
        ] {
            let path = dir.join("rowser.ts");
            if matches!(extension_state(&path), Ok(ExtensionState::Upgrade))
                && let Ok(mut file) = tempfile::NamedTempFile::new_in(&dir)
                && file.write_all(EXTENSION).is_ok()
            {
                let _ = file.persist(&path);
            }
        }
    }

    pub fn socket_exists() -> bool {
        let Some(home) = std::env::home_dir() else {
            return false;
        };
        let socket = home.join(".config/herdr/herdr.sock");
        fs::symlink_metadata(&socket)
            .is_ok_and(|m| m.file_type().is_socket() && m.uid() == unsafe { libc::getuid() })
    }

    pub fn discover() -> Receiver<Result<Self>> {
        let (tx, rx) = mpsc::channel();
        // Never wait for Herdr (or run a shell/CLI) on the browser UI thread.
        let _ = std::thread::Builder::new()
            .name("rowser-herdr".into())
            .spawn(move || {
                let Some(home) = std::env::home_dir() else {
                    return;
                };
                let socket = home.join(".config/herdr/herdr.sock");
                let _ = tx.send(Self::lookup(socket, &home));
            });
        rx
    }

    /// Background check for auto-connecting or re-linking the focused local Herdr workspace.
    /// Returns `Ok(None)` when the workspace is already linked to `current_route` with matching verifier.
    pub fn discover_auto(
        current_herdr: Option<String>,
        current_route: PathBuf,
        current_verifier: Option<String>,
    ) -> Receiver<Result<Option<Self>>> {
        let (tx, rx) = mpsc::channel();
        let _ = std::thread::Builder::new()
            .name("rowser-herdr-auto".into())
            .spawn(move || {
                let Some(home) = std::env::home_dir() else {
                    return;
                };
                let socket = home.join(".config/herdr/herdr.sock");
                let _ = tx.send(Self::lookup_if_needed(
                    socket,
                    &home,
                    current_herdr.as_deref(),
                    &current_route,
                    current_verifier.as_deref(),
                ));
            });
        rx
    }

    fn lookup_if_needed(
        socket: PathBuf,
        home: &Path,
        current_herdr: Option<&str>,
        current_route: &Path,
        current_verifier: Option<&str>,
    ) -> Result<Option<Self>> {
        let target = Self::lookup(socket, home)?;
        if !target.install
            && current_herdr == Some(target.workspace.workspace_id.as_str())
            && let Some(expected_verifier) = current_verifier
        {
            let link_file = target
                .agent
                .join("rowser-herdr")
                .join(format!("{}.json", target.key));
            if let Ok(link) = read_private_json(&link_file)
                && link["route"].as_str() == current_route.to_str()
                && link["token"]
                    .as_str()
                    .is_some_and(|t| valid_token(t) && verifier(t) == expected_verifier)
            {
                return Ok(None);
            }
        }
        Ok(Some(target))
    }

    fn lookup(socket: PathBuf, home: &Path) -> Result<Self> {
        let agent = home.join(".pi/agent");
        let mut extensions = vec![agent.join("extensions")];
        // omp loads the same extension, but only from its own agent directory.
        let omp = home.join(".omp");
        if omp.is_dir() {
            extensions.push(omp.join("agent/extensions"));
        }
        let generation = key(&socket, "")?;
        let mut stream = UnixStream::connect(&socket).map_err(|_| UNAVAILABLE)?;
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .map_err(|_| UNAVAILABLE)?;
        stream
            .set_write_timeout(Some(Duration::from_secs(1)))
            .map_err(|_| UNAVAILABLE)?;
        stream
            .write_all(
                b"{\"id\":\"rowser:workspaces\",\"method\":\"workspace.list\",\"params\":{}}\n",
            )
            .map_err(|_| UNAVAILABLE)?;
        let mut line = String::new();
        BufReader::new(stream.take(1024 * 1024))
            .read_line(&mut line)
            .map_err(|_| UNAVAILABLE)?;
        let mut reply: Value = serde_json::from_str(&line).map_err(|_| UNAVAILABLE)?;
        if reply["id"] != "rowser:workspaces" || reply["result"]["type"] != "workspace_list" {
            return Err(UNAVAILABLE);
        }
        let list: Vec<Workspace> = serde_json::from_value(reply["result"]["workspaces"].take())
            .map_err(|_| UNAVAILABLE)?;
        let mut focused = list.into_iter().filter(|w| w.focused);
        let workspace = focused.next().ok_or(UNAVAILABLE)?;
        if focused.next().is_some() || !valid_workspace(&workspace.workspace_id) {
            return Err(UNAVAILABLE);
        }
        let workspace_key = key(&socket, &workspace.workspace_id)?;
        if generation != key(&socket, "")? {
            return Err(CHANGED);
        }
        let mut install = false;
        for dir in &extensions {
            install |= extension_state(&dir.join("rowser.ts"))? != ExtensionState::Current;
        }
        Ok(Self {
            socket,
            agent,
            extensions,
            workspace,
            key: workspace_key,
            choice: Uuid::new_v4().to_string(),
            install,
        })
    }

    pub fn workspace_id(&self) -> &str {
        &self.workspace.workspace_id
    }

    pub fn description(&self) -> Value {
        json!({"choice":self.choice,"id":self.workspace.workspace_id,"label":self.workspace.label,"install":self.install})
    }

    pub fn connect(self, choice: &str, pairing: &mut Pairing) -> Result<()> {
        if self.choice != choice || pairing.paired() {
            return Err(CHANGED);
        }
        self.publish(pairing)
    }

    /// Automatically links or refreshes the focused local Herdr workspace without requiring a manual confirmation token.
    pub fn connect_auto(self, pairing: &mut Pairing) -> Result<()> {
        self.publish(pairing)
    }

    fn publish(self, pairing: &mut Pairing) -> Result<()> {
        let id = &self.workspace.workspace_id;
        if key(&self.socket, id)? != self.key {
            return Err(CHANGED);
        }
        let dir = self.agent.join("rowser-herdr");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .map_err(|_| SAVE)?;
        let meta = fs::symlink_metadata(&dir).map_err(|_| SAVE)?;
        if !meta.is_dir() || meta.uid() != unsafe { libc::getuid() } || meta.mode() & 0o077 != 0 {
            return Err(SAVE);
        }
        for extensions in &self.extensions {
            let extension = extensions.join("rowser.ts");
            let state = extension_state(&extension)?;
            if state == ExtensionState::Current {
                continue;
            }
            if !self.install {
                return Err(CHANGED);
            }
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(extensions)
                .map_err(|_| INSTALL)?;
            let mut file = tempfile::NamedTempFile::new_in(extensions).map_err(|_| INSTALL)?;
            file.write_all(EXTENSION).map_err(|_| INSTALL)?;
            match state {
                ExtensionState::Missing => {
                    file.persist_noclobber(extension).map_err(|_| INSTALL)?;
                }
                ExtensionState::Upgrade => {
                    file.persist(extension).map_err(|_| INSTALL)?;
                }
                ExtensionState::Current => unreachable!(),
            }
        }
        // Publish the same private file each agent already checks on each request.
        // Stage it before recording the verifier; roll back on publish failure.
        let mut file = tempfile::NamedTempFile::new_in(&dir).map_err(|_| SAVE)?;
        let token = Uuid::new_v4().to_string();
        serde_json::to_writer(&mut file, &json!({"token":token,"route":pairing.path}))
            .map_err(|_| SAVE)?;
        pairing.link(&token, Some(id)).map_err(|_| SAVE)?;
        if file
            .persist(dir.join(format!("{}.json", self.key)))
            .is_err()
        {
            let _ = pairing.forget();
            return Err(SAVE);
        }
        Ok(())
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub(in crate::terminal::pairing) fn focused(root: &Path, listener: &UnixListener) -> Target {
        let server = listener.try_clone().unwrap();
        let handle = std::thread::spawn(move || {
            let (mut client, _) = server.accept().unwrap();
            let mut line = String::new();
            BufReader::new(&client).read_line(&mut line).unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["method"], "workspace.list");
            writeln!(
                client,
                "{}",
                json!({"id":request["id"], "result":{"type":"workspace_list","workspaces":[
                    {"workspace_id":"w2", "focused":false},
                    {"workspace_id":"w9", "focused":true,"label":"Rowser"}
                ]}})
            )
            .unwrap();
        });
        let target = Target::lookup(root.join("herdr.sock"), root).unwrap();
        handle.join().unwrap();
        assert_eq!(target.description()["id"], "w9");
        target
    }

    #[test]
    fn reject_unconfirmed_or_replaced_server_and_preserve_custom_extension() {
        let root = tempfile::tempdir_in("/tmp").unwrap();
        let root = root.path();
        let socket = root.join("herdr.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let mut pairing = Pairing::restore(&root.join("terminal-links"), "tab", "test");
        let target = focused(root, &listener);
        assert_eq!(target.connect("wrong", &mut pairing), Err(CHANGED));
        assert!(!root.join(".pi").exists());
        let target = focused(root, &listener);
        let choice = target.choice.clone();
        fs::remove_file(&socket).unwrap();
        let replacement = UnixListener::bind(socket).unwrap();
        assert_eq!(target.connect(&choice, &mut pairing), Err(CHANGED));
        let target = focused(root, &replacement);
        let choice = target.choice.clone();
        let path = root.join(".pi/agent/extensions/rowser.ts");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "custom").unwrap();
        assert_eq!(target.connect(&choice, &mut pairing), Err(INSTALL));
        assert!(!pairing.paired());
        assert_eq!(fs::read_to_string(path).unwrap(), "custom");
    }

    #[test]
    fn install_extension_for_omp_only_when_omp_is_set_up() {
        let root = tempfile::tempdir_in("/tmp").unwrap();
        let root = root.path();
        let listener = UnixListener::bind(root.join("herdr.sock")).unwrap();
        let mut pairing = Pairing::restore(&root.join("terminal-links"), "tab", "test");
        let omp = root.join(".omp/agent/extensions/rowser.ts");
        let target = focused(root, &listener);
        assert_eq!(target.extensions.len(), 1);
        fs::create_dir(root.join(".omp")).unwrap();
        // Pi already has this copy; omp still needs one.
        let pi = root.join(".pi/agent/extensions/rowser.ts");
        fs::create_dir_all(pi.parent().unwrap()).unwrap();
        fs::write(&pi, EXTENSION).unwrap();
        let target = focused(root, &listener);
        assert_eq!(target.description()["install"], true);
        let choice = target.choice.clone();
        target.connect(&choice, &mut pairing).unwrap();
        assert!(pairing.paired());
        assert_eq!(fs::read(&omp).unwrap(), EXTENSION);
        assert_eq!(fs::read(&pi).unwrap(), EXTENSION);
        assert_eq!(focused(root, &listener).description()["install"], false);
    }

    #[test]
    fn auto_connect_upgrades_bundled_extension_and_skips_when_already_linked() {
        let root = tempfile::tempdir_in("/tmp").unwrap();
        let root = root.path();
        let socket = root.join("herdr.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let mut pairing = Pairing::restore(&root.join("terminal-links"), "tab", "test");

        // Pre-populate an older Rowser-managed extension; it should be upgraded in place.
        let pi = root.join(".pi/agent/extensions/rowser.ts");
        fs::create_dir_all(pi.parent().unwrap()).unwrap();
        fs::write(&pi, b"// Rowser's per-terminal protocol, not a shell command.\n// old\n").unwrap();

        let target = focused(root, &listener);
        assert_eq!(target.description()["install"], true);
        target.connect_auto(&mut pairing).unwrap();
        assert!(pairing.paired());
        assert_eq!(pairing.herdr(), Some("w9"));
        assert_eq!(fs::read(&pi).unwrap(), EXTENSION);

        // Once linked with matching route and verifier, lookup_if_needed is a no-op.
        let server = listener.try_clone().unwrap();
        let handle = std::thread::spawn(move || {
            let (mut client, _) = server.accept().unwrap();
            let mut line = String::new();
            BufReader::new(&client).read_line(&mut line).unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            writeln!(
                client,
                "{}",
                json!({"id":request["id"], "result":{"type":"workspace_list","workspaces":[
                    {"workspace_id":"w9", "focused":true,"label":"Rowser"}
                ]}})
            )
            .unwrap();
        });
        let unchanged = Target::lookup_if_needed(
            socket.clone(),
            root,
            pairing.herdr(),
            pairing.route(),
            pairing.verifier_hash(),
        )
        .unwrap();
        handle.join().unwrap();
        assert!(unchanged.is_none());

        // If Herdr restarts (new socket inode), lookup_if_needed returns Some(target) and connect_auto re-links.
        fs::remove_file(&socket).unwrap();
        let replacement = UnixListener::bind(&socket).unwrap();
        let server = replacement.try_clone().unwrap();
        let handle = std::thread::spawn(move || {
            let (mut client, _) = server.accept().unwrap();
            let mut line = String::new();
            BufReader::new(&client).read_line(&mut line).unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            writeln!(
                client,
                "{}",
                json!({"id":request["id"], "result":{"type":"workspace_list","workspaces":[
                    {"workspace_id":"w12", "focused":true,"label":"Next"}
                ]}})
            )
            .unwrap();
        });
        let refreshed = Target::lookup_if_needed(
            socket,
            root,
            pairing.herdr(),
            pairing.route(),
            pairing.verifier_hash(),
        )
        .unwrap()
        .expect("restarted Herdr should require re-linking");
        handle.join().unwrap();
        refreshed.connect_auto(&mut pairing).unwrap();
        assert_eq!(pairing.herdr(), Some("w12"));
    }
}

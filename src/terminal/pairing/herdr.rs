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

type Result<T> = std::result::Result<T, &'static str>;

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

fn extension_missing(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
        Ok(m)
            if m.is_file()
                && m.len() == EXTENSION.len() as u64
                && fs::read(path).is_ok_and(|data| data == EXTENSION) =>
        {
            Ok(false)
        }
        _ => Err(INSTALL),
    }
}

impl Target {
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
            install |= extension_missing(&dir.join("rowser.ts"))?;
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

    pub fn description(&self) -> Value {
        json!({"choice":self.choice,"id":self.workspace.workspace_id,"label":self.workspace.label,"install":self.install})
    }

    pub fn connect(self, choice: &str, pairing: &mut Pairing) -> Result<()> {
        let id = &self.workspace.workspace_id;
        if self.choice != choice || pairing.paired() || key(&self.socket, id)? != self.key {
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
            if !extension_missing(&extension)? {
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
            file.persist_noclobber(extension).map_err(|_| INSTALL)?;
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
}

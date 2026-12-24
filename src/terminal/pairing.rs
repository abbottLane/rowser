//! An optional link to one Pi process or Herdr workspace. Only a verifier and the
//! current socket locator survive a Rowser restart, never a grant or sharing scope.
pub mod herdr;
use super::*;
use aws_lc_rs::constant_time::verify_slices_are_equal;
use aws_lc_rs::digest::{SHA256, digest};
use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn verifier(token: &str) -> String {
    digest(&SHA256, token.as_bytes())
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[derive(Serialize, Deserialize)]
struct Record {
    endpoint: String,
    verifier: String,
    expires: Option<u64>,
    herdr: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    herdr_workspaces: Vec<String>,
}

impl Record {
    fn active(&self) -> bool {
        match (&self.herdr, self.expires) {
            (None, Some(deadline)) => deadline > now(),
            (Some(workspace), None) => {
                valid_workspace(workspace)
                    && self.herdr_workspaces.iter().all(|w| valid_workspace(w))
            }
            _ => false,
        }
    }
}

fn valid_workspace(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

const MAX_REDEEM_ATTEMPTS: u8 = 5;

struct Invitation {
    pin: String,
    deadline: Instant,
    herdr: bool,
    failed_attempts: u8,
}

pub struct Pairing {
    path: PathBuf,
    endpoint: String,
    invitation: Option<Invitation>,
    record: Option<Record>,
}

impl Pairing {
    pub fn restore(dir: &Path, tab: &str, endpoint: &str) -> Self {
        let dir = std::path::absolute(dir).unwrap_or_else(|_| dir.to_owned());
        let path = dir.join(format!("{}.json", verifier(tab)));
        let mut link = Self {
            path,
            endpoint: endpoint.into(),
            invitation: None,
            record: None,
        };
        if let Ok(data) = fs::read(&link.path)
            && let Ok(mut record) = serde_json::from_slice::<Record>(&data)
        {
            if record.active() {
                record.endpoint = endpoint.into();
                if link.store(&record).is_ok() {
                    link.record = Some(record);
                }
            } else {
                let _ = fs::remove_file(&link.path);
            }
        }
        link
    }

    fn store(&self, record: &Record) -> io::Result<()> {
        let dir = self.path.parent().unwrap();
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(&mut file, record)?;
        file.persist(&self.path)?;
        Ok(())
    }

    pub fn invite(&mut self, herdr: bool) {
        if !self.paired() {
            self.invitation = Some(Invitation {
                pin: Uuid::new_v4().simple().to_string()[..12].to_owned(),
                deadline: Instant::now() + Duration::from_secs(120),
                herdr,
                failed_attempts: 0,
            });
        }
    }

    pub fn cancel(&mut self) {
        self.invitation = None;
    }

    pub fn code(&self) -> Option<String> {
        let invite = self.invitation.as_ref()?;
        let prefix = if invite.herdr { "herdr-" } else { "" };
        (Instant::now() < invite.deadline)
            .then(|| format!("{prefix}{}-{}", self.endpoint, invite.pin))
    }

    pub fn herdr(&self) -> Option<&str> {
        self.record.as_ref()?.herdr.as_deref()
    }

    pub fn herdr_workspaces(&self) -> Vec<String> {
        let Some(record) = self.record.as_ref().filter(|r| r.active()) else {
            return Vec::new();
        };
        let mut list = record.herdr_workspaces.clone();
        if let Some(ws) = &record.herdr
            && !list.iter().any(|w| w == ws)
        {
            list.push(ws.clone());
        }
        list
    }

    pub fn route(&self) -> &Path {
        &self.path
    }

    pub fn verifier_hash(&self) -> Option<&str> {
        self.record.as_ref().filter(|r| r.active()).map(|r| r.verifier.as_str())
    }

    pub fn paired(&self) -> bool {
        self.record.as_ref().is_some_and(Record::active)
    }

    pub fn forget(&mut self) -> io::Result<()> {
        self.cancel();
        self.record = None;
        match fs::remove_file(&self.path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }

    pub fn authorize(&self, token: &str) -> bool {
        let computed = verifier(token);
        self.record.as_ref().is_some_and(|r| {
            r.active()
                && verify_slices_are_equal(r.verifier.as_bytes(), computed.as_bytes()).is_ok()
        })
    }

    // Sent exclusively to the connecting client, never to the terminal renderer.
    pub fn redeem(&mut self, pin: &str, herdr: Option<&str>) -> Value {
        // A single-process code must never be upgraded into a durable link.
        let valid = !herdr.is_some_and(|id| !valid_workspace(id))
            && self.invitation.as_ref().is_some_and(|invite| {
                verify_slices_are_equal(invite.pin.as_bytes(), pin.as_bytes()).is_ok()
                    && invite.herdr == herdr.is_some()
                    && Instant::now() < invite.deadline
            });
        if !valid {
            if let Some(invite) = self.invitation.as_mut() {
                invite.failed_attempts = invite.failed_attempts.saturating_add(1);
                if invite.failed_attempts >= MAX_REDEEM_ATTEMPTS {
                    self.invitation = None;
                }
            }
            return json!({"error":"Invalid or expired pairing code"});
        }
        self.cancel();
        let token = Uuid::new_v4().to_string();
        if self.link(&token, herdr).is_err() {
            return json!({"error":"Cannot save Rowser pairing"});
        }
        json!({"token":token,"route":self.path})
    }

    fn link(&mut self, token: &str, herdr: Option<&str>) -> io::Result<()> {
        let workspaces = herdr.map(|id| vec![id.to_owned()]).unwrap_or_default();
        self.link_workspaces(token, herdr, workspaces)
    }

    fn link_workspaces(
        &mut self,
        token: &str,
        herdr: Option<&str>,
        herdr_workspaces: Vec<String>,
    ) -> io::Result<()> {
        let record = Record {
            endpoint: self.endpoint.clone(),
            verifier: verifier(token),
            expires: herdr.is_none().then(|| now() + 86400),
            herdr: herdr.map(str::to_owned),
            herdr_workspaces,
        };
        self.store(&record)?;
        self.cancel();
        self.record = Some(record);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn single_use_reconnect_is_tab_bound_and_revocable() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("links");
        let mut link = Pairing::restore(&dir, "one", "old");
        link.invite(false);
        let code = link.code().unwrap();
        let pin = code.strip_prefix("old-").unwrap();
        assert!(link.redeem("wrong", None)["error"].is_string());
        assert!(link.redeem(pin, Some("w1"))["error"].is_string());
        let reply = link.redeem(pin, None);
        let token = reply["token"].as_str().unwrap();
        assert!(link.redeem(pin, None)["error"].is_string());
        assert!(!link.authorize(pin));
        drop(link);
        assert!(!Pairing::restore(&dir, "two", "other").authorize(token));
        let mut resumed = Pairing::restore(&dir, "one", "new");
        assert!(resumed.authorize(token));
        let saved = fs::read_to_string(reply["route"].as_str().unwrap()).unwrap();
        assert!(saved.contains("new") && !saved.contains(token));
        resumed.forget().unwrap();
        assert!(!resumed.authorize(token));
        assert!(!Pairing::restore(&dir, "one", "again").paired());
    }

    #[test]
    fn herdr_invitation_is_workspace_only_and_revocable() {
        let root = tempfile::tempdir().unwrap();
        let mut link = Pairing::restore(root.path(), "one", "first");
        link.invite(true);
        let code = link.code().unwrap();
        let pin = code.strip_prefix("herdr-first-").unwrap();
        for invalid in [None, Some(""), Some("../../other"), Some("w1:p1")] {
            assert!(link.redeem(pin, invalid)["error"].is_string());
        }
        let reply = link.redeem(pin, Some("wA"));
        let token = reply["token"].as_str().unwrap();
        assert!(link.redeem(pin, Some("wB"))["error"].is_string());
        let mut restored = Pairing::restore(root.path(), "one", "second");
        assert_eq!(restored.herdr(), Some("wA"));
        assert!(restored.authorize(token));
        restored.forget().unwrap();
        assert!(!restored.authorize(token));
        assert!(!Pairing::restore(root.path(), "one", "third").paired());
    }

    #[test]
    #[ignore = "requires Node and PI_ROOT pointing at a Pi installation"]
    fn pi_reconnects_after_bridge_replacement() {
        reconnect(false, false);
    }

    #[test]
    #[ignore = "requires Node and PI_ROOT pointing at a Pi installation"]
    fn herdr_workspace_reconnects_across_panes_and_bridge_replacement() {
        reconnect(true, false);
    }

    #[test]
    #[ignore = "requires Node and PI_ROOT pointing at a Pi installation"]
    fn connect_agents_without_pairing_code() {
        reconnect(true, true);
    }

    fn reconnect(herdr: bool, direct: bool) {
        use std::process::{Command, Stdio};
        let root = tempfile::tempdir_in("/tmp").unwrap();
        let dir = root.path().join("terminal-links");
        let make_bridge = || {
            let bridge = Bridge::new(&mut CommandBuilder::new_default_prog()).unwrap();
            let endpoint = bridge
                ._dir
                .path()
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .strip_prefix("rowser-")
                .unwrap();
            let pairing = Pairing::restore(&dir, "tab", endpoint);
            (bridge, pairing)
        };
        let (first, mut pairing) = make_bridge();
        let socket = root.path().join("herdr.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let mut node = Command::new("node");
        node.arg("integrations/pi/bridge-test.mjs")
            .env("HOME", root.path())
            .env_remove("ROWSER_CONTEXT_GRANT")
            .env_remove("ROWSER_SOCKET")
            .env_remove("HERDR_ENV");
        if herdr {
            node.env("HERDR_ENV", "1")
                .env("HERDR_SOCKET_PATH", socket)
                .env("HERDR_WORKSPACE_ID", "w9")
                .env("HERDR_PANE_ID", "w9:p1");
        } else {
            node.env("ROWSER_SOCKET", root.path().join("closed"))
                .env("ROWSER_CONTEXT_GRANT", "fixture");
        }
        if direct {
            let target = herdr::tests::focused(root.path(), &listener);
            let display = target.description();
            assert_eq!(display["install"], true);
            target
                .connect(display["choice"].as_str().unwrap(), &mut pairing)
                .unwrap();
            assert_eq!(
                herdr::tests::focused(root.path(), &listener).description()["install"],
                false
            );
            node.arg("direct");
        }
        let mut child = node.stdin(Stdio::piped()).spawn().unwrap();
        let next = |bridge: &Bridge| {
            bridge
                .requests
                .recv_timeout(Duration::from_secs(6))
                .unwrap()
        };
        if !direct {
            pairing.invite(herdr);
            writeln!(child.stdin.take().unwrap(), "{}", pairing.code().unwrap()).unwrap();
            let req = next(&first);
            let Client::Pair(pin, workspace) = req.client else {
                panic!("expected pairing")
            };
            assert_eq!(workspace.as_deref(), herdr.then_some("w9"));
            req.reply
                .send(pairing.redeem(&pin, workspace.as_deref()))
                .unwrap();
        }
        let status = next(&first);
        assert!(matches!(status.client,Client::Paired(ref token) if pairing.authorize(token)));
        let (second, mut resumed) = make_bridge();
        status
            .reply
            .send(json!({"scope":"page","shared_tabs":1}))
            .unwrap();
        drop(first);
        for index in 0..8 {
            let req = next(&second);
            assert!(matches!(req.client,Client::Paired(ref token) if resumed.authorize(token)));
            let result = match (index, req.query) {
                (0, Query::Status) => json!({"scope":"off","shared_tabs":0}),
                (1, Query::Status) => {
                    json!({"scope":"folder","shared_tabs":2,"screenshots":true,"control":false,"title":"do-not-attach"})
                }
                (2, Query::Recent) => json!([{"id":"sample"}]),
                (3, Query::Screenshot(Some(id))) if id == "sample" => json!({"png":"iVBORw0KGgo="}),
                (4, Query::Act(None, Action::NewTab { url, .. })) if url == "https://docs.new/" => {
                    json!({"error":"Action declined"})
                }
                (5, Query::Act(Some(id), Action::Insert { target, text }))
                    if id == "sample"
                        && target.as_deref() == Some("@abcd123456-1")
                        && text == "Testing 🦀" =>
                {
                    json!({"error":"Action declined"})
                }
                (6, Query::Act(Some(id), Action::Press { target, key }))
                    if id == "sample"
                        && target.as_deref() == Some("@abcd123456-1")
                        && key == "Mod+B" =>
                {
                    json!({"error":"Action declined"})
                }
                (7, Query::Act(Some(id), Action::Fill { target, value }))
                    if id == "sample" && target == "@abcd123456-1" && value == "a ' b" =>
                {
                    resumed.forget().unwrap();
                    json!({"error":"Action declined"})
                }
                _ => panic!("unexpected request"),
            };
            req.reply.send(result).unwrap();
        }
        assert!(child.wait().unwrap().success());
    }

    #[test]
    fn expired_or_cancelled_codes_do_not_pair() {
        let root = tempfile::tempdir().unwrap();
        let mut link = Pairing::restore(root.path(), "tab", "abc");
        link.invite(false);
        let invite = link.invitation.as_mut().unwrap();
        invite.deadline = Instant::now();
        let pin = invite.pin.clone();
        assert!(link.redeem(&pin, None)["error"].is_string());
        link.invite(false);
        let pin = link.invitation.as_ref().unwrap().pin.clone();
        link.cancel();
        assert!(link.redeem(&pin, None)["error"].is_string());

        // Repeated wrong PIN guesses invalidate the active invitation.
        link.invite(false);
        let pin = link.invitation.as_ref().unwrap().pin.clone();
        for _ in 0..MAX_REDEEM_ATTEMPTS {
            assert!(link.redeem("wrong-pin-00", None)["error"].is_string());
        }
        assert!(link.redeem(&pin, None)["error"].is_string());
    }
}

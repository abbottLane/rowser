//! UI-thread adapter. The terminal renderer can address only its own native session.
mod input;
use super::*;
use crate::model::{TERMINAL_URL, Tab};
use crate::terminal::{
    Action, Client as BridgeClient, HerdrTarget, Pairing, Query, Request, Shell, appearance,
};
use base64::prelude::*;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Terminals {
    pub(super) sessions: HashMap<String, Session>,
    // Only an explicit + Pi click launches Pi. Never replay on workspace restore.
    pub(super) launch_pi: HashSet<String>,
    pair_dir: std::path::PathBuf,
    recent: Vec<String>,
    ticking: bool,
}

impl Terminals {
    pub(super) fn new(pair_dir: std::path::PathBuf) -> Self {
        Self {
            pair_dir,
            ..Self::default()
        }
    }

    pub(super) fn viewed(&mut self, id: &str) {
        self.recent.retain(|v| v != id);
        self.recent.insert(0, id.to_owned());
        self.recent.truncate(100);
    }
}

#[derive(Default, Deserialize, Clone, Copy)]
#[serde(default)]
struct Access {
    screenshots: bool,
    control: bool,
}

impl Access {
    fn check(self, query: &Query) -> Result<(), &'static str> {
        match query {
            Query::Screenshot(_) if !self.screenshots => {
                Err("Enable screenshots in Browser access and choose a scope")
            }
            Query::Act(..) if !self.control => {
                Err("Enable control in Browser access and choose a scope")
            }
            Query::Act(_, Action::Insert { text, .. })
                if text.is_empty() || text.chars().count() > 16000 || text.contains('\0') =>
            {
                Err("Expected 1–16000 characters of plain text")
            }
            Query::Act(_, Action::Press { key, .. }) if !input::valid_key(key) => {
                Err("Unsupported key. Use editing/navigation keys, Shift+Tab, or Mod+A/B/I/U/Z.")
            }
            Query::Act(_, Action::Navigate { url } | Action::NewTab { url })
                if !valid_destination(url) =>
            {
                Err("Expected an HTTP(S) URL")
            }
            _ => Ok(()),
        }
    }
}

#[derive(Default, PartialEq)]
enum Scope {
    #[default]
    Off,
    Page(String, String), // fix both tab and URL at grant time
    Folder(Option<String>),
    Workspace,
}

pub(super) fn is_web(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

fn valid_destination(url: &str) -> bool {
    if !is_web(url)
        || url.contains('\\')
        || url.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return false;
    }
    let authority = url
        .split_once("://")
        .unwrap()
        .1
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    !authority.is_empty() && !authority.contains('@')
}

impl Scope {
    fn new_tab_folder(&self) -> Result<Option<String>, &'static str> {
        match self {
            Self::Workspace => Ok(None),
            Self::Folder(id) => Ok(id.clone()),
            _ => Err("Share a folder or all web tabs to open new tabs."),
        }
    }

    fn name(&self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Workspace => "workspace",
            Self::Folder(_) => "folder",
            Self::Page(..) => "page",
        }
    }

    fn allows(&self, tab: &Tab) -> bool {
        if !is_web(&tab.url) || tab.terminal_cwd.is_some() {
            return false;
        }
        match self {
            Self::Off => false,
            Self::Page(id, url) => id == &tab.id && url == &tab.url,
            Self::Folder(folder) => folder == &tab.folder_id,
            Self::Workspace => true,
        }
    }

    fn valid(&self, store: &WorkspaceStore, owner: &str) -> bool {
        match self {
            Self::Page(id, _) => store.tab(id).is_some_and(|t| self.allows(t)),
            Self::Folder(folder) => store.tab(owner).is_some_and(|t| t.folder_id == *folder),
            _ => true,
        }
    }
}

struct Pending {
    key: String,
    id: String,
    url: String,
    request: Request,
    stage: Stage,
}

enum Stage {
    Confirm(String),
    Ready,
    Loading,
    Renderer,
    NativeInput(i32),
    Screenshot(Receiver<Option<String>>, Registration),
}

enum Dispatch {
    Open(Option<String>, Pending),
    Wake(String),
    Input(Browser, Pending),
    Renderer(Browser, String, Option<String>),
    Navigate(Browser, Pending),
}

pub(super) struct Session {
    shell: Shell,
    pairing: Pairing,
    discovery: Option<Receiver<Result<HerdrTarget, &'static str>>>,
    target: Option<HerdrTarget>,
    pi_seen: bool,
    appearance: Option<Receiver<Value>>,
    scope: Scope,
    access: Access,
    last_command: Option<&'static str>,
    // Bind approvals to elements actually returned to this terminal, not agent-supplied labels.
    elements: HashMap<String, (String, String)>,
    pending: Option<Pending>,
    waiting: bool,
    next_refresh: Instant,
    status: Value,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Command {
    Open {
        cols: u16,
        rows: u16,
    },
    Resize {
        cols: u16,
        rows: u16,
    },
    Input {
        data: String,
    },
    Ack,
    Discover,
    Invite {
        #[serde(default)]
        herdr: bool,
    },
    Unpair,
    Share {
        scope: String,
        agent: Option<String>,
        page: Option<String>,
        url: Option<String>,
        #[serde(default)]
        access: Access,
    },
    Decide {
        key: String,
        allow: bool,
    },
}

fn emit(browser: &Browser, value: Value) {
    let Some(frame) = browser.main_frame() else {
        return;
    };
    if CefString::from(&frame.url()).to_string() != TERMINAL_URL {
        return;
    }
    let script = CefString::from(format!("window.terminalEvent?.({value})").as_str());
    frame.execute_java_script(Some(&script), Some(&CefString::from(TERMINAL_URL)), 0);
}

impl Session {
    fn refresh(&mut self, store: &WorkspaceStore, id: &str, last: Option<&str>) -> Option<Value> {
        let page = last.and_then(|id| store.tab(id)).filter(|t| is_web(&t.url));
        let tab = store.tab(id)?;
        let scope = self.scope.name();
        let label = match &self.scope {
            Scope::Off => "Off",
            Scope::Workspace => "All web tabs",
            Scope::Folder(Some(_)) => "This folder",
            Scope::Folder(None) => "Unfiled tabs",
            Scope::Page(page, _) => store.tab(page)?.display_title(),
        };
        let prompt = self.pending.as_ref().and_then(|p| match &p.stage {
            Stage::Confirm(description) => {
                Some(json!({"key":p.key,"description":description,"url":p.url}))
            }
            _ => None,
        });
        let status = json!({"scope":scope, "label":label, "cwd":tab.terminal_cwd, "skin":store.state.skin,
            "ready":self.shell.bridge_ready(), "command":self.last_command, "prompt":prompt,
            "piSeen":self.pi_seen,"paired":self.pairing.paired(),"invite":self.pairing.code(),"herdr":self.pairing.herdr(),
            "screenshots":self.access.screenshots,"control":self.access.control,
            "folder":tab.folder_id.is_some(), "page":page.map(|p| &p.id),
            "title":page.map(Tab::display_title), "url":page.map(|p| &p.url)});
        if status == self.status {
            return None;
        }
        self.status = status.clone();
        Some(status)
    }

    fn query(
        &mut self,
        store: &WorkspaceStore,
        recent: &[String],
        live: &HashMap<String, LiveTab>,
    ) -> Option<Dispatch> {
        if self.pending.is_some() {
            return self.poll(store, live);
        }
        let req = self.shell.request()?;
        if Instant::now() >= req.deadline {
            return None;
        }
        self.next_refresh = Instant::now();
        match &req.client {
            BridgeClient::Pair(pin, herdr) => {
                if self.scope == Scope::Off {
                    let _ = req
                        .reply
                        .send(json!({"error":"Turn on sharing before pairing Pi."}));
                    return None;
                }
                let _ = req.reply.send(self.pairing.redeem(pin, herdr.as_deref()));
                return None;
            }
            BridgeClient::Paired(token) if !self.pairing.authorize(token) => {
                let _ = req.reply.send(
                    json!({"error":"Pi link expired or removed. Pair again with /rowser pair."}),
                );
                return None;
            }
            BridgeClient::Paired(_) => self.pi_seen = true,
            BridgeClient::Shell => (),
        }
        self.last_command = Some(match req.query {
            Query::Status => "status",
            Query::Tabs => "tabs",
            Query::Recent => "recent",
            Query::Read(_) => "read",
            Query::Selection(_) => "selection",
            Query::Snapshot(_) => "snapshot",
            Query::Screenshot(_) => "screenshot",
            Query::Act(..) => "control",
        });
        if matches!(req.query, Query::Status) {
            let _ = req
                .reply
                .send(json!({"connected":true,"scope":self.scope.name(),"paired":matches!(req.client,BridgeClient::Paired(_)),
                "screenshots":self.access.screenshots,"control":self.access.control,
                "shared_tabs":store.state.tabs.iter().filter(|t|self.scope.allows(t)).count()}));
            return None;
        }
        if self.scope == Scope::Off {
            let _ = req.reply.send(
                json!({"error":"Sharing is off. Choose browser access in the terminal header."}),
            );
            return None;
        }
        if let Err(error) = self.access.check(&req.query) {
            let _ = req.reply.send(json!({"error":error}));
            return None;
        }
        // Creating a tab needs no existing web tab or implicit default target.
        if let Query::Act(_, Action::NewTab { url }) = &req.query {
            if let Err(reason) = self.scope.new_tab_folder() {
                let _ = req.reply.send(json!({"error":reason}));
                return None;
            }
            self.pending = Some(Pending {
                key: uuid::Uuid::new_v4().to_string(),
                id: String::new(),
                url: url.clone(),
                stage: Stage::Confirm("Open this URL in a new background tab".into()),
                request: req,
            });
            return None;
        }
        let viewed = || {
            recent
                .iter()
                .filter_map(|id| store.tab(id))
                .filter(|t| self.scope.allows(t))
        };
        let default = match &self.scope {
            Scope::Page(id, _) => Some(id.as_str()),
            _ => viewed().next().map(|t| t.id.as_str()),
        };
        let target = match &req.query {
            Query::Status => unreachable!(),
            Query::Tabs | Query::Recent => {
                let describe = |t: &Tab| json!({"id":t.id,"title":t.display_title(),"url":t.url,"loaded":live.get(&t.id).is_some_and(|l|l.browser.is_some()),"current":Some(t.id.as_str())==default});
                let tabs: Vec<_> = if matches!(req.query, Query::Recent) {
                    viewed().map(describe).collect()
                } else {
                    store
                        .state
                        .tabs
                        .iter()
                        .filter(|t| self.scope.allows(t))
                        .map(describe)
                        .collect()
                };
                let _ = req.reply.send(json!(tabs));
                return None;
            }
            Query::Read(id)
            | Query::Selection(id)
            | Query::Snapshot(id)
            | Query::Screenshot(id)
            | Query::Act(id, _) => id.as_deref().or(default),
        };
        let Some(tab) = target
            .and_then(|id| store.tab(id))
            .filter(|t| self.scope.allows(t))
        else {
            let _ = req
                .reply
                .send(json!({"error":"Tab not shared. Use rowser tabs to choose an ID."}));
            return None;
        };
        let element = match &req.query {
            Query::Act(
                _,
                Action::Click { target }
                | Action::Fill { target, .. }
                | Action::Insert { target, .. }
                | Action::Press { target, .. },
            ) => {
                let Some((_, label)) = self.elements.get(target).filter(|(id, _)| id == &tab.id)
                else {
                    let _=req.reply.send(json!({"error":"Unknown reference. Run rowser snapshot for this tab first."}));
                    return None;
                };
                format!("{label:?} ({target})")
            }
            _ => String::new(),
        };
        let stage = match &req.query {
            Query::Act(_, action) => match action {
                Action::NewTab { .. } => unreachable!(),
                Action::Insert { text, .. } => {
                    Stage::Confirm(format!("Insert {text:?} at {element}"))
                }
                Action::Press { key, .. } => Stage::Confirm(format!("Press {key} on {element}")),
                Action::Click { .. } => Stage::Confirm(format!("Click {element}")),
                Action::Fill { value, .. } => {
                    Stage::Confirm(format!("Fill {element} with {value:?}"))
                }
                Action::Navigate { url } => Stage::Confirm(format!("Navigate to {url}")),
                Action::Reload => Stage::Confirm("Reload page".into()),
                Action::Scroll { .. } => Stage::Ready,
            },
            _ => Stage::Ready,
        };
        let key = format!("terminal:page:{}", uuid::Uuid::new_v4());
        self.pending = Some(Pending {
            key,
            id: tab.id.clone(),
            url: tab.url.clone(),
            request: req,
            stage,
        });
        self.poll(store, live)
    }

    fn poll(
        &mut self,
        store: &WorkspaceStore,
        live: &HashMap<String, LiveTab>,
    ) -> Option<Dispatch> {
        Self::poll_pending(
            &mut self.pending,
            &self.scope,
            self.access,
            &self.pairing,
            store,
            live,
        )
    }

    // Keep the approval/loading state machine independent of the terminal PTY.
    fn poll_pending(
        pending: &mut Option<Pending>,
        scope: &Scope,
        access: Access,
        pairing: &Pairing,
        store: &WorkspaceStore,
        live: &HashMap<String, LiveTab>,
    ) -> Option<Dispatch> {
        let mut p = pending.take()?;
        let fail = |error: &str| {
            let _ = p.request.reply.send(json!({"error":error}));
            None
        };
        if matches!(&p.request.client, BridgeClient::Paired(token) if !pairing.authorize(token)) {
            return fail("Pi link expired. Run /rowser pair.");
        }
        if let Err(reason) = access.check(&p.request.query) {
            return fail(reason);
        }
        if Instant::now() + Duration::from_millis(250) >= p.request.deadline {
            return fail("Browser request timed out");
        }
        if matches!(p.request.query, Query::Act(_, Action::NewTab { .. })) {
            let Ok(folder) = scope.new_tab_folder() else {
                return fail("Sharing changed");
            };
            if matches!(p.stage, Stage::Ready) {
                return Some(Dispatch::Open(folder, p));
            }
            *pending = Some(p);
            return None;
        }
        let Some(tab) = store
            .tab(&p.id)
            .filter(|t| t.url == p.url && scope.allows(t))
        else {
            return fail("Tab changed or access revoked");
        };
        // Never load a page just to enumerate tabs, or before an action is approved.
        // Wait for the first navigation, but do not replay an action after a redirect.
        if matches!(p.stage, Stage::Confirm(_)) {
            *pending = Some(p);
            return None;
        }
        let live_tab = live.get(&p.id);
        if matches!(p.stage, Stage::Ready | Stage::Loading) {
            if live_tab.is_none() && !access.control {
                return fail("Tab asleep. Open it or enable control for automatic wake.");
            }
            if live_tab.is_none() && matches!(p.stage, Stage::Loading) {
                return fail("Tab closed or could not wake. Inspect again.");
            }
            if live_tab.is_none_or(|l| l.browser.is_none() || l.runtime.is_loading) {
                let wake = live_tab.is_none().then(|| Dispatch::Wake(p.id.clone()));
                p.stage = Stage::Loading;
                *pending = Some(p);
                return wake;
            }
        }
        let Some(browser) = live_tab.and_then(|l| l.browser.as_ref()) else {
            return fail("Tab closed or asleep. Inspect again.");
        };
        if !browser
            .main_frame()
            .is_some_and(|f| CefString::from(&f.url()).to_string() == p.url)
        {
            return fail("Page changed. Refresh the tab list.");
        }
        let mut dispatch = None;
        match &p.stage {
            Stage::Confirm(_) | Stage::Renderer => (),
            Stage::NativeInput(browser_id) => {
                if browser.identifier() != *browser_id || browser.is_loading() != 0 {
                    return fail("Page changed before input. Inspect again.");
                }
                return Some(Dispatch::Input(browser.clone(), p));
            }
            Stage::Screenshot(rx, _registration) => match rx.try_recv() {
                Ok(Some(data)) if data.len() < 30 * 1024 * 1024 => {
                    let _ = p
                        .request
                        .reply
                        .send(json!({"id":tab.id,"url":p.url,"png":data}));
                    return None;
                }
                Err(TryRecvError::Empty) => (),
                _ => return fail("Viewport unavailable or too large. Open the tab and retry."),
            },
            Stage::Ready | Stage::Loading => match &p.request.query {
                Query::Screenshot(_) => {
                    let (tx, rx) = std::sync::mpsc::channel();
                    let Some(reg) = assistant::capture_viewport(
                        browser,
                        Box::new(move |data| {
                            let _ = tx.send(data);
                        }),
                    ) else {
                        return fail("Could not start viewport capture");
                    };
                    p.stage = Stage::Screenshot(rx, reg);
                }
                Query::Act(_, Action::Navigate { .. } | Action::Reload) => {
                    return Some(Dispatch::Navigate(browser.clone(), p));
                }
                q => {
                    let payload = match q {
                        Query::Snapshot(_) => Some(
                            json!({"url":p.url,"action":{"kind":"snapshot"},"prefix":&uuid::Uuid::new_v4().simple().to_string()[..10]}),
                        ),
                        Query::Read(_) => Some(json!({"url":p.url,"action":{"kind":"read"}})),
                        Query::Selection(_) => {
                            Some(json!({"url":p.url,"action":{"kind":"selection"}}))
                        }
                        // Do not send key or text content to the renderer for the focus check.
                        Query::Act(
                            _,
                            Action::Insert { target, .. } | Action::Press { target, .. },
                        ) => Some(json!({
                            "url":p.url, "action":{"kind":"focus", "target":target,
                            "editable": matches!(q, Query::Act(_, Action::Insert {..}))}
                        })),
                        Query::Act(_, action) => Some(json!({"url":p.url,"action":action})),
                        _ => None,
                    };
                    p.stage = Stage::Renderer;
                    dispatch = Some(Dispatch::Renderer(
                        browser.clone(),
                        p.key.clone(),
                        payload.map(|v| v.to_string()),
                    ));
                }
            },
        }
        *pending = Some(p);
        dispatch
    }
}

impl BrowserController {
    pub fn stop_terminals(this: &Arc<Mutex<Self>>) {
        this.lock().unwrap().terminals.sessions.clear();
    }

    pub fn terminal_message(this: &Arc<Mutex<Self>>, id: &str, browser: &Browser, payload: &str) {
        let Ok(cmd) = serde_json::from_str::<Command>(payload) else {
            return;
        };
        let mut ctrl = this.lock().unwrap();
        let Some(tab) = ctrl.store.tab(id) else {
            return;
        };
        let Some(cwd) = tab.terminal_cwd.clone() else {
            return;
        };
        if !ctrl
            .live_tabs
            .get(id)
            .and_then(|l| l.browser.as_ref())
            .is_some_and(|b| b.identifier() == browser.identifier())
        {
            return;
        }
        let active = ctrl.visible_tab_id.as_deref() == Some(id);
        let folder = tab.folder_id.clone();
        let mut event = None;
        if let Command::Open { cols, rows } = cmd {
            if let Some(s) = ctrl.terminals.sessions.get_mut(id) {
                s.waiting = false;
                s.discovery = None;
                s.target = None;
                s.pi_seen = false;
                s.shell.resize(cols, rows);
                s.appearance = Some(appearance::load());
                s.scope = Scope::Off;
                s.pairing.cancel();
                s.access = Access::default();
                s.last_command = None;
                s.elements.clear();
                s.pending = None;
                s.status = Value::Null;
                s.next_refresh = Instant::now();
            } else {
                let launch_pi = ctrl.terminals.launch_pi.remove(id);
                let shell = match Shell::start(cwd.as_ref(), cols, rows, launch_pi) {
                    Ok(shell) => shell,
                    Err(error) => {
                        drop(ctrl);
                        emit(browser, json!({"exit":error}));
                        return;
                    }
                };
                let pairing = Pairing::restore(&ctrl.terminals.pair_dir, id, shell.endpoint());
                ctrl.terminals.sessions.insert(
                    id.into(),
                    Session {
                        shell,
                        pairing,
                        discovery: None,
                        target: None,
                        pi_seen: false,
                        appearance: Some(appearance::load()),
                        scope: Scope::Off,
                        access: Access::default(),
                        last_command: None,
                        elements: HashMap::new(),
                        pending: None,
                        waiting: false,
                        next_refresh: Instant::now(),
                        status: Value::Null,
                    },
                );
            }
            if !ctrl.terminals.ticking {
                ctrl.terminals.ticking = true;
                drop(ctrl);
                Self::terminal_tick(this);
            }
            return;
        }
        let BrowserController {
            store, terminals, ..
        } = &mut *ctrl;
        let Some(s) = terminals.sessions.get_mut(id) else {
            return;
        };
        match cmd {
            Command::Resize { cols, rows } => s.shell.resize(cols, rows),
            Command::Input { data } => {
                if !s.shell.enqueue(data.as_bytes()) {
                    event = Some(json!({"warning":"Input buffer full; paste rejected"}));
                }
            }
            Command::Ack => s.waiting = false,
            Command::Discover if active && !s.pairing.paired() => {
                s.target = None;
                s.discovery.get_or_insert_with(HerdrTarget::discover);
            }
            Command::Invite { herdr } if active && s.scope != Scope::Off => {
                s.target = None;
                s.pairing.invite(herdr);
                s.next_refresh = Instant::now();
            }
            Command::Unpair if active => {
                s.target = None;
                s.pi_seen = false;
                s.pending = None;
                s.elements.clear();
                if s.pairing.forget().is_err() {
                    event = Some(
                        json!({"warning":"Could not remove saved Pi link. Check data directory permissions."}),
                    );
                }
                s.next_refresh = Instant::now();
            }
            Command::Decide { key, allow } if active => {
                if let Some(p) = &mut s.pending
                    && p.key == key
                    && matches!(p.stage, Stage::Confirm(_))
                {
                    if allow {
                        p.stage = Stage::Ready;
                    } else {
                        let _ = p.request.reply.send(json!({"error":"Action declined"}));
                        s.pending = None;
                    }
                    s.next_refresh = Instant::now();
                }
            }
            Command::Share {
                scope,
                agent,
                page,
                url,
                access,
            } if active => {
                let requested = match scope.as_str() {
                    "page" => page
                        .as_deref()
                        .filter(|p| Some(*p) == terminals.recent.first().map(String::as_str))
                        .and_then(|p| store.tab(p))
                        .filter(|p| is_web(&p.url) && Some(&p.url) == url.as_ref())
                        .map(|p| Scope::Page(p.id.clone(), p.url.clone()))
                        .unwrap_or_default(),
                    "folder" => Scope::Folder(folder),
                    "workspace" => Scope::Workspace,
                    _ => Scope::Off,
                };
                let target = s.target.take();
                s.discovery = None;
                if let Some(choice) = agent {
                    // A failed connection must not turn on even shell-only sharing.
                    let result = if requested == Scope::Off || s.pairing.code().is_some() {
                        Err("Sharing options changed. Open Connect agents again.")
                    } else {
                        target
                            .ok_or("Open Connect agents again to check the workspace.")
                            .and_then(|t| t.connect(&choice, &mut s.pairing))
                    };
                    if let Err(reason) = result {
                        drop(ctrl);
                        emit(browser, json!({"agentError": reason}));
                        return;
                    }
                }
                s.pending = None;
                s.scope = requested;
                s.pi_seen = false;
                s.pairing.cancel();
                s.access = if s.scope == Scope::Off {
                    let pause = scope == "pause" && s.pairing.herdr().is_some();
                    if !pause && s.pairing.forget().is_err() {
                        event = Some(
                            json!({"warning":"Could not remove saved Pi link. Check data directory permissions."}),
                        );
                    }
                    Access::default()
                } else {
                    access
                };
                s.last_command = None;
                s.elements.clear();
                s.status = Value::Null;
                s.next_refresh = Instant::now();
            }
            _ => (),
        }
        drop(ctrl);
        if let Some(event) = event {
            emit(browser, event);
        }
    }

    pub fn terminal_context(this: &Arc<Mutex<Self>>, id: &str, url: &str, key: &str, raw: &str) {
        let mut ctrl = this.lock().unwrap();
        let BrowserController {
            store,
            terminals,
            live_tabs,
            ..
        } = &mut *ctrl;
        for (owner, session) in &mut terminals.sessions {
            if !session.pending.as_ref().is_some_and(|p| p.key == key) {
                continue;
            }
            let p = session.pending.take().unwrap();
            let Some(tab) = store.tab(id) else { return };
            // A navigation, folder move, or revocation during capture must not leak a result.
            if id != p.id
                || url != p.url
                || url != tab.url
                || (matches!(&p.request.client,BridgeClient::Paired(token) if !session.pairing.authorize(token)))
                || !session.scope.valid(store, owner)
                || !session.scope.allows(tab)
            {
                return;
            }
            let Ok(data) = serde_json::from_str::<Value>(raw) else {
                return;
            };
            if data["url"] != url || !matches!(p.stage, Stage::Renderer) {
                return;
            }
            if matches!(
                p.request.query,
                Query::Act(_, Action::Insert { .. } | Action::Press { .. })
            ) {
                if data["focused"] == true
                    && data.get("error").is_none()
                    && let Some(browser) = live_tabs.get(id).and_then(|l| l.browser.as_ref())
                {
                    session.pending = Some(Pending {
                        stage: Stage::NativeInput(browser.identifier()),
                        ..p
                    });
                } else {
                    let _ = p.request.reply.send(json!({"error":"Could not focus the requested control. Take a fresh snapshot."}));
                }
                return;
            }
            if matches!(p.request.query, Query::Snapshot(_) | Query::Act(..)) {
                if matches!(p.request.query, Query::Snapshot(_)) {
                    session.elements.retain(|_, (tab, _)| {
                        tab != id && store.tab(tab).is_some_and(|t| session.scope.allows(t))
                    });
                    if let Some(elements) = data["elements"].as_array() {
                        for el in elements.iter().take(120) {
                            if let (Some(reference), Some(label)) =
                                (el["ref"].as_str(), el["label"].as_str())
                            {
                                session.elements.insert(
                                    reference.into(),
                                    (
                                        id.into(),
                                        match el["frame"].as_str() {
                                            Some(frame) => format!("{label} in frame {frame}"),
                                            None => label.into(),
                                        },
                                    ),
                                );
                            }
                        }
                    }
                }
                let mut result = data;
                result["id"] = json!(id);
                let _ = p.request.reply.send(result);
                return;
            }
            if !data["selection"].is_string() {
                return;
            }
            let mut result = json!({"id":id,"title":tab.display_title(),"url":url,"selection":data["selection"]});
            if matches!(p.request.query, Query::Read(_)) {
                result["text"] = data["text"].clone();
            }
            let _ = p.request.reply.send(result);
            return;
        }
    }

    fn terminal_tick(this: &Arc<Mutex<Self>>) {
        let mut events = vec![];
        let mut captures = vec![];
        let mut ctrl = this.lock().unwrap();
        let BrowserController {
            store,
            terminals,
            live_tabs,
            ..
        } = &mut *ctrl;
        let mut dirty = false;
        let now = Instant::now();
        let mut buf = Vec::new();
        terminals.sessions.retain(|id, session| {
            let Some(browser) = live_tabs.get(id).and_then(|l| l.browser.as_ref()) else {
                return false;
            };
            if let Some(rx) = session.discovery.take() {
                match rx.try_recv() {
                    Ok(Ok(target)) => {
                        events.push((browser.clone(), json!({"agentTarget":target.description()})));
                        session.target = Some(target);
                    }
                    Ok(Err(reason)) => events.push((browser.clone(), json!({"agentError":reason}))),
                    Err(TryRecvError::Empty) => session.discovery = Some(rx),
                    Err(TryRecvError::Disconnected) => events.push((
                        browser.clone(),
                        json!({"agentError":"Could not check Herdr. Try again."}),
                    )),
                }
            }
            if let Some(rx) = session.appearance.take() {
                match rx.try_recv() {
                    Ok(options) => events.push((browser.clone(), json!({"appearance": options}))),
                    Err(TryRecvError::Empty) => session.appearance = Some(rx),
                    Err(TryRecvError::Disconnected) => (),
                }
            }
            if !session.scope.valid(store, id) {
                session.scope = Scope::Off;
                session.pairing.cancel();
                session.access = Access::default();
                session.elements.clear();
                session.pending = None;
                session.next_refresh = now;
            }
            if now >= session.next_refresh {
                session.next_refresh = now + Duration::from_secs(1);
                if let Some(cwd) = session
                    .shell
                    .cwd()
                    .and_then(|p| p.into_os_string().into_string().ok())
                    && let Some(tab) = store.state.tabs.iter_mut().find(|t| t.id == *id)
                    && tab.terminal_cwd.as_ref() != Some(&cwd)
                {
                    tab.terminal_cwd = Some(cwd);
                    dirty = true;
                }
                if let Some(status) =
                    session.refresh(store, id, terminals.recent.first().map(String::as_str))
                {
                    events.push((browser.clone(), status));
                }
            }
            if let Some(capture) = session.query(store, &terminals.recent, live_tabs) {
                captures.push(capture);
            }
            // One in-flight buffer until xterm finishes parsing; large jobs backpressure through the PTY.
            match session.shell.pump((!session.waiting).then_some(&mut buf)) {
                Ok(()) if !session.waiting && !buf.is_empty() => {
                    session.waiting = true;
                    events.push((
                        browser.clone(),
                        json!({"output":BASE64_STANDARD.encode(&buf)}),
                    ));
                }
                Ok(()) => (),
                Err(_) => {
                    events.push((browser.clone(), json!({"exit":"Shell exited"})));
                    return false;
                }
            }
            true
        });
        let again = !terminals.sessions.is_empty();
        terminals.ticking = again;
        if dirty {
            ctrl.schedule_persist_locked();
        }
        drop(ctrl);
        for (browser, event) in events {
            emit(&browser, event);
        }
        for capture in captures {
            match capture {
                Dispatch::Open(folder, p) => {
                    let tab = {
                        let mut ctrl = this.lock().unwrap();
                        let tab = ctrl.store.create_tab(Some(p.url), folder, false);
                        ctrl.schedule_persist_locked();
                        tab
                    };
                    Self::spawn_background_tab_on_ui(this, &tab.id);
                    Self::sync_ui_on_ui(this, false);
                    let _ = p
                        .request
                        .reply
                        .send(json!({"id":tab.id,"url":tab.url,"requested":true}));
                }
                Dispatch::Wake(id) => {
                    Self::spawn_background_tab_on_ui(this, &id);
                    Self::sync_ui_on_ui(this, false);
                }
                Dispatch::Input(browser, p) => {
                    let Query::Act(_, action) = &p.request.query else {
                        continue;
                    };
                    let response = if input::dispatch(&browser, action).is_some() {
                        json!({"id":p.id,"url":p.url,"requested":true})
                    } else {
                        json!({"error":"Input dispatch failed. Inspect before retrying."})
                    };
                    let _ = p.request.reply.send(response);
                }
                Dispatch::Renderer(browser, key, payload) => send_renderer_request(
                    &browser,
                    MSG_ASSISTANT_EXTRACT_CONTEXT,
                    Some(&key),
                    payload.as_deref(),
                ),
                Dispatch::Navigate(browser, p) => {
                    let Some(frame) = browser.main_frame() else {
                        continue;
                    };
                    if CefString::from(&frame.url()).to_string() != p.url {
                        continue;
                    }
                    match p.request.query {
                        Query::Act(_, Action::Navigate { url }) => {
                            frame.load_url(Some(&CefString::from(url.as_str())))
                        }
                        Query::Act(_, Action::Reload) => browser.reload(),
                        _ => continue,
                    }
                    let _ = p.request.reply.send(json!({"id":p.id,"requested":true}));
                }
            }
        }
        if again {
            let mut task = TerminalTick::new(this.clone());
            post_delayed_task(ThreadId::UI, Some(&mut task), 16);
        }
    }
}

wrap_task! {
    struct TerminalTick { controller: Arc<Mutex<BrowserController>>, }
    impl Task { fn execute(&self) { BrowserController::terminal_tick(&self.controller); } }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_and_viewport_are_distinct_opt_ins() {
        let shot = Query::Screenshot(None);
        let click = Query::Act(
            None,
            Action::Click {
                target: "@test".into(),
            },
        );
        let access = Access::default();
        assert!(access.check(&Query::Snapshot(None)).is_ok());
        assert!(access.check(&shot).is_err() && access.check(&click).is_err());
        let control = Access {
            control: true,
            ..access
        };
        assert!(control.check(&click).is_ok() && control.check(&shot).is_err());
        assert!(
            control
                .check(&Query::Act(
                    None,
                    Action::Navigate {
                        url: "file:///tmp/page".into()
                    }
                ))
                .is_err()
        );
        let visual = Access {
            screenshots: true,
            ..access
        };
        assert!(visual.check(&shot).is_ok() && visual.check(&click).is_err());
    }

    #[test]
    fn opening_tabs_and_typing_are_scoped_control_actions() {
        let control = Access {
            control: true,
            ..Default::default()
        };
        let open = |url: &str| Query::Act(None, Action::NewTab { url: url.into() });
        assert!(Scope::Off.new_tab_folder().is_err());
        assert!(
            Scope::Page("tab".into(), "https://example.com".into())
                .new_tab_folder()
                .is_err()
        );
        assert_eq!(
            Scope::Folder(Some("work".into())).new_tab_folder(),
            Ok(Some("work".into()))
        );
        assert_eq!(Scope::Workspace.new_tab_folder(), Ok(None));
        for url in [
            "file:///tmp",
            "rowser://terminal/",
            "javascript:alert(1)",
            "https://",
            "http://a b",
            "https://a@b",
        ] {
            assert!(control.check(&open(url)).is_err());
        }
        for q in [
            open("https://docs.new/"),
            Query::Act(
                None,
                Action::Press {
                    target: "r".into(),
                    key: "Mod+B".into(),
                },
            ),
            Query::Act(
                None,
                Action::Insert {
                    target: "r".into(),
                    text: "Hello".into(),
                },
            ),
        ] {
            assert!(Access::default().check(&q).is_err());
            assert!(control.check(&q).is_ok());
        }
        assert!(
            control
                .check(&Query::Act(
                    None,
                    Action::Insert {
                        target: "r".into(),
                        text: "a".repeat(16001)
                    }
                ))
                .is_err()
        );
    }

    #[test]
    fn background_loads_wait_for_permissions_and_do_not_repeat() {
        let temp = tempfile::tempdir().unwrap();
        let pairing = Pairing::restore(temp.path(), "shell", "local");
        let mut store = WorkspaceStore::new_default();
        let web = store.create_tab(Some("https://example.com/".into()), None, false);
        let live = HashMap::new();
        let request = |query, stage| {
            let (reply, rx) = std::sync::mpsc::channel();
            (
                Some(Pending {
                    key: "test".into(),
                    id: web.id.clone(),
                    url: web.url.clone(),
                    stage,
                    request: Request {
                        client: BridgeClient::Shell,
                        query,
                        deadline: Instant::now() + Duration::from_secs(5),
                        reply,
                    },
                }),
                rx,
            )
        };
        let poll = |p: &mut Option<Pending>, scope: &Scope, control| {
            Session::poll_pending(
                p,
                scope,
                Access {
                    control,
                    screenshots: false,
                },
                &pairing,
                &store,
                &live,
            )
        };
        let (mut p, rx) = request(Query::Read(None), Stage::Ready);
        assert!(poll(&mut p, &Scope::Workspace, false).is_none());
        assert!(
            rx.try_recv().unwrap()["error"]
                .as_str()
                .unwrap()
                .contains("asleep")
        );
        let (mut p, _) = request(Query::Snapshot(None), Stage::Ready);
        assert!(
            matches!(poll(&mut p,&Scope::Workspace,true),Some(Dispatch::Wake(id)) if id==web.id)
        );
        assert!(poll(&mut p, &Scope::Workspace, true).is_none());
        assert!(p.is_none());
        let (mut p, _) = request(
            Query::Act(
                None,
                Action::NewTab {
                    url: web.url.clone(),
                },
            ),
            Stage::Confirm("Open".into()),
        );
        assert!(poll(&mut p, &Scope::Workspace, true).is_none());
        p.as_mut().unwrap().stage = Stage::Ready;
        assert!(matches!(
            poll(&mut p, &Scope::Workspace, true),
            Some(Dispatch::Open(None, _))
        ));
        assert!(p.is_none());
        let (mut p, _) = request(Query::Read(None), Stage::Ready);
        assert!(poll(&mut p, &Scope::Off, true).is_none());
        assert!(p.is_none());
    }

    #[test]
    fn recent_tabs_are_unique_and_newest_first() {
        let mut tabs = Terminals::default();
        for id in ["a", "b", "c", "b"] {
            tabs.viewed(id);
        }
        assert_eq!(tabs.recent, ["b", "c", "a"]);
    }

    #[test]
    fn sharing_is_opt_in_web_only_and_rechecks_membership() {
        let mut store = WorkspaceStore::new_default();
        let folder = store.state.folders[0].id.clone();
        let shell = store.create_terminal(Some(folder.clone()), "/tmp".into());
        let web = store.create_tab(
            Some("https://example.com/".into()),
            Some(folder.clone()),
            false,
        );
        let local = store.create_tab(Some("file:///tmp/example".into()), None, false);
        let page = Scope::Page(web.id.clone(), web.url.clone());
        let group = Scope::Folder(Some(folder));
        assert!(!Scope::default().allows(&web));
        assert!(!Scope::Workspace.allows(store.tab(&shell).unwrap()));
        assert!(!Scope::Workspace.allows(&local));
        assert!(group.allows(&web) && page.allows(&web));
        store.move_tab(&web.id, None, None);
        assert!(!group.allows(store.tab(&web.id).unwrap()));
        assert!(Scope::Workspace.allows(store.tab(&web.id).unwrap()));
        store.update_tab_url(&web.id, "https://example.com/other".into());
        assert!(!page.valid(&store, &shell));
        store.move_tab(&shell, None, None);
        assert!(!group.valid(&store, &shell));
    }
}

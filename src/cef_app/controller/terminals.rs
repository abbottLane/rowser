//! UI-thread adapter. The terminal renderer can address only its own native session.
use super::*;
use crate::model::{TERMINAL_URL, Tab};
use crate::terminal::{Query, Request, Shell, appearance};
use base64::prelude::*;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Terminals {
    pub(super) sessions: HashMap<String, Session>,
    pub(super) last_web: Option<String>,
    ticking: bool,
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

impl Scope {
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
}

pub(super) struct Session {
    shell: Shell,
    appearance: Option<Receiver<Value>>,
    scope: Scope,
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
    Share {
        scope: String,
        page: Option<String>,
        url: Option<String>,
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
        let (scope, label) = match &self.scope {
            Scope::Off => ("off", "Off"),
            Scope::Workspace => ("workspace", "All web tabs"),
            Scope::Folder(_) => (
                "folder",
                if tab.folder_id.is_some() {
                    "This folder"
                } else {
                    "Unfiled tabs"
                },
            ),
            Scope::Page(page, _) => ("page", store.tab(page)?.display_title()),
        };
        let status = json!({"scope":scope, "label":label, "cwd":tab.terminal_cwd,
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
        last: Option<&str>,
        live: &HashMap<String, LiveTab>,
    ) -> Option<(Browser, String)> {
        let req = self.shell.request()?;
        if self.scope == Scope::Off {
            let _ = req.reply.send(
                json!({"error":"Sharing is off. Choose browser access in the terminal header."}),
            );
            return None;
        }
        let default = match &self.scope {
            Scope::Page(id, _) => Some(id.as_str()),
            _ => last,
        };
        let target = match &req.query {
            Query::Tabs => {
                let tabs: Vec<_> = store.state.tabs.iter().filter(|t| self.scope.allows(t)).map(|t| {
                    json!({"id":t.id,"title":t.display_title(),"url":t.url,"loaded":live.contains_key(&t.id),"current":Some(t.id.as_str())==default})
                }).collect();
                let _ = req.reply.send(json!(tabs));
                return None;
            }
            Query::Read(id) | Query::Selection(id) => id.as_deref().or(default),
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
        let Some(browser) = live.get(&tab.id).and_then(|l| l.browser.clone()) else {
            let _ = req
                .reply
                .send(json!({"error":"Tab asleep. Open it first."}));
            return None;
        };
        let kind = if matches!(req.query, Query::Selection(_)) {
            "selection"
        } else {
            "read"
        };
        let key = format!("terminal:{kind}:{}", uuid::Uuid::new_v4());
        self.pending = Some(Pending {
            key: key.clone(),
            id: tab.id.clone(),
            url: tab.url.clone(),
            request: req,
        });
        Some((browser, key))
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
                s.shell.resize(cols, rows);
                s.appearance = Some(appearance::load());
                s.scope = Scope::Off;
                s.pending = None;
                s.status = Value::Null;
                s.next_refresh = Instant::now();
            } else {
                let shell = match Shell::start(cwd.as_ref(), cols, rows) {
                    Ok(shell) => shell,
                    Err(error) => {
                        drop(ctrl);
                        emit(browser, json!({"exit":error}));
                        return;
                    }
                };
                ctrl.terminals.sessions.insert(
                    id.into(),
                    Session {
                        shell,
                        appearance: Some(appearance::load()),
                        scope: Scope::Off,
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
            Command::Share { scope, page, url } if active => {
                s.pending = None;
                s.scope = match scope.as_str() {
                    "page" => page
                        .as_deref()
                        .filter(|p| Some(*p) == terminals.last_web.as_deref())
                        .and_then(|p| store.tab(p))
                        .filter(|p| is_web(&p.url) && Some(&p.url) == url.as_ref())
                        .map(|p| Scope::Page(p.id.clone(), p.url.clone()))
                        .unwrap_or_default(),
                    "folder" => Scope::Folder(folder),
                    "workspace" => Scope::Workspace,
                    _ => Scope::Off,
                };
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
            store, terminals, ..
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
                || !session.scope.valid(store, owner)
                || !session.scope.allows(tab)
            {
                return;
            }
            let Ok(data) = serde_json::from_str::<Value>(raw) else {
                return;
            };
            if data["url"] != url || !data["selection"].is_string() {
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
        let mut buf = [0; 32768];
        terminals.sessions.retain(|id, session| {
            let Some(browser) = live_tabs.get(id).and_then(|l| l.browser.as_ref()) else {
                return false;
            };
            if let Some(rx) = session.appearance.take() {
                match rx.try_recv() {
                    Ok(options) => events.push((browser.clone(), json!({"appearance": options}))),
                    Err(TryRecvError::Empty) => session.appearance = Some(rx),
                    Err(TryRecvError::Disconnected) => (),
                }
            }
            if !session.scope.valid(store, id) {
                session.scope = Scope::Off;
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
                if let Some(status) = session.refresh(store, id, terminals.last_web.as_deref()) {
                    events.push((browser.clone(), status));
                }
            }
            if let Some(capture) = session.query(store, terminals.last_web.as_deref(), live_tabs) {
                captures.push(capture);
            }
            // One in-flight buffer until xterm finishes parsing; large jobs backpressure through the PTY.
            match session
                .shell
                .pump(if session.waiting { &mut [] } else { &mut buf })
            {
                Ok(0) => (),
                Ok(n) => {
                    session.waiting = true;
                    events.push((
                        browser.clone(),
                        json!({"output":BASE64_STANDARD.encode(&buf[..n])}),
                    ));
                }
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
        for (browser, key) in captures {
            send_renderer_signal(&browser, MSG_ASSISTANT_EXTRACT_CONTEXT, Some(&key));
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

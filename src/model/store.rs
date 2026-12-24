//! In-memory workspace state mutations, ordering invariants, and URL normalization.

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{Ipv4Addr, Ipv6Addr};

use uuid::Uuid;

use super::{
    DEFAULT_FOLDER_COLOR, DEFAULT_PIP_CORNER, DEFAULT_PIP_SIZE, DEFAULT_SEARCH_ENGINE_TEMPLATE,
    DEFAULT_SIDEBAR_WIDTH, DEFAULT_SKIN, DOWNLOADS_URL, Folder, GITHUB_TAB_ID, GITHUB_URL,
    MAX_SIDEBAR_WIDTH, MIN_SIDEBAR_WIDTH, NEWTAB_URL, PipState, SCHEMA_VERSION, SETTINGS_URL,
    SUPPORTED_PIP_CORNERS, SUPPORTED_PIP_SIZES, SUPPORTED_SKINS, Tab, TabRuntimeInfo,
    WorkspaceLayout, WorkspaceSnapshot, WorkspaceState,
};

/// Maximum number of recently closed tabs retained for reopen (`Ctrl+Shift+T`).
const MAX_CLOSED_TABS: usize = 30;

/// Outcome of closing a tab via [`WorkspaceStore::close_tab`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloseTabResult {
    /// The tab that was removed, or `None` if `tab_id` did not exist.
    pub closed_tab: Option<Tab>,
    /// The active tab ID after the close operation completes.
    pub new_active_tab_id: Option<String>,
    /// Populated when closing the last remaining tab spawned a fallback `rowser://newtab` tab.
    pub created_fallback_tab: Option<Tab>,
}

/// Authoritative in-memory store for Rowser's workspace state and closed-tab history.
#[derive(Debug, Clone)]
pub struct WorkspaceStore {
    pub state: WorkspaceState,
    closed_tabs: Vec<Tab>,
}

impl WorkspaceStore {
    /// Creates a welcoming starter workspace with two starter folders (`Work` and `Personal`)
    /// and a single active `rowser://newtab` tab in unfiled.
    pub fn new_default() -> Self {
        let mut store = Self {
            state: WorkspaceState {
                schema_version: SCHEMA_VERSION,
                folders: Vec::new(),
                tabs: Vec::new(),
                active_tab_id: None,
                sidebar_collapsed: false,
                sidebar_width: DEFAULT_SIDEBAR_WIDTH,
                search_engine_template: DEFAULT_SEARCH_ENGINE_TEMPLATE.to_string(),
                skin: DEFAULT_SKIN.to_string(),
                auto_pip: true,
                pip_corner: DEFAULT_PIP_CORNER.to_string(),
                pip_size: DEFAULT_PIP_SIZE.to_string(),
                ..WorkspaceState::default()
            },
            closed_tabs: Vec::new(),
        };

        store.create_folder("Work".to_string(), Some("#00f0ff".to_string()), None);
        store.create_folder("Personal".to_string(), Some("#ff2a85".to_string()), None);
        store.create_tab(Some(NEWTAB_URL.to_string()), None, true);

        store
    }

    /// Constructs a store from deserialized state, repairing any structural invariants:
    /// - Removes duplicate IDs
    /// - Clears dangling `parent_id` references and breaks any folder cycles
    /// - Clears dangling `folder_id` references on tabs
    /// - Ensures at least one tab exists (creating `rowser://newtab` if empty)
    /// - Ensures `active_tab_id` points to a valid tab
    /// - Clamps `sidebar_width` into `MIN_SIDEBAR_WIDTH..=MAX_SIDEBAR_WIDTH`
    /// - Normalizes `order` fields across all folder sibling groups and tab containers
    pub fn from_state(mut state: WorkspaceState) -> Self {
        state.schema_version = SCHEMA_VERSION;
        state.sidebar_width = state
            .sidebar_width
            .clamp(MIN_SIDEBAR_WIDTH, MAX_SIDEBAR_WIDTH);

        if state.search_engine_template.trim().is_empty() {
            state.search_engine_template = DEFAULT_SEARCH_ENGINE_TEMPLATE.to_string();
        }
        if !SUPPORTED_SKINS.contains(&state.skin.as_str()) {
            state.skin = DEFAULT_SKIN.to_string();
        }
        if !SUPPORTED_PIP_CORNERS.contains(&state.pip_corner.as_str()) {
            state.pip_corner = DEFAULT_PIP_CORNER.to_string();
        }
        if !SUPPORTED_PIP_SIZES.contains(&state.pip_size.as_str()) {
            state.pip_size = DEFAULT_PIP_SIZE.to_string();
        }

        // Deduplicate folders by ID (keeping the first occurrence) and normalize fields.
        let mut seen_folders = HashSet::new();
        state.folders.retain_mut(|folder| {
            if folder.id.trim().is_empty() || !seen_folders.insert(folder.id.clone()) {
                return false;
            }
            if folder.name.trim().is_empty() {
                folder.name = "New Folder".to_string();
            }
            if folder.color.trim().is_empty() {
                folder.color = DEFAULT_FOLDER_COLOR.to_string();
            }
            true
        });

        // Clear dangling or self-referential parent_ids.
        let folder_ids: HashSet<String> = state.folders.iter().map(|f| f.id.clone()).collect();
        for folder in &mut state.folders {
            if let Some(ref pid) = folder.parent_id
                && (pid == &folder.id || !folder_ids.contains(pid))
            {
                folder.parent_id = None;
            }
        }

        // Break any cycles in folder parent chains.
        let mut parent_map: HashMap<String, Option<String>> = state
            .folders
            .iter()
            .map(|f| (f.id.clone(), f.parent_id.clone()))
            .collect();

        let all_folder_ids: Vec<String> = state.folders.iter().map(|f| f.id.clone()).collect();
        for start_id in all_folder_ids {
            let mut visited = HashSet::new();
            let mut curr = start_id;
            loop {
                visited.insert(curr.clone());
                let next_parent = parent_map.get(&curr).and_then(|p| p.as_ref()).cloned();
                match next_parent {
                    None => break,
                    Some(next) => {
                        if visited.contains(&next) {
                            parent_map.insert(curr.clone(), None);
                            if let Some(f) = state.folders.iter_mut().find(|f| f.id == curr) {
                                f.parent_id = None;
                            }
                            break;
                        }
                        curr = next;
                    }
                }
            }
        }

        // Deduplicate tabs by ID, clear dangling folder_ids, and repair empty url/title.
        let mut seen_tabs = HashSet::new();
        state.tabs.retain_mut(|tab| {
            if tab.id.trim().is_empty() || !seen_tabs.insert(tab.id.clone()) {
                return false;
            }
            if let Some(ref fid) = tab.folder_id
                && !folder_ids.contains(fid)
            {
                tab.folder_id = None;
            }
            if tab.url != super::TERMINAL_URL || tab.id == GITHUB_TAB_ID {
                tab.terminal_cwd = None;
            }
            if tab.url.trim().is_empty() {
                tab.url = NEWTAB_URL.to_string();
            }
            if tab.title.trim().is_empty() {
                tab.title = default_title_for_url(&tab.url);
            }
            if tab.is_permanent() {
                tab.permanent = true;
                tab.pinned = true;
                tab.folder_id = None;
                if tab.id == GITHUB_TAB_ID {
                    tab.url = GITHUB_URL.to_string();
                    tab.title = "GitHub PRs".to_string();
                }
            }
            true
        });

        let mut store = Self {
            state,
            closed_tabs: Vec::new(),
        };

        store.normalize_all_folder_orders();
        store.normalize_all_tab_orders();

        if store.state.tabs.is_empty() {
            store.create_tab(Some(NEWTAB_URL.to_string()), None, true);
        } else {
            let active_valid = store
                .state
                .active_tab_id
                .as_deref()
                .is_some_and(|id| store.tab(id).is_some());
            if !active_valid {
                store.state.active_tab_id = store
                    .display_order_tab_ids()
                    .into_iter()
                    .next()
                    .or_else(|| store.state.tabs.first().map(|t| t.id.clone()));
            }
        }

        store
    }

    /// Ensures the built-in permanent GitHub Pull Requests tab exists as a pinned,
    /// non-closable tab at the top of the sidebar without changing the active tab.
    pub fn ensure_permanent_github_tab(&mut self) -> String {
        if let Some(tab) = self
            .state
            .tabs
            .iter_mut()
            .find(|t| t.id == GITHUB_TAB_ID || t.url.eq_ignore_ascii_case(GITHUB_URL))
        {
            tab.id = GITHUB_TAB_ID.to_string();
            tab.url = GITHUB_URL.to_string();
            tab.title = "GitHub PRs".to_string();
            tab.pinned = true;
            tab.permanent = true;
            tab.folder_id = None;
            tab.custom_title = None;
            tab.order = 0;
            self.normalize_tab_container_orders(&None);
            return GITHUB_TAB_ID.to_string();
        }

        // Shift existing unfiled tab orders so the permanent GitHub tab sits first.
        for t in &mut self.state.tabs {
            if t.folder_id.is_none() {
                t.order = t.order.saturating_add(1);
            }
        }

        self.state.tabs.insert(
            0,
            Tab {
                id: GITHUB_TAB_ID.to_string(),
                title: "GitHub PRs".to_string(),
                url: GITHUB_URL.to_string(),
                favicon_url: None,
                folder_id: None,
                pinned: true,
                order: 0,
                custom_title: None,
                permanent: true,
                terminal_cwd: None,
                note: None,
            },
        );
        self.normalize_tab_container_orders(&None);
        GITHUB_TAB_ID.to_string()
    }

    /// Pin one dedicated terminal without opening a PTY or changing the active tab.
    /// On upgrade reuse a plain, unfiled shell so its tab-bound Herdr link survives.
    /// Also recovers a permanent terminal tab whose `terminal_cwd` was stripped by an
    /// older build, while never turning an ordinary navigation to the internal URL
    /// into a shell.
    pub fn ensure_permanent_terminal_tab(&mut self) -> String {
        let existing = self
            .state
            .tabs
            .iter()
            .filter(|t| {
                t.id != GITHUB_TAB_ID
                    && t.url == super::TERMINAL_URL
                    && (t.permanent
                        || (t.terminal_cwd.is_some()
                            && t.folder_id.is_none()
                            && t.custom_title.is_none()))
            })
            .min_by_key(|t| {
                (
                    !t.permanent,
                    t.terminal_cwd.is_none(),
                    Some(&t.id) != self.state.active_tab_id.as_ref(),
                    t.order,
                )
            });
        let id = match existing {
            Some(t) => t.id.clone(),
            None => {
                self.create_tab(Some(super::TERMINAL_URL.into()), None, false)
                    .id
            }
        };
        let tab = self.state.tabs.iter_mut().find(|t| t.id == id).unwrap();
        tab.title = "Terminal".into();
        tab.custom_title = None;
        tab.folder_id = None;
        tab.permanent = true;
        tab.pinned = true;
        tab.terminal_cwd
            .get_or_insert_with(|| std::env::var("HOME").unwrap_or_else(|_| "/".into()));

        // Clean up any duplicate permanent terminal tabs (e.g. a broken zombie without
        // `terminal_cwd` left behind before recovery existed).
        let mut removed_any = false;
        let mut removed_active = false;
        self.state.tabs.retain_mut(|t| {
            if t.id == id || t.id == GITHUB_TAB_ID || !t.permanent || t.url != super::TERMINAL_URL {
                return true;
            }
            if t.terminal_cwd.is_none() {
                removed_any = true;
                if self.state.active_tab_id.as_deref() == Some(t.id.as_str()) {
                    removed_active = true;
                }
                return false;
            }
            t.permanent = false;
            true
        });
        if removed_active {
            self.state.active_tab_id = Some(id.clone());
        }
        if removed_any {
            self.normalize_tab_container_orders(&None);
        }
        id
    }

    /// Creates a new tab at the end of `folder_id` (or unfiled if `folder_id` is `None` or invalid).
    pub fn create_tab(
        &mut self,
        url: Option<String>,
        folder_id: Option<String>,
        activate: bool,
    ) -> Tab {
        let valid_folder_id = folder_id.filter(|fid| self.folder_exists(fid));
        let resolved_url = match url {
            Some(raw) if !raw.trim().is_empty() => {
                normalize_url_input(&raw, &self.state.search_engine_template)
            }
            _ => NEWTAB_URL.to_string(),
        };
        let title = default_title_for_url(&resolved_url);
        let id = self.generate_tab_id();
        let next_order = self
            .state
            .tabs
            .iter()
            .filter(|t| t.folder_id == valid_folder_id)
            .map(|t| t.order)
            .max()
            .map(|m| m + 1)
            .unwrap_or(0);

        let tab = Tab {
            id: id.clone(),
            title,
            url: resolved_url,
            favicon_url: None,
            folder_id: valid_folder_id.clone(),
            pinned: false,
            order: next_order,
            custom_title: None,
            permanent: false,
            terminal_cwd: None,
            note: None,
        };
        self.state.tabs.push(tab);
        self.normalize_tab_container_orders(&valid_folder_id);

        if activate || self.state.active_tab_id.is_none() {
            self.state.active_tab_id = Some(id.clone());
        }

        self.tab(&id).cloned().expect("newly created tab must exist")
    }

    pub fn create_terminal(&mut self, folder_id: Option<String>, cwd: String) -> String {
        if let Some(folder) = self.state.folders.iter_mut().find(|f| Some(&f.id) == folder_id.as_ref()) {
            folder.collapsed = false;
        }
        let id = self.create_tab(Some(super::TERMINAL_URL.into()), folder_id, true).id;
        let tab = self.state.tabs.iter_mut().find(|t| t.id == id).unwrap();
        tab.title = "Terminal".into();
        tab.terminal_cwd = Some(cwd);
        id
    }

    /// Activates the given tab ID. Returns `false` if the tab does not exist.
    pub fn activate_tab(&mut self, tab_id: &str) -> bool {
        if self.tab(tab_id).is_some() {
            self.state.active_tab_id = Some(tab_id.to_string());
            true
        } else {
            false
        }
    }

    /// Closes a tab, records it in the recently-closed stack (max 30), re-normalizes sibling
    /// orders, selects a replacement active tab if needed, and creates a fallback `rowser://newtab`
    /// tab if the last remaining tab was closed.
    pub fn close_tab(&mut self, tab_id: &str) -> CloseTabResult {
        let Some(idx) = self.state.tabs.iter().position(|t| t.id == tab_id) else {
            return CloseTabResult {
                closed_tab: None,
                new_active_tab_id: self.state.active_tab_id.clone(),
                created_fallback_tab: None,
            };
        };

        if self.state.tabs[idx].is_permanent() {
            return CloseTabResult {
                closed_tab: None,
                new_active_tab_id: self.state.active_tab_id.clone(),
                created_fallback_tab: None,
            };
        }

        let was_active = self.state.active_tab_id.as_deref() == Some(tab_id);
        let container_folder_id = self.state.tabs[idx].folder_id.clone();

        // Pick a replacement active tab before removing the closing tab so we know its neighbors.
        let candidate_next_active = if was_active {
            self.pick_neighbor_tab_for_close(tab_id, &container_folder_id)
        } else {
            self.state.active_tab_id.clone()
        };

        let removed = self.state.tabs.remove(idx);
        self.push_closed_tab(removed.clone());
        self.normalize_tab_container_orders(&container_folder_id);

        if self.state.tabs.is_empty() {
            self.state.active_tab_id = None;
            let fallback = self.create_tab(Some(NEWTAB_URL.to_string()), None, true);
            return CloseTabResult {
                closed_tab: Some(removed),
                new_active_tab_id: self.state.active_tab_id.clone(),
                created_fallback_tab: Some(fallback),
            };
        }

        if was_active {
            self.state.active_tab_id = candidate_next_active
                .filter(|id| self.tab(id).is_some())
                .or_else(|| self.display_order_tab_ids().into_iter().next())
                .or_else(|| self.state.tabs.first().map(|t| t.id.clone()));
        }

        CloseTabResult {
            closed_tab: Some(removed),
            new_active_tab_id: self.state.active_tab_id.clone(),
            created_fallback_tab: None,
        }
    }

    /// Clones an existing tab into the same container immediately after the original and activates it.
    pub fn duplicate_tab(&mut self, tab_id: &str) -> Option<Tab> {
        let original = self.tab(tab_id)?.clone();
        if original.is_permanent() {
            return None;
        }
        let container = original.folder_id.clone();
        let sorted_ids = self.sorted_tab_ids_in_container(&container);
        let orig_pos = sorted_ids
            .iter()
            .position(|id| id == tab_id)
            .unwrap_or(sorted_ids.len());

        let new_id = self.generate_tab_id();
        let duplicate = Tab {
            id: new_id.clone(),
            title: original.title,
            url: original.url,
            favicon_url: original.favicon_url,
            folder_id: container.clone(),
            pinned: original.pinned,
            order: usize::MAX,
            custom_title: original.custom_title,
            terminal_cwd: original.terminal_cwd,
            permanent: false,
            note: None,
        };
        self.state.tabs.push(duplicate);
        self.move_tab(&new_id, container, Some(orig_pos + 1));
        self.state.active_tab_id = Some(new_id.clone());

        self.tab(&new_id).cloned()
    }

    /// Reopens the most recently closed tab, restoring it to its original folder if it still exists
    /// (otherwise unfiled), and activates it.
    pub fn reopen_closed_tab(&mut self) -> Option<Tab> {
        let mut tab = self.closed_tabs.pop()?;

        if let Some(ref fid) = tab.folder_id
            && !self.folder_exists(fid)
        {
            tab.folder_id = None;
        }

        if self.tab(&tab.id).is_some() {
            tab.id = self.generate_tab_id();
        }

        let target_folder = tab.folder_id.clone();
        let preferred_index = tab.order;
        let id = tab.id.clone();

        tab.order = usize::MAX;
        self.state.tabs.push(tab);
        self.move_tab(&id, target_folder, Some(preferred_index));
        self.state.active_tab_id = Some(id.clone());

        self.tab(&id).cloned()
    }

    /// Sets or clears a tab's pinned flag.
    pub fn pin_tab(&mut self, tab_id: &str, pinned: bool) -> bool {
        let Some(tab) = self.state.tabs.iter_mut().find(|t| t.id == tab_id) else {
            return false;
        };
        if tab.is_permanent() && !pinned {
            return false;
        }
        tab.pinned = pinned;
        true
    }

    /// Moves a tab into `folder_id` (or unfiled when `None`) at `target_index` (or end when `None`),
    /// re-normalizing `order` values for all affected containers.
    pub fn move_tab(
        &mut self,
        tab_id: &str,
        folder_id: Option<String>,
        target_index: Option<usize>,
    ) -> bool {
        if self.tab(tab_id).is_some_and(Tab::is_permanent) {
            return false;
        }
        if let Some(ref fid) = folder_id
            && !self.folder_exists(fid)
        {
            return false;
        }

        let Some(old_folder_id) = self.tab(tab_id).map(|t| t.folder_id.clone()) else {
            return false;
        };

        let mut target_ids: Vec<String> = self
            .sorted_tab_ids_in_container(&folder_id)
            .into_iter()
            .filter(|id| id != tab_id)
            .collect();

        let insert_idx = target_index
            .map(|idx| idx.min(target_ids.len()))
            .unwrap_or(target_ids.len());
        target_ids.insert(insert_idx, tab_id.to_string());

        if let Some(tab) = self.state.tabs.iter_mut().find(|t| t.id == tab_id) {
            tab.folder_id = folder_id.clone();
        }

        self.apply_tab_order_sequence(&target_ids);

        if old_folder_id != folder_id {
            self.normalize_tab_container_orders(&old_folder_id);
        }

        true
    }

    /// Updates a tab's URL.
    pub fn update_tab_url(&mut self, tab_id: &str, url: String) -> bool {
        let Some(tab) = self.state.tabs.iter_mut().find(|t| t.id == tab_id) else {
            return false;
        };
        tab.url = url;
        true
    }

    /// Updates a tab's title (falling back to a URL-derived title if blank).
    pub fn update_tab_title(&mut self, tab_id: &str, title: String) -> bool {
        let Some(tab) = self.state.tabs.iter_mut().find(|t| t.id == tab_id) else {
            return false;
        };
        let trimmed = title.trim();
        tab.title = if trimmed.is_empty() {
            default_title_for_url(&tab.url)
        } else {
            trimmed.to_string()
        };
        true
    }

    /// Sets the tab's display name. A blank name, or one identical to the page title, clears
    /// the custom name so the sidebar follows the live page title again. Returns `true` if the
    /// display name changed.
    pub fn rename_tab(&mut self, tab_id: &str, name: &str) -> bool {
        let Some(tab) = self.state.tabs.iter_mut().find(|t| t.id == tab_id) else {
            return false;
        };
        if tab.is_permanent() {
            return false;
        }
        let trimmed = name.trim();
        let next = (!trimmed.is_empty() && trimmed != tab.title).then(|| trimmed.to_string());
        if tab.custom_title == next {
            return false;
        }
        tab.custom_title = next;
        true
    }

    /// Set or clear a tab's annotation. `None` clears. Bounded to 4000 chars.
    pub fn set_tab_note(&mut self, tab_id: &str, note: Option<String>) -> Option<Option<String>> {
        let tab = self.state.tabs.iter_mut().find(|t| t.id == tab_id)?;
        let next = note.map(|n| n.trim().chars().take(4000).collect::<String>());
        let next = next.filter(|n| !n.is_empty());
        if tab.note == next {
            return Some(tab.note.clone());
        }
        tab.note = next.clone();
        Some(next)
    }

    fn find_layout(&self, name: &str) -> Option<&WorkspaceLayout> {
        let name = name.trim();
        self.state
            .layouts
            .iter()
            .find(|l| l.name.eq_ignore_ascii_case(name))
    }

    /// Saved layouts, newest first, as (name, created_at, folder count, tab count).
    pub fn list_layouts(&self) -> Vec<(String, u64, usize, usize)> {
        let mut out: Vec<_> = self
            .state
            .layouts
            .iter()
            .map(|l| (l.name.clone(), l.created_at, l.folders.len(), l.tabs.len()))
            .collect();
        out.sort_by(|a, b| b.1.cmp(&a.1));
        out
    }

    /// Save (or replace) a named snapshot of the current folder + web-tab layout.
    /// Terminal and permanent tabs are never captured. Returns the saved name.
    pub fn save_layout(&mut self, name: &str) -> Option<String> {
        let name = name.trim().chars().take(80).collect::<String>();
        if name.is_empty() {
            return None;
        }
        self.state.layouts.retain(|l| !l.name.eq_ignore_ascii_case(&name));
        let tabs: Vec<Tab> = self
            .state
            .tabs
            .iter()
            .filter(|t| !t.is_permanent() && t.terminal_cwd.is_none() && t.url != NEWTAB_URL)
            .cloned()
            .collect();
        let created_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        self.state.layouts.push(WorkspaceLayout {
            name: name.clone(),
            created_at,
            folders: self.state.folders.clone(),
            tabs,
        });
        Some(name)
    }

    pub fn delete_layout(&mut self, name: &str) -> bool {
        let name = name.trim();
        let before = self.state.layouts.len();
        self.state
            .layouts
            .retain(|l| !l.name.eq_ignore_ascii_case(name));
        self.state.layouts.len() != before
    }

    /// Markdown export of a saved layout, grouped by folder.
    pub fn layout_markdown(&self, name: &str) -> Option<String> {
        let layout = self.find_layout(name)?;
        let mut md = format!("# Rowser layout: {}\n\n", layout.name);
        let mut emitted: Vec<&str> = Vec::new();
        for folder in &layout.folders {
            let folder_tabs: Vec<&Tab> = layout
                .tabs
                .iter()
                .filter(|t| t.folder_id.as_deref() == Some(folder.id.as_str()))
                .collect();
            if folder_tabs.is_empty() {
                continue;
            }
            md.push_str(&format!("## {}\n\n", folder.name));
            emitted.push(folder.id.as_str());
            for t in &folder_tabs {
                md.push_str(&format!("- [{}]({})\n", t.display_title(), t.url));
            }
            md.push('\n');
        }
        let unfiled: Vec<&Tab> = layout
            .tabs
            .iter()
            .filter(|t| !t.folder_id.as_ref().is_some_and(|fid| emitted.contains(&fid.as_str())))
            .collect();
        if !unfiled.is_empty() {
            md.push_str("## Unfiled\n\n");
            for t in &unfiled {
                md.push_str(&format!("- [{}]({})\n", t.display_title(), t.url));
            }
        }
        Some(md)
    }

    /// Replace the current folders + web tabs with a saved layout, preserving live
    /// terminal/permanent tabs (re-homed to unfiled if their folder is gone).
    /// Returns the restored web-tab ids (to keep live) and the new active tab id.
    pub fn restore_layout(&mut self, name: &str) -> Option<(Vec<String>, Option<String>)> {
        let layout = self.find_layout(name)?.clone();
        let preserved: Vec<Tab> = self
            .state
            .tabs
            .iter()
            .filter(|t| t.is_permanent() || t.terminal_cwd.is_some())
            .cloned()
            .collect();
        let folder_ids: HashSet<String> = layout.folders.iter().map(|f| f.id.clone()).collect();
        let preserved: Vec<Tab> = preserved
            .into_iter()
            .map(|mut t| {
                let ok = t
                    .folder_id
                    .as_ref()
                    .is_some_and(|fid| folder_ids.contains(fid));
                if !ok {
                    t.folder_id = None;
                }
                t
            })
            .collect();
        let restored_ids: Vec<String> = layout.tabs.iter().map(|t| t.id.clone()).collect();
        self.state.folders = layout.folders;
        let mut tabs = layout.tabs;
        tabs.extend(preserved);
        self.state.tabs = tabs;
        self.normalize_tab_container_orders(&None);
        if !restored_ids.contains(&self.state.active_tab_id.clone().unwrap_or_default()) {
            self.state.active_tab_id = self.state.tabs.first().map(|t| t.id.clone());
        }
        Some((restored_ids, self.state.active_tab_id.clone()))
    }

    /// Updates a tab's favicon URL.
    pub fn update_tab_favicon(&mut self, tab_id: &str, favicon_url: Option<String>) -> bool {
        let Some(tab) = self.state.tabs.iter_mut().find(|t| t.id == tab_id) else {
            return false;
        };
        tab.favicon_url = favicon_url.and_then(|raw| {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        });
        true
    }

    /// Cycles the active tab forward or backward in sidebar display order:
    /// pinned tabs -> folder tree (DFS preorder) -> unfiled tabs.
    pub fn cycle_active_tab(&mut self, forward: bool) -> Option<String> {
        let ordered = self.display_order_tab_ids();
        if ordered.is_empty() {
            return None;
        }

        let next_idx = match self
            .state
            .active_tab_id
            .as_deref()
            .and_then(|active| ordered.iter().position(|id| id == active))
        {
            Some(pos) => {
                if forward {
                    (pos + 1) % ordered.len()
                } else {
                    (pos + ordered.len() - 1) % ordered.len()
                }
            }
            None => 0,
        };

        let next_id = ordered[next_idx].clone();
        self.state.active_tab_id = Some(next_id.clone());
        Some(next_id)
    }

    /// Creates a new folder under `parent_id` (or top-level if `None` or invalid).
    pub fn create_folder(
        &mut self,
        name: String,
        color: Option<String>,
        parent_id: Option<String>,
    ) -> Folder {
        let trimmed_name = name.trim();
        let resolved_name = if trimmed_name.is_empty() {
            "New Folder".to_string()
        } else {
            trimmed_name.to_string()
        };

        let resolved_color = color
            .and_then(|raw| {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_string())
                }
            })
            .unwrap_or_else(|| DEFAULT_FOLDER_COLOR.to_string());

        let valid_parent_id = parent_id.filter(|pid| self.folder_exists(pid));
        let id = self.generate_folder_id();
        let next_order = self
            .state
            .folders
            .iter()
            .filter(|f| f.parent_id == valid_parent_id)
            .map(|f| f.order)
            .max()
            .map(|m| m + 1)
            .unwrap_or(0);

        let folder = Folder {
            id: id.clone(),
            name: resolved_name,
            color: resolved_color,
            parent_id: valid_parent_id.clone(),
            collapsed: false,
            order: next_order,
        };
        self.state.folders.push(folder);
        self.normalize_folder_sibling_orders(&valid_parent_id);

        self.folder(&id)
            .cloned()
            .expect("newly created folder must exist")
    }

    /// Renames an existing folder. Returns `false` if the folder does not exist or `name` is blank.
    pub fn rename_folder(&mut self, folder_id: &str, name: String) -> bool {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return false;
        }
        let Some(folder) = self.state.folders.iter_mut().find(|f| f.id == folder_id) else {
            return false;
        };
        folder.name = trimmed.to_string();
        true
    }

    /// Updates a folder's accent color. Returns `false` if the folder does not exist or `color` is blank.
    pub fn set_folder_color(&mut self, folder_id: &str, color: String) -> bool {
        let trimmed = color.trim();
        if trimmed.is_empty() {
            return false;
        }
        let Some(folder) = self.state.folders.iter_mut().find(|f| f.id == folder_id) else {
            return false;
        };
        folder.color = trimmed.to_string();
        true
    }

    /// Toggles a folder's collapsed state. Returns `false` if the folder does not exist.
    pub fn toggle_folder_collapsed(&mut self, folder_id: &str) -> bool {
        let Some(folder) = self.state.folders.iter_mut().find(|f| f.id == folder_id) else {
            return false;
        };
        folder.collapsed = !folder.collapsed;
        true
    }

    /// Moves a folder under `parent_id` at `target_index`, rejecting cycles (moving a folder into
    /// itself or any of its descendants) and re-normalizing sibling orders.
    pub fn move_folder(
        &mut self,
        folder_id: &str,
        parent_id: Option<String>,
        target_index: Option<usize>,
    ) -> bool {
        let Some(old_parent_id) = self.folder(folder_id).map(|f| f.parent_id.clone()) else {
            return false;
        };

        if let Some(ref pid) = parent_id {
            if pid == folder_id || !self.folder_exists(pid) {
                return false;
            }
            if self.is_descendant_folder(pid, folder_id) {
                return false;
            }
        }

        let mut sibling_ids: Vec<String> = self
            .sorted_folder_ids_under(&parent_id)
            .into_iter()
            .filter(|id| id != folder_id)
            .collect();

        let insert_idx = target_index
            .map(|idx| idx.min(sibling_ids.len()))
            .unwrap_or(sibling_ids.len());
        sibling_ids.insert(insert_idx, folder_id.to_string());

        if let Some(folder) = self.state.folders.iter_mut().find(|f| f.id == folder_id) {
            folder.parent_id = parent_id.clone();
        }

        self.apply_folder_order_sequence(&sibling_ids);

        if old_parent_id != parent_id {
            self.normalize_folder_sibling_orders(&old_parent_id);
        }

        true
    }

    /// Deletes a folder and all of its descendant folders.
    ///
    /// - When `close_tabs` is `false`, all tabs in the deleted subtree are reparented to the
    ///   deleted folder's `parent_id` (or unfiled if top-level) and an empty `Vec` is returned.
    /// - When `close_tabs` is `true`, all tabs in the deleted subtree are closed (recorded in
    ///   `closed_tabs`), a fallback `rowser://newtab` tab is created if no tabs remain,
    ///   `active_tab_id` is updated if needed, and the closed tab IDs are returned.
    pub fn delete_folder(&mut self, folder_id: &str, close_tabs: bool) -> Vec<String> {
        let Some(deleted_parent_id) = self.folder(folder_id).map(|f| f.parent_id.clone()) else {
            return Vec::new();
        };

        let subtree_ids = self.collect_folder_subtree(folder_id);
        let subtree_set: HashSet<String> = subtree_ids.iter().cloned().collect();

        let mut closed_tab_ids = Vec::new();

        if close_tabs {
            // Collect tabs in deterministic subtree + order sequence before removal.
            let mut to_close: Vec<Tab> = Vec::new();
            for fid in &subtree_ids {
                for tid in self.sorted_tab_ids_in_container(&Some(fid.clone())) {
                    if let Some(t) = self.tab(&tid).cloned() {
                        to_close.push(t);
                    }
                }
            }

            let closed_set: HashSet<String> = to_close.iter().map(|t| t.id.clone()).collect();
            for tab in to_close {
                closed_tab_ids.push(tab.id.clone());
                self.push_closed_tab(tab);
            }

            self.state.tabs.retain(|t| !closed_set.contains(&t.id));
            self.state.folders.retain(|f| !subtree_set.contains(&f.id));
            self.normalize_folder_sibling_orders(&deleted_parent_id);

            if self.state.tabs.is_empty() {
                self.state.active_tab_id = None;
                self.create_tab(Some(NEWTAB_URL.to_string()), None, true);
            } else {
                let active_still_exists = self
                    .state
                    .active_tab_id
                    .as_deref()
                    .is_some_and(|id| self.tab(id).is_some());
                if !active_still_exists {
                    self.state.active_tab_id = self
                        .display_order_tab_ids()
                        .into_iter()
                        .next()
                        .or_else(|| self.state.tabs.first().map(|t| t.id.clone()));
                }
            }
        } else {
            // Reparent all tabs in the deleted subtree to the deleted folder's parent.
            let mut next_order = self
                .state
                .tabs
                .iter()
                .filter(|t| t.folder_id == deleted_parent_id)
                .map(|t| t.order)
                .max()
                .map(|m| m + 1)
                .unwrap_or(0);

            let mut reparent_order = Vec::new();
            for fid in &subtree_ids {
                reparent_order.extend(self.sorted_tab_ids_in_container(&Some(fid.clone())));
            }

            for tid in reparent_order {
                if let Some(tab) = self.state.tabs.iter_mut().find(|t| t.id == tid) {
                    tab.folder_id = deleted_parent_id.clone();
                    tab.order = next_order;
                    next_order += 1;
                }
            }

            self.state.folders.retain(|f| !subtree_set.contains(&f.id));
            self.normalize_folder_sibling_orders(&deleted_parent_id);
            self.normalize_tab_container_orders(&deleted_parent_id);
        }

        closed_tab_ids
    }

    /// Toggles sidebar collapsed state and returns the new value.
    pub fn toggle_sidebar(&mut self) -> bool {
        self.state.sidebar_collapsed = !self.state.sidebar_collapsed;
        self.state.sidebar_collapsed
    }

    /// Sets the sidebar width, clamped to `MIN_SIDEBAR_WIDTH..=MAX_SIDEBAR_WIDTH`, returning the clamped value.
    pub fn set_sidebar_width(&mut self, width: i32) -> i32 {
        self.state.sidebar_width = width.clamp(MIN_SIDEBAR_WIDTH, MAX_SIDEBAR_WIDTH);
        self.state.sidebar_width
    }

    /// Sets the active skin cartridge ID if supported. Returns `true` if changed.
    pub fn set_skin(&mut self, skin: String) -> bool {
        let trimmed = skin.trim();
        if !SUPPORTED_SKINS.contains(&trimmed) || self.state.skin == trimmed {
            return false;
        }
        self.state.skin = trimmed.to_string();
        true
    }

    /// Toggles automatic Window-in-Window for playing videos when switching tabs.
    pub fn toggle_auto_pip(&mut self) -> bool {
        self.state.auto_pip = !self.state.auto_pip;
        self.state.auto_pip
    }

    /// Toggles automatic browser sharing and local Herdr linking when terminal/agent tabs open.
    pub fn toggle_agent_auto_connect(&mut self) -> bool {
        self.state.agent_auto_connect = !self.state.agent_auto_connect;
        self.state.agent_auto_connect
    }

    /// Toggles skipping per-action approval prompts for embedded terminal/Herdr agents.
    pub fn toggle_agent_auto_approve(&mut self) -> bool {
        self.state.agent_auto_approve = !self.state.agent_auto_approve;
        self.state.agent_auto_approve
    }

    /// Sets the preferred Window-in-Window corner if supported.
    pub fn set_pip_corner(&mut self, corner: String) -> bool {
        let trimmed = corner.trim();
        if !SUPPORTED_PIP_CORNERS.contains(&trimmed) || self.state.pip_corner == trimmed {
            return false;
        }
        self.state.pip_corner = trimmed.to_string();
        true
    }

    /// Sets the preferred Window-in-Window size preset if supported.
    pub fn set_pip_size(&mut self, size: String) -> bool {
        let trimmed = size.trim();
        if !SUPPORTED_PIP_SIZES.contains(&trimmed) || self.state.pip_size == trimmed {
            return false;
        }
        self.state.pip_size = trimmed.to_string();
        true
    }

    /// Updates the omnibox search engine URL template (must contain `{}`).
    pub fn set_search_engine(&mut self, template: String) -> bool {
        let trimmed = template.trim();
        if trimmed.is_empty()
            || !trimmed.contains("{}")
            || (!trimmed.starts_with("https://") && !trimmed.starts_with("http://"))
            || self.state.search_engine_template == trimmed
        {
            return false;
        }
        self.state.search_engine_template = trimmed.to_string();
        true
    }

    /// Sets or clears the custom Downloads directory override (blank restores the OS default).
    pub fn set_download_dir(&mut self, path: String) -> bool {
        let trimmed = path.trim();
        let next = (!trimmed.is_empty()).then(|| trimmed.to_string());
        if self.state.download_dir == next {
            return false;
        }
        self.state.download_dir = next;
        true
    }

    /// Toggles whether CEF prompts with a native Save As dialog before starting downloads.
    pub fn toggle_ask_before_download(&mut self) -> bool {
        self.state.ask_before_download = !self.state.ask_before_download;
        self.state.ask_before_download
    }

    /// Finds the first tab whose URL starts with `prefix` (used e.g. to focus an open `rowser://settings` tab).
    pub fn find_tab_by_url_prefix(&self, prefix: &str) -> Option<String> {
        self.state
            .tabs
            .iter()
            .find(|t| t.url.starts_with(prefix))
            .map(|t| t.id.clone())
    }

    /// Builds a serializable snapshot suitable for syncing to the chrome UI webview.
    pub fn snapshot(
        &self,
        runtime: &HashMap<String, TabRuntimeInfo>,
        save_status: &str,
        pip: PipState,
    ) -> WorkspaceSnapshot {
        WorkspaceSnapshot {
            folders: self.state.folders.clone(),
            tabs: self.state.tabs.clone(),
            runtime: runtime.clone(),
            active_tab_id: self.state.active_tab_id.clone(),
            sidebar_collapsed: self.state.sidebar_collapsed,
            sidebar_width: self.state.sidebar_width,
            can_reopen_closed: !self.closed_tabs.is_empty(),
            save_status: save_status.to_string(),
            skin: self.state.skin.clone(),
            search_engine_template: self.state.search_engine_template.clone(),
            auto_pip: self.state.auto_pip,
            agent_auto_connect: self.state.agent_auto_connect,
            agent_auto_approve: self.state.agent_auto_approve,
            pip,
            permission_prompt: None,
            github: crate::github::GithubSummary::default(),
            active_zoom_percent: 100,
            downloads: crate::downloads::DownloadsSummary::default(),
        }
    }

    /// Returns a reference to the currently active tab, if any.
    pub fn active_tab(&self) -> Option<&Tab> {
        let active_id = self.state.active_tab_id.as_deref()?;
        self.tab(active_id)
    }

    /// Looks up a tab by ID.
    pub fn tab(&self, tab_id: &str) -> Option<&Tab> {
        self.state.tabs.iter().find(|t| t.id == tab_id)
    }

    /// Looks up a folder by ID.
    #[allow(dead_code)]
    pub fn folder(&self, folder_id: &str) -> Option<&Folder> {
        self.state.folders.iter().find(|f| f.id == folder_id)
    }

    /// Returns whether there is at least one recently closed tab that can be reopened.
    #[allow(dead_code)]
    pub fn can_reopen_closed(&self) -> bool {
        !self.closed_tabs.is_empty()
    }

    // --- Internal helpers ---

    fn folder_exists(&self, folder_id: &str) -> bool {
        self.state.folders.iter().any(|f| f.id == folder_id)
    }

    fn generate_tab_id(&self) -> String {
        loop {
            let simple = Uuid::new_v4().simple().to_string();
            let candidate = format!("tab_{}", &simple[..12]);
            if self.tab(&candidate).is_none() {
                return candidate;
            }
        }
    }

    fn generate_folder_id(&self) -> String {
        loop {
            let simple = Uuid::new_v4().simple().to_string();
            let candidate = format!("fld_{}", &simple[..12]);
            if self.folder(&candidate).is_none() {
                return candidate;
            }
        }
    }

    fn push_closed_tab(&mut self, tab: Tab) {
        if self.closed_tabs.len() >= MAX_CLOSED_TABS {
            let overflow = self.closed_tabs.len() + 1 - MAX_CLOSED_TABS;
            self.closed_tabs.drain(0..overflow);
        }
        self.closed_tabs.push(tab);
    }

    fn is_descendant_folder(&self, candidate_id: &str, ancestor_id: &str) -> bool {
        let mut current = Some(candidate_id);
        let mut steps = 0;
        let max_steps = self.state.folders.len() + 1;
        while let Some(cid) = current {
            if cid == ancestor_id {
                return true;
            }
            steps += 1;
            if steps > max_steps {
                break;
            }
            current = self
                .folder(cid)
                .and_then(|f| f.parent_id.as_deref());
        }
        false
    }

    fn collect_folder_subtree(&self, root_id: &str) -> Vec<String> {
        let mut result = Vec::new();
        let mut queue = VecDeque::new();
        let mut visited = HashSet::new();

        queue.push_back(root_id.to_string());
        visited.insert(root_id.to_string());

        while let Some(fid) = queue.pop_front() {
            result.push(fid.clone());
            for child_id in self.sorted_folder_ids_under(&Some(fid)) {
                if visited.insert(child_id.clone()) {
                    queue.push_back(child_id);
                }
            }
        }

        result
    }

    fn sorted_folder_ids_under(&self, parent_id: &Option<String>) -> Vec<String> {
        let mut items: Vec<(usize, usize, &str)> = self
            .state
            .folders
            .iter()
            .enumerate()
            .filter(|(_, f)| &f.parent_id == parent_id)
            .map(|(idx, f)| (f.order, idx, f.id.as_str()))
            .collect();
        items.sort_by_key(|&(order, idx, _)| (order, idx));
        items.into_iter().map(|(_, _, id)| id.to_string()).collect()
    }

    fn sorted_tab_ids_in_container(&self, folder_id: &Option<String>) -> Vec<String> {
        let mut items: Vec<(usize, usize, &str)> = self
            .state
            .tabs
            .iter()
            .enumerate()
            .filter(|(_, t)| &t.folder_id == folder_id)
            .map(|(idx, t)| (t.order, idx, t.id.as_str()))
            .collect();
        items.sort_by_key(|&(order, idx, _)| (order, idx));
        items.into_iter().map(|(_, _, id)| id.to_string()).collect()
    }

    fn apply_folder_order_sequence(&mut self, ordered_ids: &[String]) {
        for (order, fid) in ordered_ids.iter().enumerate() {
            if let Some(folder) = self.state.folders.iter_mut().find(|f| &f.id == fid) {
                folder.order = order;
            }
        }
    }

    fn apply_tab_order_sequence(&mut self, ordered_ids: &[String]) {
        for (order, tid) in ordered_ids.iter().enumerate() {
            if let Some(tab) = self.state.tabs.iter_mut().find(|t| &t.id == tid) {
                tab.order = order;
            }
        }
    }

    fn normalize_folder_sibling_orders(&mut self, parent_id: &Option<String>) {
        let ordered = self.sorted_folder_ids_under(parent_id);
        self.apply_folder_order_sequence(&ordered);
    }

    fn normalize_tab_container_orders(&mut self, folder_id: &Option<String>) {
        let ordered = self.sorted_tab_ids_in_container(folder_id);
        self.apply_tab_order_sequence(&ordered);
    }

    fn normalize_all_folder_orders(&mut self) {
        let mut parents: Vec<Option<String>> = vec![None];
        for f in &self.state.folders {
            let pid = Some(f.id.clone());
            if !parents.contains(&pid) {
                parents.push(pid);
            }
        }
        for parent_id in parents {
            self.normalize_folder_sibling_orders(&parent_id);
        }
    }

    fn normalize_all_tab_orders(&mut self) {
        let mut containers: Vec<Option<String>> = vec![None];
        for t in &self.state.tabs {
            if !containers.contains(&t.folder_id) {
                containers.push(t.folder_id.clone());
            }
        }
        for container in containers {
            self.normalize_tab_container_orders(&container);
        }
    }

    fn pick_neighbor_tab_for_close(
        &self,
        closing_tab_id: &str,
        container_folder_id: &Option<String>,
    ) -> Option<String> {
        let siblings = self.sorted_tab_ids_in_container(container_folder_id);
        if siblings.len() > 1
            && let Some(pos) = siblings.iter().position(|id| id == closing_tab_id)
        {
            return if pos + 1 < siblings.len() {
                Some(siblings[pos + 1].clone())
            } else {
                Some(siblings[pos - 1].clone())
            };
        }

        let display = self.display_order_tab_ids();
        if display.len() > 1
            && let Some(pos) = display.iter().position(|id| id == closing_tab_id)
        {
            return if pos + 1 < display.len() {
                Some(display[pos + 1].clone())
            } else {
                Some(display[pos - 1].clone())
            };
        }

        None
    }

    /// Returns all tab IDs in sidebar display order:
    /// 1. Pinned tabs
    /// 2. Non-pinned tabs inside folders (DFS preorder by folder `order`, then tab `order`)
    /// 3. Non-pinned unfiled tabs
    fn display_order_tab_ids(&self) -> Vec<String> {
        let mut result = Vec::with_capacity(self.state.tabs.len());

        // 1. Pinned tabs
        let mut pinned: Vec<(usize, usize, &str)> = self
            .state
            .tabs
            .iter()
            .enumerate()
            .filter(|(_, t)| t.pinned)
            .map(|(idx, t)| (t.order, idx, t.id.as_str()))
            .collect();
        pinned.sort_by_key(|&(order, idx, id)| {
            (
                id != GITHUB_TAB_ID,
                !self.state.tabs[idx].permanent,
                order,
                idx,
            )
        });
        result.extend(pinned.into_iter().map(|(_, _, id)| id.to_string()));

        // 2. Non-pinned tabs in folder tree (DFS preorder)
        self.append_folder_subtree_tabs(&None, &mut result);

        // 3. Non-pinned unfiled tabs
        let mut unfiled: Vec<(usize, usize, &str)> = self
            .state
            .tabs
            .iter()
            .enumerate()
            .filter(|(_, t)| !t.pinned && t.folder_id.is_none())
            .map(|(idx, t)| (t.order, idx, t.id.as_str()))
            .collect();
        unfiled.sort_by_key(|&(order, idx, _)| (order, idx));
        result.extend(unfiled.into_iter().map(|(_, _, id)| id.to_string()));

        result
    }

    fn append_folder_subtree_tabs(&self, parent_id: &Option<String>, out: &mut Vec<String>) {
        for fid in self.sorted_folder_ids_under(parent_id) {
            let mut folder_tabs: Vec<(usize, usize, &str)> = self
                .state
                .tabs
                .iter()
                .enumerate()
                .filter(|(_, t)| !t.pinned && t.folder_id.as_deref() == Some(fid.as_str()))
                .map(|(idx, t)| (t.order, idx, t.id.as_str()))
                .collect();
            folder_tabs.sort_by_key(|&(order, idx, _)| (order, idx));
            out.extend(folder_tabs.into_iter().map(|(_, _, id)| id.to_string()));

            self.append_folder_subtree_tabs(&Some(fid), out);
        }
    }
}

/// Normalizes omnibox / navigation input into a concrete URL.
///
/// - Empty / whitespace input becomes [`NEWTAB_URL`].
/// - Explicit schemes (`rowser://`, `http://`, `https://`, `file://`, `about:`, `chrome://`,
///   `data:`) are preserved with lowercased scheme prefixes.
/// - `localhost`, `127.0.0.1`, bracketed IPv6 loopback `[::1]` (with optional port/path) get
///   `http://`.
/// - Other IPv4 literals and domain-like hostnames without spaces get `https://`.
/// - Everything else is UTF-8 percent-encoded and substituted into `search_template`.
pub fn normalize_url_input(input: &str, search_template: &str) -> String {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return NEWTAB_URL.to_string();
    }

    let has_whitespace = trimmed.chars().any(char::is_whitespace);

    // Explicit schemes that may legally contain spaces (e.g., file paths or data URIs).
    for prefix in ["file://", "data:"] {
        if let Some(rest) = strip_ascii_prefix_ignore_case(trimmed, prefix) {
            return format!("{prefix}{rest}");
        }
    }

    // Explicit schemes that should not contain unencoded whitespace.
    if !has_whitespace {
        for prefix in ["rowser://", "https://", "http://", "chrome://", "about:"] {
            if let Some(rest) = strip_ascii_prefix_ignore_case(trimmed, prefix) {
                return format!("{prefix}{rest}");
            }
        }

        let authority = trimmed.split(['/', '?', '#']).next().unwrap_or("");
        if let Some((host, is_ipv6)) = parse_host_and_port(authority) {
            if is_ipv6 {
                return format!("http://{trimmed}");
            }
            if host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" {
                return format!("http://{trimmed}");
            }
            if host.parse::<Ipv4Addr>().is_ok() || is_domain_like(host) {
                return format!("https://{trimmed}");
            }
        }
    }

    let encoded = percent_encode_query(trimmed);
    let template = if search_template.trim().is_empty() {
        DEFAULT_SEARCH_ENGINE_TEMPLATE
    } else {
        search_template
    };

    if template.contains("{}") {
        template.replace("{}", &encoded)
    } else {
        format!("{template}{encoded}")
    }
}

fn strip_ascii_prefix_ignore_case<'a>(value: &'a str, prefix: &str) -> Option<&'a str> {
    if value.len() >= prefix.len()
        && value.is_char_boundary(prefix.len())
        && value[..prefix.len()].eq_ignore_ascii_case(prefix)
    {
        Some(&value[prefix.len()..])
    } else {
        None
    }
}

fn parse_host_and_port(authority: &str) -> Option<(&str, bool)> {
    if authority.is_empty() {
        return None;
    }

    if authority.starts_with('[') {
        let end = authority.find(']')?;
        let host = &authority[1..end];
        let rest = &authority[end + 1..];
        if !rest.is_empty() {
            let port_str = rest.strip_prefix(':')?;
            if port_str.is_empty() || port_str.parse::<u16>().is_err() {
                return None;
            }
        }
        if host.parse::<Ipv6Addr>().is_ok() {
            return Some((host, true));
        }
        return None;
    }

    if let Some((host, port_str)) = authority.split_once(':') {
        if host.is_empty() || port_str.is_empty() || port_str.parse::<u16>().is_err() {
            return None;
        }
        Some((host, false))
    } else {
        Some((authority, false))
    }
}

fn is_domain_like(host: &str) -> bool {
    if !host.contains('.') || host.starts_with('.') || host.ends_with('.') {
        return false;
    }

    let labels: Vec<&str> = host.split('.').collect();
    if labels.len() < 2 {
        return false;
    }

    for &label in &labels {
        if label.is_empty() || label.len() > 63 {
            return false;
        }
        let bytes = label.as_bytes();
        if !bytes[0].is_ascii_alphanumeric() || !bytes[bytes.len() - 1].is_ascii_alphanumeric() {
            return false;
        }
        if !bytes.iter().all(|&b| b.is_ascii_alphanumeric() || b == b'-') {
            return false;
        }
    }

    let tld = labels[labels.len() - 1];
    if tld.len() < 2 {
        return false;
    }

    let ascii_alpha_tld = tld.bytes().all(|b| b.is_ascii_alphabetic());
    let punycode_tld = tld.len() >= 5
        && tld[..4].eq_ignore_ascii_case("xn--")
        && tld[4..].bytes().all(|b| b.is_ascii_alphanumeric());

    ascii_alpha_tld || punycode_tld
}

fn percent_encode_query(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len() * 3);
    for &byte in input.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0F) as usize] as char);
        }
    }
    out
}

fn default_title_for_url(url: &str) -> String {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case(NEWTAB_URL) {
        return "New Tab".to_string();
    }
    if trimmed.eq_ignore_ascii_case(SETTINGS_URL) {
        return "Settings".to_string();
    }
    if trimmed.eq_ignore_ascii_case(DOWNLOADS_URL) {
        return "Downloads".to_string();
    }
    if trimmed.eq_ignore_ascii_case(GITHUB_URL) {
        return "GitHub PRs".to_string();
    }

    for scheme in ["https://", "http://"] {
        if let Some(rest) = strip_ascii_prefix_ignore_case(trimmed, scheme) {
            let host = rest.split(['/', '?', '#']).next().unwrap_or("");
            let cleaned = strip_ascii_prefix_ignore_case(host, "www.").unwrap_or(host);
            if !cleaned.is_empty() {
                return cleaned.to_string();
            }
        }
    }

    trimmed.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_default_creates_starter_folders_and_active_newtab() {
        let store = WorkspaceStore::new_default();
        assert_eq!(store.state.schema_version, SCHEMA_VERSION);
        assert_eq!(store.state.sidebar_width, DEFAULT_SIDEBAR_WIDTH);
        assert!(!store.state.sidebar_collapsed);
        assert_eq!(store.state.folders.len(), 2);
        assert_eq!(store.state.folders[0].name, "Work");
        assert_eq!(store.state.folders[1].name, "Personal");
        assert_eq!(store.state.tabs.len(), 1);
        assert_eq!(store.state.tabs[0].url, NEWTAB_URL);
        assert_eq!(store.state.tabs[0].title, "New Tab");
        assert_eq!(
            store.state.active_tab_id.as_deref(),
            Some(store.state.tabs[0].id.as_str())
        );
    }

    #[test]
    fn folder_crud_nesting_and_cycle_prevention() {
        let mut store = WorkspaceStore::new_default();
        let root = store.create_folder("Projects".into(), Some("#f59e0b".into()), None);
        assert_eq!(root.name, "Projects");
        assert_eq!(root.color, "#f59e0b");
        assert_eq!(root.parent_id, None);
        assert_eq!(root.order, 2);

        let child = store.create_folder("Rust".into(), None, Some(root.id.clone()));
        assert_eq!(child.parent_id.as_deref(), Some(root.id.as_str()));
        assert_eq!(child.color, DEFAULT_FOLDER_COLOR);

        let grandchild = store.create_folder("Rowser".into(), None, Some(child.id.clone()));
        assert_eq!(grandchild.parent_id.as_deref(), Some(child.id.as_str()));

        // Rename, recolor, toggle collapse.
        assert!(store.rename_folder(&root.id, "  Engineering  ".into()));
        assert_eq!(store.folder(&root.id).unwrap().name, "Engineering");
        assert!(!store.rename_folder(&root.id, "   ".into()));

        assert!(store.set_folder_color(&root.id, "#ef4444".into()));
        assert_eq!(store.folder(&root.id).unwrap().color, "#ef4444");

        assert!(store.toggle_folder_collapsed(&root.id));
        assert!(store.folder(&root.id).unwrap().collapsed);

        // Cannot move a folder into itself, its child, or its grandchild.
        assert!(!store.move_folder(&root.id, Some(root.id.clone()), None));
        assert!(!store.move_folder(&root.id, Some(child.id.clone()), None));
        assert!(!store.move_folder(&root.id, Some(grandchild.id.clone()), None));

        // Moving grandchild to top-level at index 0 succeeds and re-normalizes siblings.
        assert!(store.move_folder(&grandchild.id, None, Some(0)));
        assert_eq!(store.folder(&grandchild.id).unwrap().parent_id, None);
        assert_eq!(store.folder(&grandchild.id).unwrap().order, 0);
    }

    #[test]
    fn delete_folder_reparents_tabs_when_close_tabs_false() {
        let mut store = WorkspaceStore::new_default();
        let parent = store.create_folder("Parent".into(), None, None);
        let child = store.create_folder("Child".into(), None, Some(parent.id.clone()));
        let grandchild = store.create_folder("Grandchild".into(), None, Some(child.id.clone()));

        let t1 = store.create_tab(
            Some("https://example.com/1".into()),
            Some(child.id.clone()),
            true,
        );
        let t2 = store.create_tab(
            Some("https://example.com/2".into()),
            Some(grandchild.id.clone()),
            false,
        );

        let closed_ids = store.delete_folder(&child.id, false);
        assert!(closed_ids.is_empty());
        assert!(store.folder(&child.id).is_none());
        assert!(store.folder(&grandchild.id).is_none());
        assert!(store.folder(&parent.id).is_some());

        assert_eq!(
            store.tab(&t1.id).unwrap().folder_id.as_deref(),
            Some(parent.id.as_str())
        );
        assert_eq!(
            store.tab(&t2.id).unwrap().folder_id.as_deref(),
            Some(parent.id.as_str())
        );
        assert_eq!(store.tab(&t1.id).unwrap().order, 0);
        assert_eq!(store.tab(&t2.id).unwrap().order, 1);
    }

    #[test]
    fn delete_folder_closes_tabs_and_creates_fallback_if_all_closed() {
        let mut store = WorkspaceStore::new_default();
        let starter_tab_id = store.state.tabs[0].id.clone();
        let folder = store.create_folder("Temp".into(), None, None);
        let sub = store.create_folder("Sub".into(), None, Some(folder.id.clone()));

        assert!(store.move_tab(&starter_tab_id, Some(folder.id.clone()), None));
        let t2 = store.create_tab(
            Some("https://rust-lang.org".into()),
            Some(sub.id.clone()),
            true,
        );

        let closed_ids = store.delete_folder(&folder.id, true);
        assert_eq!(closed_ids.len(), 2);
        assert!(closed_ids.contains(&starter_tab_id));
        assert!(closed_ids.contains(&t2.id));
        assert!(store.folder(&folder.id).is_none());
        assert!(store.folder(&sub.id).is_none());

        // Fallback newtab should exist and be active.
        assert_eq!(store.state.tabs.len(), 1);
        assert_eq!(store.state.tabs[0].url, NEWTAB_URL);
        assert_eq!(
            store.state.active_tab_id.as_deref(),
            Some(store.state.tabs[0].id.as_str())
        );
        assert!(store.can_reopen_closed());

        // Reopening a tab whose folder was deleted places it in unfiled.
        let reopened = store.reopen_closed_tab().unwrap();
        assert_eq!(reopened.folder_id, None);
    }

    #[test]
    fn tab_crud_move_pin_duplicate_close_and_reopen() {
        let mut store = WorkspaceStore::new_default();
        let work_id = store.state.folders[0].id.clone();

        let t1 = store.create_tab(Some("https://a.example".into()), None, true);
        let t2 = store.create_tab(Some("https://b.example".into()), None, false);
        assert_eq!(store.state.active_tab_id.as_deref(), Some(t1.id.as_str()));

        // Move t2 into Work folder at index 0.
        assert!(store.move_tab(&t2.id, Some(work_id.clone()), Some(0)));
        assert_eq!(
            store.tab(&t2.id).unwrap().folder_id.as_deref(),
            Some(work_id.as_str())
        );
        assert_eq!(store.tab(&t2.id).unwrap().order, 0);

        // Duplicate t2 right after it in Work folder.
        let dup = store.duplicate_tab(&t2.id).unwrap();
        assert_eq!(dup.url, t2.url);
        assert_eq!(dup.folder_id, Some(work_id.clone()));
        assert_eq!(dup.order, 1);
        assert_eq!(store.state.active_tab_id.as_deref(), Some(dup.id.as_str()));

        // Pin and update metadata.
        assert!(store.pin_tab(&t1.id, true));
        assert!(store.tab(&t1.id).unwrap().pinned);
        assert!(store.update_tab_title(&t1.id, "Alpha".into()));
        assert!(store.update_tab_favicon(&t1.id, Some("https://a.example/favicon.ico".into())));
        assert_eq!(store.tab(&t1.id).unwrap().title, "Alpha");
        assert_eq!(
            store.tab(&t1.id).unwrap().favicon_url.as_deref(),
            Some("https://a.example/favicon.ico")
        );

        // Close active tab (dup) -> switches to sibling t2 in Work folder.
        let close_res = store.close_tab(&dup.id);
        assert_eq!(close_res.closed_tab.as_ref().unwrap().id, dup.id);
        assert_eq!(close_res.new_active_tab_id.as_deref(), Some(t2.id.as_str()));
        assert!(close_res.created_fallback_tab.is_none());

        // Reopen brings dup back into Work folder and activates it.
        let reopened = store.reopen_closed_tab().unwrap();
        assert_eq!(reopened.url, dup.url);
        assert_eq!(reopened.folder_id, Some(work_id));
        assert_eq!(
            store.state.active_tab_id.as_deref(),
            Some(reopened.id.as_str())
        );
    }

    #[test]
    fn closing_last_tab_creates_fallback_newtab() {
        let mut store = WorkspaceStore::new_default();
        let only_id = store.state.tabs[0].id.clone();

        let res = store.close_tab(&only_id);
        assert_eq!(res.closed_tab.as_ref().unwrap().id, only_id);
        let fallback = res.created_fallback_tab.expect("fallback tab created");
        assert_ne!(fallback.id, only_id);
        assert_eq!(fallback.url, NEWTAB_URL);
        assert_eq!(
            res.new_active_tab_id.as_deref(),
            Some(fallback.id.as_str())
        );
        assert_eq!(store.state.tabs.len(), 1);
    }

    #[test]
    fn cycle_active_tab_follows_pinned_then_folders_then_unfiled() {
        let mut store = WorkspaceStore::new_default();
        let unfiled_0 = store.state.tabs[0].id.clone();
        let work_id = store.state.folders[0].id.clone();

        let folder_tab = store.create_tab(
            Some("https://work.example".into()),
            Some(work_id),
            false,
        );
        let pinned_tab = store.create_tab(Some("https://pinned.example".into()), None, false);
        assert!(store.pin_tab(&pinned_tab.id, true));

        assert!(store.activate_tab(&pinned_tab.id));
        assert_eq!(store.cycle_active_tab(true), Some(folder_tab.id.clone()));
        assert_eq!(store.cycle_active_tab(true), Some(unfiled_0.clone()));
        assert_eq!(store.cycle_active_tab(true), Some(pinned_tab.id.clone()));
        assert_eq!(store.cycle_active_tab(false), Some(unfiled_0));
    }

    #[test]
    fn normalize_url_input_handles_schemes_hosts_and_queries() {
        let tmpl = DEFAULT_SEARCH_ENGINE_TEMPLATE;
        assert_eq!(normalize_url_input("", tmpl), NEWTAB_URL);
        assert_eq!(normalize_url_input("   ", tmpl), NEWTAB_URL);
        assert_eq!(normalize_url_input("rowser://newtab", tmpl), NEWTAB_URL);
        assert_eq!(
            normalize_url_input("https://rust-lang.org", tmpl),
            "https://rust-lang.org"
        );
        assert_eq!(
            normalize_url_input("HTTP://Example.com/Path", tmpl),
            "http://Example.com/Path"
        );
        assert_eq!(normalize_url_input("about:blank", tmpl), "about:blank");
        assert_eq!(normalize_url_input("chrome://gpu", tmpl), "chrome://gpu");
        assert_eq!(
            normalize_url_input("file:///tmp/hello world.html", tmpl),
            "file:///tmp/hello world.html"
        );
        assert_eq!(
            normalize_url_input("localhost:8080", tmpl),
            "http://localhost:8080"
        );
        assert_eq!(
            normalize_url_input("127.0.0.1:3000/api", tmpl),
            "http://127.0.0.1:3000/api"
        );
        assert_eq!(
            normalize_url_input("example.com", tmpl),
            "https://example.com"
        );
        assert_eq!(
            normalize_url_input("sub.domain.org/path?x=1", tmpl),
            "https://sub.domain.org/path?x=1"
        );
        assert_eq!(
            normalize_url_input("rust programming", tmpl),
            "https://duckduckgo.com/?q=rust%20programming"
        );
        assert_eq!(
            normalize_url_input("café & tea", tmpl),
            "https://duckduckgo.com/?q=caf%C3%A9%20%26%20tea"
        );
        assert_eq!(
            normalize_url_input("3.14", tmpl),
            "https://duckduckgo.com/?q=3.14"
        );
    }

    #[test]
    fn rename_tab_sets_and_clears_custom_display_name() {
        let mut store = WorkspaceStore::new_default();
        let folder = store.create_folder("Links".into(), None, None);
        let tab = store.create_tab(Some("https://example.com".into()), Some(folder.id), true);
        assert!(store.update_tab_title(&tab.id, "Example Domain".into()));

        // Custom names are trimmed and shown instead of the page title.
        assert!(store.rename_tab(&tab.id, "  Docs  "));
        let renamed = store.tab(&tab.id).unwrap();
        assert_eq!(renamed.custom_title.as_deref(), Some("Docs"));
        assert_eq!(renamed.display_title(), "Docs");
        assert!(!store.rename_tab(&tab.id, "Docs"), "unchanged name is a no-op");

        // Page title updates keep flowing underneath without replacing the custom name.
        assert!(store.update_tab_title(&tab.id, "Example Domain (updated)".into()));
        assert_eq!(store.tab(&tab.id).unwrap().display_title(), "Docs");

        // Duplicates keep the custom name.
        let dup = store.duplicate_tab(&tab.id).unwrap();
        assert_eq!(dup.display_title(), "Docs");

        // A blank name (or the page title itself) resets to following the page title.
        assert!(store.rename_tab(&tab.id, "   "));
        assert_eq!(store.tab(&tab.id).unwrap().custom_title, None);
        assert_eq!(store.tab(&tab.id).unwrap().display_title(), "Example Domain (updated)");
        assert!(store.rename_tab(&dup.id, "Example Domain (updated)"));
        assert_eq!(store.tab(&dup.id).unwrap().custom_title, None);

        assert!(!store.rename_tab("missing", "Nope"));
    }

    #[test]
    fn tab_notes_are_trimmed_bounded_and_cleared() {
        let mut store = WorkspaceStore::new_default();
        let tab = store.create_tab(Some("https://example.com".into()), None, true);
        // Unset by default.
        assert_eq!(store.tab(&tab.id).unwrap().note, None);

        // Set and trimmed.
        assert_eq!(
            store.set_tab_note(&tab.id, Some("  review  ".into())),
            Some(Some("review".into()))
        );
        assert_eq!(store.tab(&tab.id).unwrap().note.as_deref(), Some("review"));

        // Overwrite.
        store.set_tab_note(&tab.id, Some("next".into()));
        assert_eq!(store.tab(&tab.id).unwrap().note.as_deref(), Some("next"));

        // Bounded to 4000 characters.
        store.set_tab_note(&tab.id, Some("x".repeat(5000)));
        assert_eq!(store.tab(&tab.id).unwrap().note.as_deref().unwrap().chars().count(), 4000);

        // Whitespace-only clears, and explicit None clears.
        store.set_tab_note(&tab.id, Some("   ".into()));
        assert_eq!(store.tab(&tab.id).unwrap().note, None);
        store.set_tab_note(&tab.id, Some("keep".into()));
        assert_eq!(store.set_tab_note(&tab.id, None), Some(None));
        assert_eq!(store.tab(&tab.id).unwrap().note, None);

        // Missing tab is a no-op.
        assert_eq!(store.set_tab_note("missing", Some("x".into())), None);
    }

    #[test]
    fn workspace_layouts_save_list_export_restore_delete() {
        let mut store = WorkspaceStore::new_default();
        // A permanent tab that must survive a restore (never captured in a layout).
        store.ensure_permanent_github_tab();
        let folder = store.create_folder("Study".to_string(), None, None);
        let a = store.create_tab(Some("https://a.example".into()), Some(folder.id.clone()), true);
        let b = store.create_tab(Some("https://b.example".into()), Some(folder.id.clone()), false);

        // Save trims the name; empty names are rejected.
        assert_eq!(
            store.save_layout("  study session  "),
            Some("study session".to_string())
        );
        assert_eq!(store.save_layout("   "), None);

        let layouts = store.list_layouts();
        assert_eq!(layouts.len(), 1);
        assert_eq!(layouts[0].0, "study session");

        // Markdown groups tabs under their folder; lookup is case-insensitive.
        let md = store.layout_markdown("study session").unwrap();
        assert!(md.contains("# Rowser layout: study session"));
        assert!(md.contains("## Study"));
        assert!(md.contains("https://a.example"));
        assert!(md.contains("https://b.example"));
        assert!(store.layout_markdown("STUDY SESSION").is_some());
        assert!(store.layout_markdown("nope").is_none());

        // Mutate the workspace, then restore the saved layout.
        let extra = store.create_tab(Some("https://extra.example".into()), None, true);
        store.create_folder("Temp".to_string(), None, None);
        assert!(store.state.tabs.iter().any(|t| t.id == extra.id));

        let (restored_ids, _active) = store.restore_layout("study session").unwrap();
        assert!(restored_ids.contains(&a.id));
        assert!(restored_ids.contains(&b.id));
        assert!(!store.state.tabs.iter().any(|t| t.id == extra.id));
        assert!(!store.state.folders.iter().any(|f| f.name == "Temp"));
        assert!(store.state.folders.iter().any(|f| f.name == "Study"));
        assert!(store.state.tabs.iter().any(|t| t.id == a.id));
        // The permanent tab survived even though it was never in the layout.
        assert!(store.state.tabs.iter().any(|t| t.is_permanent()));

        // Restoring a missing layout is a no-op.
        assert!(store.restore_layout("nope").is_none());

        // Delete is idempotent-detecting.
        assert!(store.delete_layout("study session"));
        assert!(!store.delete_layout("study session"));
        assert!(store.list_layouts().is_empty());
    }

    #[test]
    fn custom_tab_title_round_trips_and_is_optional_in_json() {
        let legacy = r#"{"id":"t1","title":"Example","url":"https://example.com"}"#;
        let tab: Tab = serde_json::from_str(legacy).unwrap();
        assert_eq!(tab.custom_title, None);
        assert!(!serde_json::to_string(&tab).unwrap().contains("custom_title"));

        let named = Tab { custom_title: Some("Docs".into()), ..tab };
        let json = serde_json::to_string(&named).unwrap();
        assert_eq!(serde_json::from_str::<Tab>(&json).unwrap(), named);

        let cmd: crate::model::UiCommand =
            serde_json::from_str(r#"{"type":"rename_tab","tab_id":"t1","name":"Docs"}"#).unwrap();
        assert_eq!(cmd, crate::model::UiCommand::RenameTab { tab_id: "t1".into(), name: "Docs".into() });
    }

    #[test]
    fn from_state_sanitizes_dangling_refs_cycles_width_and_missing_tabs() {
        let broken = WorkspaceState {
            schema_version: 99,
            folders: vec![
                Folder {
                    id: "f_a".into(),
                    name: "A".into(),
                    color: "".into(),
                    parent_id: Some("f_b".into()),
                    collapsed: false,
                    order: 10,
                },
                Folder {
                    id: "f_b".into(),
                    name: "B".into(),
                    color: "#fff".into(),
                    parent_id: Some("f_a".into()),
                    collapsed: false,
                    order: 5,
                },
                Folder {
                    id: "f_dangling".into(),
                    name: "   ".into(),
                    color: "#000".into(),
                    parent_id: Some("missing_parent".into()),
                    collapsed: false,
                    order: 1,
                },
            ],
            tabs: vec![Tab {
                id: "t1".into(),
                title: "".into(),
                url: "https://example.com".into(),
                favicon_url: None,
                folder_id: Some("does_not_exist".into()),
                pinned: false,
                order: 42,
                terminal_cwd: None,
                custom_title: None,
                permanent: false,
                note: None,
            }],
            active_tab_id: Some("missing_tab".into()),
            sidebar_collapsed: false,
            sidebar_width: 9999,
            search_engine_template: "".into(),
            skin: "unknown-skin".into(),
            auto_pip: true,
            pip_corner: "mars".into(),
            pip_size: "giant".into(),
            ..WorkspaceState::default()
        };

        let store = WorkspaceStore::from_state(broken);
        assert_eq!(store.state.schema_version, SCHEMA_VERSION);
        assert_eq!(store.state.sidebar_width, MAX_SIDEBAR_WIDTH);
        assert_eq!(store.state.skin, DEFAULT_SKIN);
        assert_eq!(store.state.pip_corner, DEFAULT_PIP_CORNER);
        assert_eq!(store.state.pip_size, DEFAULT_PIP_SIZE);
        assert_eq!(
            store.state.search_engine_template,
            DEFAULT_SEARCH_ENGINE_TEMPLATE
        );

        // Cycle between f_a and f_b must be broken.
        assert!(!store.is_descendant_folder("f_a", "f_b") || !store.is_descendant_folder("f_b", "f_a"));
        assert!(
            store.folder("f_a").unwrap().parent_id.is_none()
                || store.folder("f_b").unwrap().parent_id.is_none()
        );
        assert_eq!(store.folder("f_a").unwrap().color, DEFAULT_FOLDER_COLOR);
        assert_eq!(store.folder("f_dangling").unwrap().parent_id, None);
        assert_eq!(store.folder("f_dangling").unwrap().name, "New Folder");

        // Tab dangling folder cleared, order normalized, active_tab repaired.
        let t1 = store.tab("t1").unwrap();
        assert_eq!(t1.folder_id, None);
        assert_eq!(t1.order, 0);
        assert_eq!(t1.title, "example.com");
        assert_eq!(store.state.active_tab_id.as_deref(), Some("t1"));
    }

    #[test]
    fn sidebar_controls_and_snapshot_work() {
        let mut store = WorkspaceStore::new_default();
        assert_eq!(store.set_sidebar_width(50), MIN_SIDEBAR_WIDTH);
        assert_eq!(store.set_sidebar_width(900), MAX_SIDEBAR_WIDTH);
        assert_eq!(store.set_sidebar_width(320), 320);

        assert!(store.toggle_sidebar());
        assert!(!store.toggle_sidebar());

        let mut runtime = HashMap::new();
        runtime.insert(
            store.state.tabs[0].id.clone(),
            TabRuntimeInfo {
                loaded: true,
                is_loading: false,
                can_go_back: false,
                can_go_forward: false,
                agent_connected: false,
            },
        );
        let snap = store.snapshot(&runtime, "saved", PipState::default());
        assert_eq!(snap.sidebar_width, 320);
        assert_eq!(snap.save_status, "saved");
        assert!(!snap.can_reopen_closed);
        assert_eq!(snap.runtime.len(), 1);
        assert_eq!(snap.skin, DEFAULT_SKIN);
        assert!(snap.auto_pip);

        assert!(store.set_skin("winamp-2099".to_string()));
        assert!(!store.set_skin("winamp-2099".to_string()));
        assert!(!store.set_skin("nonexistent-skin".to_string()));
        assert_eq!(store.state.skin, "winamp-2099");
        assert!(!store.toggle_auto_pip());
        assert!(store.set_pip_corner("top-right".to_string()));
        assert!(store.set_pip_size("lg".to_string()));
        let snap2 = store.snapshot(&runtime, "saved", PipState::default());
        assert_eq!(snap2.skin, "winamp-2099");
        assert!(!snap2.auto_pip);

        // Search engine settings & settings tab lookup
        assert!(store.set_search_engine("https://www.google.com/search?q={}".to_string()));
        assert!(!store.set_search_engine("https://www.google.com/search?q={}".to_string()));
        assert!(!store.set_search_engine("not-a-url".to_string()));
        assert!(!store.set_search_engine("https://example.com/no-placeholder".to_string()));
        let snap3 = store.snapshot(&runtime, "saved", PipState::default());
        assert_eq!(snap3.search_engine_template, "https://www.google.com/search?q={}");

        assert!(store.find_tab_by_url_prefix(SETTINGS_URL).is_none());
        let settings_tab = store.create_tab(Some(SETTINGS_URL.to_string()), None, true);
        assert_eq!(
            store.find_tab_by_url_prefix(SETTINGS_URL).as_deref(),
            Some(settings_tab.id.as_str())
        );
    }

    #[test]
    fn closed_tabs_history_is_bounded_and_empty_state_creates_tab() {
        let mut store = WorkspaceStore::from_state(WorkspaceState::default());
        assert_eq!(store.state.tabs.len(), 1);
        assert_eq!(store.state.tabs[0].url, NEWTAB_URL);

        for i in 0..35 {
            let tab = store.create_tab(Some(format!("https://tab{i}.example")), None, true);
            store.close_tab(&tab.id);
        }

        let mut reopened_count = 0;
        let mut last_url = String::new();
        while let Some(tab) = store.reopen_closed_tab() {
            if reopened_count == 0 {
                assert_eq!(tab.url, "https://tab34.example");
            }
            last_url = tab.url;
            reopened_count += 1;
        }
        assert_eq!(reopened_count, MAX_CLOSED_TABS);
        assert_eq!(last_url, "https://tab5.example");
    }

    #[test]
    fn terminal_metadata_requires_explicit_creation_and_survives_tab_operations() {
        let mut store = WorkspaceStore::new_default();
        let ordinary = store.create_tab(Some(crate::model::TERMINAL_URL.into()), None, true);
        assert!(ordinary.terminal_cwd.is_none());
        let folder = store.state.folders[0].id.clone();
        let id = store.create_terminal(Some(folder.clone()), "/tmp".into());
        assert_eq!(store.tab(&id).unwrap().folder_id.as_ref(), Some(&folder));
        store.rename_tab(&id, "Agent");
        store.move_tab(&id, None, None);
        store.close_tab(&id);
        store.reopen_closed_tab();
        let json = serde_json::to_string(&store.state).unwrap();
        let restored = WorkspaceStore::from_state(serde_json::from_str(&json).unwrap());
        let tab = restored.active_tab().unwrap();
        assert_eq!(tab.terminal_cwd.as_deref(), Some("/tmp"));
        assert_eq!(tab.display_title(), "Agent");
        assert!(tab.folder_id.is_none());
    }

    #[test]
    fn permanent_terminal_keeps_its_identity_and_precedes_user_pins() {
        let mut store = WorkspaceStore::new_default();
        let gh = store.ensure_permanent_github_tab();
        let ordinary = store.create_tab(Some(crate::model::TERMINAL_URL.into()), None, false);
        store.pin_tab(&ordinary.id, true);
        let shell = store.create_terminal(None, "/tmp".into());
        store.ensure_permanent_terminal_tab();
        assert_eq!(store.active_tab().unwrap().id, shell);
        let other = store.create_terminal(None, "/".into());
        let mut store = WorkspaceStore::from_state(store.state);
        store.ensure_permanent_terminal_tab();
        assert_eq!(store.active_tab().unwrap().id, other);
        assert_eq!(
            &store.display_order_tab_ids()[..3],
            &[gh, shell.clone(), ordinary.id.clone()]
        );
        assert!(store.tab(&ordinary.id).unwrap().terminal_cwd.is_none());
        assert_eq!(
            store.tab(&shell).unwrap().terminal_cwd.as_deref(),
            Some("/tmp")
        );
        assert!(!store.pin_tab(&shell, false));
        assert!(!store.move_tab(&shell, None, None));
        assert!(!store.rename_tab(&shell, "changed"));
        assert!(store.duplicate_tab(&shell).is_none());
        assert!(store.close_tab(&shell).closed_tab.is_none());
        assert!(store.close_tab(&other).closed_tab.is_some());
    }

    #[test]
    fn fresh_terminal_pin_leaves_named_shell_and_active_tab_alone() {
        let mut store = WorkspaceStore::new_default();
        let pi = store.create_terminal(None, "/tmp".into());
        store.rename_tab(&pi, "Pi");
        let pin_id1 = store.ensure_permanent_terminal_tab();
        let pin_id2 = store.ensure_permanent_terminal_tab();
        assert_eq!(pin_id1, pin_id2);
        assert_eq!(store.active_tab().unwrap().display_title(), "Pi");
        let pins: Vec<_> = store.state.tabs.iter().filter(|t| t.permanent).collect();
        assert_eq!(pins.len(), 1);
        assert_eq!(pins[0].id, pin_id1);
        assert!(pins[0].pinned && pins[0].terminal_cwd.is_some());
        assert_eq!(pins[0].title, "Terminal");
    }

    #[test]
    fn permanent_terminal_recovers_missing_cwd_without_duplicating() {
        let mut store = WorkspaceStore::new_default();
        let gh = store.ensure_permanent_github_tab();
        let pin_id = store.ensure_permanent_terminal_tab();
        let ordinary = store.create_tab(Some(crate::model::TERMINAL_URL.into()), None, false);
        store.pin_tab(&ordinary.id, true);

        // Simulate an older build clearing `terminal_cwd` on the persisted permanent terminal tab.
        store
            .state
            .tabs
            .iter_mut()
            .find(|t| t.id == pin_id)
            .unwrap()
            .terminal_cwd = None;

        let mut store = WorkspaceStore::from_state(store.state);
        let recovered_id = store.ensure_permanent_terminal_tab();
        assert_eq!(recovered_id, pin_id);

        let perm_terminals: Vec<_> = store
            .state
            .tabs
            .iter()
            .filter(|t| t.permanent && t.id != gh)
            .collect();
        assert_eq!(perm_terminals.len(), 1);
        assert_eq!(perm_terminals[0].id, pin_id);
        assert!(perm_terminals[0].terminal_cwd.is_some());
        assert!(!store.tab(&ordinary.id).unwrap().permanent);
        assert!(store.tab(&ordinary.id).unwrap().terminal_cwd.is_none());
    }

    #[test]
    fn permanent_terminal_removes_broken_duplicate_zombie_tab() {
        let mut store = WorkspaceStore::new_default();
        let gh = store.ensure_permanent_github_tab();
        let zombie = store.create_tab(Some(crate::model::TERMINAL_URL.into()), None, true);
        store
            .state
            .tabs
            .iter_mut()
            .find(|t| t.id == zombie.id)
            .unwrap()
            .permanent = true;
        store
            .state
            .tabs
            .iter_mut()
            .find(|t| t.id == zombie.id)
            .unwrap()
            .pinned = true;

        let healthy_id = store.create_terminal(None, "/tmp".into());
        store
            .state
            .tabs
            .iter_mut()
            .find(|t| t.id == healthy_id)
            .unwrap()
            .permanent = true;
        store
            .state
            .tabs
            .iter_mut()
            .find(|t| t.id == healthy_id)
            .unwrap()
            .pinned = true;

        // Point active_tab_id at the broken zombie to verify it redirects cleanly.
        store.state.active_tab_id = Some(zombie.id.clone());

        let mut store = WorkspaceStore::from_state(store.state);
        let chosen = store.ensure_permanent_terminal_tab();
        assert_eq!(chosen, healthy_id);
        assert!(store.tab(&zombie.id).is_none());
        assert_eq!(store.state.active_tab_id.as_deref(), Some(healthy_id.as_str()));

        let perm_terminals: Vec<_> = store
            .state
            .tabs
            .iter()
            .filter(|t| t.permanent && t.id != gh)
            .collect();
        assert_eq!(perm_terminals.len(), 1);
        assert_eq!(perm_terminals[0].id, healthy_id);
    }

    #[test]
    fn permanent_github_tab_cannot_be_closed_unpinned_moved_or_duplicated() {
        let mut store = WorkspaceStore::new_default();
        let initial_active = store.state.active_tab_id.clone();

        let gh_id = store.ensure_permanent_github_tab();
        assert_eq!(gh_id, GITHUB_TAB_ID);
        // Ensuring permanent tab preserves existing active tab.
        assert_eq!(store.state.active_tab_id, initial_active);

        let gh = store.tab(&gh_id).expect("permanent github tab must exist");
        assert!(gh.pinned);
        assert!(gh.permanent);
        assert!(gh.is_permanent());
        assert_eq!(gh.url, GITHUB_URL);
        assert_eq!(gh.title, "GitHub PRs");

        // Idempotent when called again.
        let count_before = store.state.tabs.len();
        store.ensure_permanent_github_tab();
        assert_eq!(store.state.tabs.len(), count_before);

        // Cannot close, unpin, duplicate, rename, or move into a folder.
        let close_res = store.close_tab(&gh_id);
        assert!(close_res.closed_tab.is_none());
        assert!(store.tab(&gh_id).is_some());
        assert!(!store.pin_tab(&gh_id, false));
        assert!(store.tab(&gh_id).unwrap().pinned);
        assert!(store.duplicate_tab(&gh_id).is_none());
        assert!(!store.rename_tab(&gh_id, "Custom"));
        let folder = store.create_folder("Dev".into(), None, None);
        assert!(!store.move_tab(&gh_id, Some(folder.id), None));
        assert!(store.tab(&gh_id).unwrap().folder_id.is_none());
    }

    #[test]
    fn agent_auto_connect_defaults_true_and_toggles() {
        let mut store = WorkspaceStore::new_default();
        assert!(store.state.agent_auto_connect);
        assert!(
            store
                .snapshot(&HashMap::new(), "saved", PipState::default())
                .agent_auto_connect
        );
        assert!(!store.toggle_agent_auto_connect());
        assert!(!store.state.agent_auto_connect);
        assert!(store.toggle_agent_auto_connect());
        assert!(store.state.agent_auto_connect);

        // Older workspace.json without agent_auto_connect deserializes to true.
        let legacy: WorkspaceState =
            serde_json::from_str(r#"{"folders":[],"tabs":[]}"#).unwrap();
        assert!(legacy.agent_auto_connect);
    }
}

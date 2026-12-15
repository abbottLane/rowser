//! Atomic JSON persistence and data-directory resolution for Rowser workspaces.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use super::{WorkspaceState, WorkspaceStore};

const WORKSPACE_FILENAME: &str = "workspace.json";
const WORKSPACE_BAK_FILENAME: &str = "workspace.json.bak";
const WORKSPACE_CORRUPT_FILENAME: &str = "workspace.json.corrupt";
const PROFILE_DIRNAME: &str = "profile";

/// Handles loading and atomically saving [`WorkspaceState`] to disk.
#[derive(Debug, Clone)]
pub struct WorkspacePersistence {
    data_dir: PathBuf,
}

impl WorkspacePersistence {
    /// Resolves Rowser's persistent data directory using the following precedence:
    /// 1. Explicit `cli_override` path
    /// 2. `ROWSER_DATA_DIR` environment variable (if non-empty)
    /// 3. `$XDG_DATA_HOME/rowser` (if `XDG_DATA_HOME` is non-empty)
    /// 4. `$HOME/.local/share/rowser` (if `HOME` is non-empty)
    /// 5. `./.rowser-data`
    pub fn resolve_data_dir(cli_override: Option<&Path>) -> PathBuf {
        Self::resolve_data_dir_with_env(cli_override, |key| std::env::var(key).ok())
    }

    fn resolve_data_dir_with_env<F>(cli_override: Option<&Path>, get_env: F) -> PathBuf
    where
        F: Fn(&str) -> Option<String>,
    {
        if let Some(path) = cli_override {
            return path.to_path_buf();
        }

        if let Some(dir) = non_empty_env(&get_env, "ROWSER_DATA_DIR") {
            return PathBuf::from(dir);
        }

        if let Some(xdg) = non_empty_env(&get_env, "XDG_DATA_HOME") {
            return PathBuf::from(xdg).join("rowser");
        }

        if let Some(home) = non_empty_env(&get_env, "HOME") {
            #[cfg(target_os = "macos")]
            return PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("Rowser");
            #[cfg(not(target_os = "macos"))]
            return PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("rowser");
        }

        PathBuf::from("./.rowser-data")
    }

    /// Creates a new persistence handle rooted at `data_dir`.
    pub fn new(data_dir: PathBuf) -> Self {
        Self { data_dir }
    }

    /// Returns the root data directory.
    #[allow(dead_code)]
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// Returns the path to `<data_dir>/workspace.json`.
    pub fn workspace_path(&self) -> PathBuf {
        self.data_dir.join(WORKSPACE_FILENAME)
    }

    /// Returns the path to `<data_dir>/profile` (for CEF cache/cookies/profile storage).
    pub fn profile_dir(&self) -> PathBuf {
        self.data_dir.join(PROFILE_DIRNAME)
    }

    fn backup_path(&self) -> PathBuf {
        self.data_dir.join(WORKSPACE_BAK_FILENAME)
    }

    fn corrupt_path(&self) -> PathBuf {
        self.data_dir.join(WORKSPACE_CORRUPT_FILENAME)
    }

    /// Loads workspace state from `workspace.json`, with automatic recovery from
    /// `workspace.json.bak` if the primary file is corrupted, and fallback to
    /// [`WorkspaceStore::new_default`] if neither is usable.
    pub fn load(&self) -> WorkspaceStore {
        let workspace_path = self.workspace_path();
        if !workspace_path.exists() {
            return WorkspaceStore::new_default();
        }

        match read_workspace_state(&workspace_path) {
            Ok(state) => WorkspaceStore::from_state(state),
            Err(_) => {
                // Preserve the corrupted file for debugging (best-effort).
                let _ = fs::copy(&workspace_path, self.corrupt_path());

                let backup_path = self.backup_path();
                if backup_path.exists()
                    && let Ok(backup_state) = read_workspace_state(&backup_path)
                {
                    return WorkspaceStore::from_state(backup_state);
                }

                WorkspaceStore::new_default()
            }
        }
    }

    /// Persists `state` atomically:
    /// 1. Ensures `data_dir` exists
    /// 2. Writes pretty JSON to `workspace.json.tmp` and calls `sync_all()`
    /// 3. Backs up existing `workspace.json` to `workspace.json.bak`
    /// 4. Atomically renames `workspace.json.tmp` -> `workspace.json`
    pub fn save(&self, state: &WorkspaceState) -> io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&self.data_dir)?;
            let _ = fs::set_permissions(&self.data_dir, fs::Permissions::from_mode(0o700));
        }
        #[cfg(not(unix))]
        fs::create_dir_all(&self.data_dir)?;

        let json_bytes = serde_json::to_vec_pretty(state)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;

        let workspace_path = self.workspace_path();
        if workspace_path.exists() {
            let backup_path = self.backup_path();
            fs::copy(&workspace_path, &backup_path)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&backup_path, fs::Permissions::from_mode(0o600));
            }
        }

        let mut tmp_file = tempfile::NamedTempFile::new_in(&self.data_dir)?;
        tmp_file.write_all(&json_bytes)?;
        tmp_file.write_all(b"\n")?;
        tmp_file.as_file().sync_all()?;
        tmp_file
            .persist(&workspace_path)
            .map_err(|e| e.error)?;
        Ok(())
    }
}

/// Coalescing background writer that keeps `fsync()` and file I/O completely off the UI thread.
pub struct AsyncPersistenceWorker {
    persistence: WorkspacePersistence,
    shared: Arc<(Mutex<WorkerShared>, Condvar)>,
    status: Arc<AtomicU8>,
}

struct WorkerShared {
    pending: Option<WorkspaceState>,
    generation: u64,
    flushed_generation: u64,
    shutdown: bool,
}

const STATUS_SAVED: u8 = 0;
const STATUS_SAVING: u8 = 1;
const STATUS_ERROR: u8 = 2;

impl AsyncPersistenceWorker {
    /// Spawns the background persistence thread with a short coalescing window so bursts of
    /// tab metadata updates collapse into a single off-thread atomic disk write.
    pub fn spawn(persistence: WorkspacePersistence) -> Self {
        let shared = Arc::new((
            Mutex::new(WorkerShared {
                pending: None,
                generation: 0,
                flushed_generation: 0,
                shutdown: false,
            }),
            Condvar::new(),
        ));
        let status = Arc::new(AtomicU8::new(STATUS_SAVED));

        let bg_shared = shared.clone();
        let bg_status = status.clone();
        let bg_persistence = persistence.clone();

        let _ = thread::Builder::new()
            .name("rowser-persist".to_string())
            .spawn(move || {
                const COALESCE_WINDOW: Duration = Duration::from_millis(120);
                let (lock, cvar) = &*bg_shared;

                loop {
                    let (snapshot, target_gen) = {
                        let mut guard = lock.lock().expect("persistence worker lock poisoned");
                        while guard.pending.is_none() && !guard.shutdown {
                            guard = cvar.wait(guard).expect("persistence condvar poisoned");
                        }
                        if guard.pending.is_none() && guard.shutdown {
                            break;
                        }
                        // Brief coalescing window unless shutting down immediately.
                        if !guard.shutdown {
                            let (new_guard, _) = cvar
                                .wait_timeout(guard, COALESCE_WINDOW)
                                .expect("persistence condvar poisoned");
                            guard = new_guard;
                        }
                        let Some(state) = guard.pending.take() else {
                            continue;
                        };
                        (state, guard.generation)
                    };

                    match bg_persistence.save(&snapshot) {
                        Ok(()) => bg_status.store(STATUS_SAVED, Ordering::Release),
                        Err(err) => {
                            eprintln!("[rowser] background persist failed: {err}");
                            bg_status.store(STATUS_ERROR, Ordering::Release);
                        }
                    }

                    let mut guard = lock.lock().expect("persistence worker lock poisoned");
                    guard.flushed_generation = target_gen;
                    cvar.notify_all();
                    if guard.shutdown && guard.pending.is_none() {
                        break;
                    }
                }
            });

        Self {
            persistence,
            shared,
            status,
        }
    }

    /// Schedules an asynchronous atomic save without blocking the caller.
    pub fn schedule(&self, state: WorkspaceState) {
        self.status.store(STATUS_SAVING, Ordering::Release);
        let (lock, cvar) = &*self.shared;
        let mut guard = lock.lock().expect("persistence worker lock poisoned");
        guard.generation += 1;
        guard.pending = Some(state);
        cvar.notify_one();
    }

    /// Returns the current human-readable save status (`"saved"`, `"saving"`, or `"error"`).
    pub fn status_str(&self) -> &'static str {
        match self.status.load(Ordering::Acquire) {
            STATUS_SAVING => "saving",
            STATUS_ERROR => "error",
            _ => "saved",
        }
    }

    /// Flushes the provided latest state synchronously to disk, ensuring durability on exit.
    pub fn flush_blocking(&self, latest_state: &WorkspaceState) {
        let (lock, cvar) = &*self.shared;
        let target_gen = {
            let mut guard = lock.lock().expect("persistence worker lock poisoned");
            guard.generation += 1;
            guard.pending = Some(latest_state.clone());
            let g = guard.generation;
            cvar.notify_all();
            g
        };

        // Wait up to 2 seconds for background worker to flush, with direct fallback.
        let mut guard = lock.lock().expect("persistence worker lock poisoned");
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while guard.flushed_generation < target_gen {
            let now = std::time::Instant::now();
            if now >= deadline {
                drop(guard);
                let _ = self.persistence.save(latest_state);
                self.status.store(STATUS_SAVED, Ordering::Release);
                return;
            }
            let (g, _) = cvar
                .wait_timeout(guard, deadline - now)
                .expect("persistence condvar poisoned");
            guard = g;
        }
    }
}

impl Drop for AsyncPersistenceWorker {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.shared;
        if let Ok(mut guard) = lock.lock() {
            guard.shutdown = true;
            cvar.notify_all();
        }
    }
}

fn non_empty_env<F>(get_env: &F, key: &str) -> Option<String>
where
    F: Fn(&str) -> Option<String>,
{
    get_env(key).filter(|val| !val.trim().is_empty())
}

fn read_workspace_state(path: &Path) -> io::Result<WorkspaceState> {
    let bytes = fs::read(path)?;
    serde_json::from_slice::<WorkspaceState>(&bytes)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use tempfile::TempDir;

    use super::super::{DEFAULT_SIDEBAR_WIDTH, NEWTAB_URL, UiCommand};
    use super::*;

    #[test]
    fn resolve_data_dir_respects_precedence() {
        let env_all = HashMap::from([
            ("ROWSER_DATA_DIR", "/custom/rowser"),
            ("XDG_DATA_HOME", "/xdg/data"),
            ("HOME", "/home/alice"),
        ]);
        fn lookup<'a>(
            env: &'a HashMap<&'a str, &'a str>,
        ) -> impl Fn(&str) -> Option<String> + 'a {
            move |key: &str| env.get(key).map(|v| (*v).to_string())
        }

        assert_eq!(
            WorkspacePersistence::resolve_data_dir_with_env(
                Some(Path::new("/cli/override")),
                lookup(&env_all),
            ),
            PathBuf::from("/cli/override")
        );

        assert_eq!(
            WorkspacePersistence::resolve_data_dir_with_env(None, lookup(&env_all)),
            PathBuf::from("/custom/rowser")
        );

        let env_xdg = HashMap::from([
            ("ROWSER_DATA_DIR", "   "),
            ("XDG_DATA_HOME", "/xdg/data"),
            ("HOME", "/home/alice"),
        ]);
        assert_eq!(
            WorkspacePersistence::resolve_data_dir_with_env(None, lookup(&env_xdg)),
            PathBuf::from("/xdg/data/rowser")
        );

        let env_home = HashMap::from([("HOME", "/home/alice")]);
        #[cfg(target_os = "macos")]
        let expected_home_dir = PathBuf::from("/home/alice/Library/Application Support/Rowser");
        #[cfg(not(target_os = "macos"))]
        let expected_home_dir = PathBuf::from("/home/alice/.local/share/rowser");
        assert_eq!(
            WorkspacePersistence::resolve_data_dir_with_env(None, lookup(&env_home)),
            expected_home_dir
        );

        let env_empty: HashMap<&str, &str> = HashMap::new();
        assert_eq!(
            WorkspacePersistence::resolve_data_dir_with_env(None, lookup(&env_empty)),
            PathBuf::from("./.rowser-data")
        );
    }

    #[test]
    fn load_returns_default_when_missing() {
        let tmp = TempDir::new().unwrap();
        let persistence = WorkspacePersistence::new(tmp.path().to_path_buf());
        assert_eq!(persistence.workspace_path(), tmp.path().join("workspace.json"));
        assert_eq!(persistence.profile_dir(), tmp.path().join("profile"));

        let store = persistence.load();
        assert_eq!(store.state.folders.len(), 2);
        assert_eq!(store.state.tabs.len(), 1);
        assert_eq!(store.state.tabs[0].url, NEWTAB_URL);
        assert_eq!(store.state.sidebar_width, DEFAULT_SIDEBAR_WIDTH);
    }

    #[test]
    fn save_and_reload_round_trip_is_atomic_and_creates_backup() {
        let tmp = TempDir::new().unwrap();
        let persistence = WorkspacePersistence::new(tmp.path().join("nested-data"));

        let mut store = WorkspaceStore::new_default();
        let research = store.create_folder("Research".into(), Some("#06b6d4".into()), None);
        let sub = store.create_folder("Papers".into(), None, Some(research.id.clone()));
        let tab = store.create_tab(
            Some("https://rust-lang.org".into()),
            Some(sub.id.clone()),
            true,
        );
        store.update_tab_title(&tab.id, "Rust Programming Language".into());
        store.pin_tab(&tab.id, true);
        store.set_sidebar_width(310);

        persistence.save(&store.state).unwrap();
        assert!(persistence.workspace_path().exists());
        assert!(!persistence.backup_path().exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = fs::metadata(persistence.data_dir()).unwrap().permissions().mode() & 0o777;
            let file_mode = fs::metadata(persistence.workspace_path()).unwrap().permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700);
            assert_eq!(file_mode, 0o600);
        }

        // Second save should create workspace.json.bak (0o600) and leave no stray temp files.
        store.toggle_sidebar();
        persistence.save(&store.state).unwrap();
        assert!(persistence.backup_path().exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let bak_mode = fs::metadata(persistence.backup_path()).unwrap().permissions().mode() & 0o777;
            assert_eq!(bak_mode, 0o600);
        }
        let entries: Vec<_> = fs::read_dir(persistence.data_dir())
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries.len(), 2);

        let reloaded = persistence.load();
        assert_eq!(reloaded.state, store.state);
    }

    #[test]
    fn corrupt_workspace_is_quarantined_and_recovers_from_backup() {
        let tmp = TempDir::new().unwrap();
        let persistence = WorkspacePersistence::new(tmp.path().to_path_buf());

        // First save: v1.
        let mut store_v1 = WorkspaceStore::new_default();
        let folder = store_v1.create_folder("SavedBackup".into(), None, None);
        let tab = store_v1.create_tab(
            Some("https://example.org/recovered".into()),
            Some(folder.id.clone()),
            true,
        );
        persistence.save(&store_v1.state).unwrap();

        // Second save: v2 (writes v1 into workspace.json.bak).
        let mut store_v2 = store_v1.clone();
        store_v2.create_folder("OnlyInV2".into(), None, None);
        persistence.save(&store_v2.state).unwrap();

        // Corrupt the primary workspace.json.
        let corrupt_payload = b"{ not valid json !!!";
        fs::write(persistence.workspace_path(), corrupt_payload).unwrap();

        let recovered = persistence.load();
        assert!(persistence.corrupt_path().exists());
        assert_eq!(fs::read(persistence.corrupt_path()).unwrap(), corrupt_payload);

        // Recovered state should match v1 from the backup.
        assert!(recovered.folder(&folder.id).is_some());
        assert_eq!(
            recovered.tab(&tab.id).unwrap().url,
            "https://example.org/recovered"
        );
        assert!(
            !recovered
                .state
                .folders
                .iter()
                .any(|f| f.name == "OnlyInV2")
        );
    }

    #[test]
    fn corrupt_workspace_without_backup_falls_back_to_default() {
        let tmp = TempDir::new().unwrap();
        let persistence = WorkspacePersistence::new(tmp.path().to_path_buf());
        fs::write(persistence.workspace_path(), b"{{{broken").unwrap();

        let loaded = persistence.load();
        assert!(persistence.corrupt_path().exists());
        assert_eq!(loaded.state.tabs.len(), 1);
        assert_eq!(loaded.state.tabs[0].url, NEWTAB_URL);
        assert_eq!(loaded.state.folders.len(), 2);
    }

    #[test]
    fn ui_command_serde_tagged_variants() {
        let cmd: UiCommand =
            serde_json::from_str(r#"{"type":"create_tab","url":"example.com"}"#).unwrap();
        assert_eq!(
            cmd,
            UiCommand::CreateTab {
                url: Some("example.com".into()),
                folder_id: None,
                activate: None,
            }
        );

        let del: UiCommand =
            serde_json::from_str(r#"{"type":"delete_folder","folder_id":"fld_1"}"#).unwrap();
        assert_eq!(
            del,
            UiCommand::DeleteFolder {
                folder_id: "fld_1".into(),
                close_tabs: false,
            }
        );

        let nav_json = serde_json::to_string(&UiCommand::Navigate {
            tab_id: None,
            input: "rust".into(),
        })
        .unwrap();
        assert!(nav_json.contains(r#""type":"navigate""#));
    }

    #[test]
    fn async_persistence_worker_coalesces_bursts_and_flushes() {
        let tmp = TempDir::new().unwrap();
        let persistence = WorkspacePersistence::new(tmp.path().to_path_buf());
        let worker = AsyncPersistenceWorker::spawn(persistence.clone());

        let mut store = WorkspaceStore::new_default();
        for i in 0..25 {
            store.create_folder(format!("Folder {i}"), None, None);
            worker.schedule(store.state.clone());
        }
        worker.flush_blocking(&store.state);
        assert_eq!(worker.status_str(), "saved");

        let reloaded = persistence.load();
        assert_eq!(reloaded.state.folders.len(), 27);
    }
}

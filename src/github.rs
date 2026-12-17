//! Background GitHub Pull Request poller & GraphQL parser for Rowser's permanent GitHub tab.
//!
//! Uses the locally authenticated `gh` CLI (`gh api graphql`) on a dedicated background
//! thread so the Chromium UI thread is never blocked and zero OAuth secrets need to be
//! stored by Rowser.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Polling interval between automatic background PR refreshes.
const POLL_INTERVAL: Duration = Duration::from_secs(60);

/// Single GraphQL query fetching the signed-in user's open PRs plus open PRs where
/// review has been requested from them or they have already reviewed (and not yet merged).
const PR_GRAPHQL_QUERY: &str = r#"
query RowserPullRequests {
  viewer {
    login
    avatarUrl
  }
  myPrs: search(query: "is:pr is:open author:@me archived:false sort:updated-desc", type: ISSUE, first: 30) {
    nodes {
      ... on PullRequest {
        id
        number
        title
        url
        isDraft
        createdAt
        updatedAt
        additions
        deletions
        reviewDecision
        mergeable
        headRefName
        baseRefName
        mergeStateStatus
        repository { nameWithOwner viewerPermission }
        author { login avatarUrl }
        comments { totalCount }
        latestReviews(last: 20) {
          nodes {
            state
            author {
              __typename
              login
            }
          }
        }
        commits(last: 1) {
          nodes {
            commit {
              statusCheckRollup {
                state
              }
            }
          }
        }
      }
    }
  }
  reviewRequested: search(query: "is:pr is:open review-requested:@me -author:@me archived:false sort:updated-desc", type: ISSUE, first: 30) {
    nodes { ...ReviewPr }
  }
  reviewedByMe: search(query: "is:pr is:open reviewed-by:@me -author:@me archived:false sort:updated-desc", type: ISSUE, first: 30) {
    nodes { ...ReviewPr }
  }
}

fragment ReviewPr on PullRequest {
  id
  number
  title
  url
  isDraft
  createdAt
  updatedAt
  additions
  deletions
  reviewDecision
  mergeable
  headRefName
  headRefOid
  baseRefName
  repository { nameWithOwner }
  author { login avatarUrl }
  comments { totalCount }
  viewerLatestReview { state commit { oid } }
  pendingReviews: reviews(states: [PENDING], last: 1) { nodes { viewerDidAuthor } }
  commits(last: 1) { nodes { commit { statusCheckRollup { state } } } }
}
"#;

/// A single GitHub Pull Request surfaced in Rowser's permanent GitHub deck.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GithubPr {
    pub id: String,
    pub number: u64,
    pub title: String,
    pub url: String,
    pub repo: String,
    pub author: String,
    pub author_avatar: Option<String>,
    pub is_draft: bool,
    pub head_ref: String,
    pub base_ref: String,
    pub additions: u64,
    pub deletions: u64,
    pub comments_count: u64,
    /// `APPROVED`, `CHANGES_REQUESTED`, `REVIEW_REQUIRED`, or `NONE`.
    pub review_decision: String,
    /// `SUCCESS`, `FAILURE`, `PENDING`, `ERROR`, `EXPECTED`, or `NONE`.
    pub ci_state: String,
    /// `MERGEABLE`, `CONFLICTING`, or `UNKNOWN`.
    pub mergeable: String,
    /// An approved PR in the viewer's author queue that GitHub reports ready to merge.
    pub ready_to_merge: bool,
    /// Whether another (non-bot) reviewer has submitted a review on this PR.
    pub has_review: bool,
    pub created_at: String,
    pub updated_at: String,
    /// `author`, `review_requested`, `re_requested`, or `reviewed`.
    pub review_relation: String,
    /// The viewer's unfinished review (PENDING) takes precedence over a submitted one.
    pub my_review_state: Option<String>,
    /// The PR head differs from the commit the viewer last reviewed.
    pub review_head_changed: bool,
}

/// Compact summary included in `WorkspaceSnapshot` so the sidebar badge stays live.
/// Counts cover only the viewer's own open PRs, partitioned into 4 disjoint buckets
/// that sum to `my_pr_count`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GithubSummary {
    pub status: String,
    pub my_pr_count: usize,
    pub ready_to_merge_count: usize,
    pub reviewed_count: usize,
    pub unreviewed_count: usize,
    pub draft_count: usize,
}

/// Complete payload pushed to `rowser://github` via `window.__rowserGithubSync`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GithubPrSnapshot {
    /// `loading`, `ready`, `unauthenticated`, `missing_cli`, or `error`.
    pub status: String,
    pub viewer_login: Option<String>,
    pub viewer_avatar: Option<String>,
    pub my_prs: Vec<GithubPr>,
    pub review_prs: Vec<GithubPr>,
    pub last_updated_epoch: u64,
    pub error_message: Option<String>,
    pub refreshing: bool,
}

impl Default for GithubPrSnapshot {
    fn default() -> Self {
        Self {
            status: "loading".to_string(),
            viewer_login: None,
            viewer_avatar: None,
            my_prs: Vec::new(),
            review_prs: Vec::new(),
            last_updated_epoch: 0,
            error_message: None,
            refreshing: true,
        }
    }
}

impl GithubPrSnapshot {
    pub fn summary(&self) -> GithubSummary {
        let mut summary = GithubSummary {
            status: self.status.clone(),
            my_pr_count: self.my_prs.len(),
            ..GithubSummary::default()
        };
        for pr in &self.my_prs {
            if pr.is_draft {
                summary.draft_count += 1;
            } else if pr.ready_to_merge {
                summary.ready_to_merge_count += 1;
            } else if pr.has_review {
                summary.reviewed_count += 1;
            } else {
                summary.unreviewed_count += 1;
            }
        }
        summary
    }
}

/// Background poller that keeps [`GithubPrSnapshot`] fresh without blocking the UI thread.
pub struct GithubPoller {
    snapshot: Mutex<GithubPrSnapshot>,
    stop: AtomicBool,
    wake: (Mutex<u64>, Condvar),
}

impl GithubPoller {
    /// Spawns the background polling worker. `on_update` is called whenever the
    /// snapshot changes (refresh started or completed).
    pub fn start(on_update: Arc<dyn Fn() + Send + Sync>) -> Arc<Self> {
        let poller = Arc::new(Self {
            snapshot: Mutex::new(GithubPrSnapshot::default()),
            stop: AtomicBool::new(false),
            wake: (Mutex::new(0), Condvar::new()),
        });

        let worker_poller = poller.clone();
        let _ = std::thread::Builder::new()
            .name("rowser-github-poller".to_string())
            .spawn(move || {
                // Brief initial delay so startup window creation stays instantaneous.
                std::thread::sleep(Duration::from_millis(600));
                let mut seen_seq = 0u64;
                while !worker_poller.stop.load(Ordering::Acquire) {
                    worker_poller.poll_once(&*on_update);

                    let (lock, cvar) = &worker_poller.wake;
                    let mut seq = lock.lock().expect("github wake mutex poisoned");
                    let wait_res = cvar
                        .wait_timeout_while(seq, POLL_INTERVAL, |s| {
                            *s == seen_seq && !worker_poller.stop.load(Ordering::Acquire)
                        })
                        .expect("github wake condvar poisoned");
                    seq = wait_res.0;
                    seen_seq = *seq;
                }
            });

        poller
    }

    pub fn snapshot(&self) -> GithubPrSnapshot {
        self.snapshot
            .lock()
            .expect("github snapshot mutex poisoned")
            .clone()
    }

    pub fn summary(&self) -> GithubSummary {
        self.snapshot
            .lock()
            .expect("github snapshot mutex poisoned")
            .summary()
    }

    /// Triggers an immediate background refresh.
    pub fn request_refresh(&self) {
        let (lock, cvar) = &self.wake;
        let mut seq = lock.lock().expect("github wake mutex poisoned");
        *seq = seq.wrapping_add(1);
        cvar.notify_all();
    }

    /// Triggers a background refresh if the cached snapshot is older than `max_age_secs`
    /// and not currently refreshing.
    pub fn request_refresh_if_stale(&self, max_age_secs: u64) {
        let should_refresh = {
            let snap = self
                .snapshot
                .lock()
                .expect("github snapshot mutex poisoned");
            if snap.refreshing {
                false
            } else {
                let now = now_epoch_secs();
                snap.last_updated_epoch == 0
                    || now.saturating_sub(snap.last_updated_epoch) >= max_age_secs
            }
        };
        if should_refresh {
            self.request_refresh();
        }
    }

    /// Signals the background worker to exit cleanly.
    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::Release);
        let (_, cvar) = &self.wake;
        cvar.notify_all();
    }

    fn poll_once(&self, on_update: &(dyn Fn() + Send + Sync)) {
        {
            let mut snap = self
                .snapshot
                .lock()
                .expect("github snapshot mutex poisoned");
            snap.refreshing = true;
        }
        on_update();

        let next = fetch_github_prs_via_gh();

        {
            let mut snap = self
                .snapshot
                .lock()
                .expect("github snapshot mutex poisoned");
            match next {
                Ok(mut fresh) => {
                    fresh.refreshing = false;
                    *snap = fresh;
                }
                Err(FetchError::MissingCli(msg)) => {
                    snap.status = "missing_cli".to_string();
                    snap.error_message = Some(msg);
                    snap.refreshing = false;
                }
                Err(FetchError::Unauthenticated(msg)) => {
                    snap.status = "unauthenticated".to_string();
                    snap.viewer_login = None;
                    snap.viewer_avatar = None;
                    snap.my_prs.clear();
                    snap.review_prs.clear();
                    snap.error_message = Some(msg);
                    snap.refreshing = false;
                }
                Err(FetchError::Other(msg)) => {
                    // Preserve any previously fetched PRs on transient network errors.
                    if snap.last_updated_epoch == 0 {
                        snap.status = "error".to_string();
                    }
                    snap.error_message = Some(msg);
                    snap.refreshing = false;
                }
            }
        }
        on_update();
    }
}

enum FetchError {
    MissingCli(String),
    Unauthenticated(String),
    Other(String),
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Locates the `gh` binary, checking common macOS Homebrew and user-local paths in
/// addition to `PATH` (macOS `.app` bundles often inherit a minimal `/usr/bin:/bin` PATH).
fn resolve_gh_binary() -> PathBuf {
    let candidates = [
        "/opt/homebrew/bin/gh",
        "/usr/local/bin/gh",
        "/usr/bin/gh",
    ];

    if let Ok(path_env) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_env) {
            let p = dir.join("gh");
            if p.is_file() {
                return p;
            }
        }
    }

    if let Ok(home) = std::env::var("HOME") {
        let home_path = PathBuf::from(home);
        for rel in [".local/bin/gh", ".local/share/mise/shims/gh"] {
            let p = home_path.join(rel);
            if p.is_file() {
                return p;
            }
        }
    }

    for cand in candidates {
        let p = PathBuf::from(cand);
        if p.is_file() {
            return p;
        }
    }

    PathBuf::from("gh")
}

fn fetch_github_prs_via_gh() -> Result<GithubPrSnapshot, FetchError> {
    let gh_bin = resolve_gh_binary();
    let output = Command::new(&gh_bin)
        .args(["api", "graphql", "-f"])
        .arg(format!("query={PR_GRAPHQL_QUERY}"))
        .env("MISE_QUIET", "1")
        .output()
        .map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                FetchError::MissingCli(
                    "GitHub CLI (`gh`) not found in PATH. Install `gh` and run `gh auth login`."
                        .to_string(),
                )
            } else {
                FetchError::Other(format!("Failed to run `gh`: {err}"))
            }
        })?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    if !output.status.success() {
        let combined = format!("{stderr}\n{stdout}");
        let lower = combined.to_ascii_lowercase();
        if lower.contains("not logged into")
            || lower.contains("gh auth login")
            || lower.contains("authentication")
            || lower.contains("bad credentials")
            || lower.contains("http 401")
        {
            return Err(FetchError::Unauthenticated(
                "GitHub CLI is not authenticated. Run `gh auth login` in your terminal, then click Refresh."
                    .to_string(),
            ));
        }

        let summary_line = stderr
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty() && !l.trim_start().starts_with("mise"))
            .or_else(|| stdout.lines().rev().find(|l| !l.trim().is_empty()))
            .unwrap_or("Unknown `gh api graphql` error")
            .trim()
            .to_string();
        return Err(FetchError::Other(summary_line));
    }

    let json_slice = extract_json_payload(&stdout).ok_or_else(|| {
        FetchError::Other("GitHub CLI returned no JSON payload.".to_string())
    })?;

    parse_graphql_response(json_slice, now_epoch_secs()).map_err(FetchError::Other)
}

/// Strips any non-JSON preamble (such as `mise` shim banners) before the root JSON object.
pub fn extract_json_payload(raw: &str) -> Option<&str> {
    let start = raw.find('{')?;
    let end = raw.rfind('}')?;
    if end < start {
        return None;
    }
    Some(&raw[start..=end])
}

/// Parses a GitHub GraphQL `viewer + myPrs + reviewRequested + reviewedByMe` response
/// into a normalized [`GithubPrSnapshot`].
pub fn parse_graphql_response(
    json_str: &str,
    now_epoch: u64,
) -> Result<GithubPrSnapshot, String> {
    let root: Value =
        serde_json::from_str(json_str).map_err(|e| format!("Invalid GitHub JSON: {e}"))?;

    if let Some(errors) = root.get("errors").and_then(|v| v.as_array())
        && !errors.is_empty()
        && root.get("data").is_none_or(|d| d.is_null())
    {
        let msg = errors
            .first()
            .and_then(|e| e.get("message"))
            .and_then(|m| m.as_str())
            .unwrap_or("GitHub GraphQL returned an error");
        return Err(msg.to_string());
    }

    let data = root
        .get("data")
        .ok_or_else(|| "Missing `data` field in GitHub GraphQL response".to_string())?;

    let viewer_login = data
        .pointer("/viewer/login")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let viewer_avatar = data
        .pointer("/viewer/avatarUrl")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let my_prs = parse_pr_nodes(data.pointer("/myPrs/nodes"), "author");
    let mut review_map: HashMap<String, GithubPr> =
        parse_pr_nodes(data.pointer("/reviewedByMe/nodes"), "reviewed")
            .into_iter()
            .map(|pr| (pr.id.clone(), pr))
            .collect();

    // Search results overlap and are independently capped. A submitted review on
    // a requested PR is evidence of a re-request even outside the reviewed page.
    for mut pr in parse_pr_nodes(data.pointer("/reviewRequested/nodes"), "review_requested") {
        let previous = review_map.get(&pr.id);
        if let Some(review) = previous
            && (pr.my_review_state.is_none()
                || review.my_review_state.as_deref() == Some("PENDING"))
        {
            pr.my_review_state.clone_from(&review.my_review_state);
            pr.review_head_changed = review.review_head_changed;
        }
        if pr.my_review_state.as_deref() != Some("PENDING")
            && (pr.my_review_state.is_some() || previous.is_some())
        {
            pr.review_relation = "re_requested".into();
        }
        review_map.insert(pr.id.clone(), pr);
    }

    let mut review_prs: Vec<GithubPr> = review_map.into_values().collect();
    review_prs.sort_by(|a, b| {
        let rank = |rel: &str| match rel {
            "review_requested" => 0u8,
            "re_requested" => 1u8,
            _ => 2u8,
        };
        rank(&a.review_relation)
            .cmp(&rank(&b.review_relation))
            .then_with(|| b.updated_at.cmp(&a.updated_at))
            .then_with(|| b.number.cmp(&a.number))
    });

    Ok(GithubPrSnapshot {
        status: "ready".to_string(),
        viewer_login,
        viewer_avatar,
        my_prs,
        review_prs,
        last_updated_epoch: now_epoch,
        error_message: None,
        refreshing: false,
    })
}

fn parse_pr_nodes(nodes_val: Option<&Value>, relation: &str) -> Vec<GithubPr> {
    let Some(nodes) = nodes_val.and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(nodes.len());
    for node in nodes {
        let Some(url) = node.get("url").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(title) = node.get("title").and_then(|v| v.as_str()) else {
            continue;
        };
        let number = node.get("number").and_then(|v| v.as_u64()).unwrap_or(0);
        let id = node
            .get("id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| url.to_string());

        let repo = node
            .pointer("/repository/nameWithOwner")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown/repo")
            .to_string();
        let author = node
            .pointer("/author/login")
            .and_then(|v| v.as_str())
            .unwrap_or("ghost")
            .to_string();
        let author_avatar = node
            .pointer("/author/avatarUrl")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let is_draft = node
            .get("isDraft")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let head_ref = node
            .get("headRefName")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let base_ref = node
            .get("baseRefName")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let additions = node.get("additions").and_then(|v| v.as_u64()).unwrap_or(0);
        let deletions = node.get("deletions").and_then(|v| v.as_u64()).unwrap_or(0);
        let comments_count = node
            .pointer("/comments/totalCount")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let review_decision = node
            .get("reviewDecision")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("NONE")
            .to_string();
        let mergeable = node
            .get("mergeable")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("UNKNOWN")
            .to_string();
        let created_at = node
            .get("createdAt")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let updated_at = node
            .get("updatedAt")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let ci_state = node
            .pointer("/commits/nodes/0/commit/statusCheckRollup/state")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("NONE")
            .to_string();

        // Conflict-free alone is not enough: branch protection, checks, or lack of
        // write access to the base repo can still prevent the viewer from merging.
        let ready_to_merge = relation == "author"
            && !is_draft
            && review_decision == "APPROVED"
            && mergeable == "MERGEABLE"
            && matches!(ci_state.as_str(), "SUCCESS" | "NONE")
            && matches!(
                node.get("mergeStateStatus").and_then(Value::as_str),
                Some("CLEAN" | "HAS_HOOKS")
            )
            && matches!(
                node.pointer("/repository/viewerPermission").and_then(Value::as_str),
                Some("ADMIN" | "MAINTAIN" | "WRITE")
            );

        let has_peer_review = node
            .pointer("/latestReviews/nodes")
            .and_then(Value::as_array)
            .is_some_and(|reviews| {
                reviews.iter().any(|rev| {
                    let active_state = matches!(
                        rev.get("state").and_then(Value::as_str),
                        Some("APPROVED" | "CHANGES_REQUESTED" | "COMMENTED")
                    );
                    if !active_state {
                        return false;
                    }
                    let is_bot = rev
                        .pointer("/author/__typename")
                        .and_then(Value::as_str)
                        == Some("Bot");
                    let reviewer = rev
                        .pointer("/author/login")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    !is_bot && !reviewer.eq_ignore_ascii_case(&author)
                })
            });
        let has_review =
            matches!(review_decision.as_str(), "APPROVED" | "CHANGES_REQUESTED") || has_peer_review;

        // latestReviews excludes drafts. A pending review may also coexist
        // with an older approval; never treat that as a finished review.
        let pending = node
            .pointer("/pendingReviews/nodes/0/viewerDidAuthor")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let my_review_state = if pending {
            Some("PENDING".to_string())
        } else {
            node.pointer("/viewerLatestReview/state")
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        let reviewed = node
            .pointer("/viewerLatestReview/commit/oid")
            .and_then(Value::as_str);
        let head = node.get("headRefOid").and_then(Value::as_str);
        let review_head_changed = my_review_state.as_deref() != Some("PENDING")
            && reviewed.zip(head).is_some_and(|(old, new)| old != new);

        out.push(GithubPr {
            id,
            number,
            title: title.to_string(),
            url: url.to_string(),
            repo,
            author,
            author_avatar,
            is_draft,
            head_ref,
            base_ref,
            additions,
            deletions,
            comments_count,
            review_decision,
            ci_state,
            mergeable,
            ready_to_merge,
            has_review,
            created_at,
            updated_at,
            review_relation: relation.to_string(),
            my_review_state,
            review_head_changed,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_json_payload_strips_mise_preamble() {
        let raw = "mise ~/.config/mise/config.toml tools: gh@2.101.0\n{\"data\":{\"viewer\":{\"login\":\"alice\"}}}\n";
        assert_eq!(
            extract_json_payload(raw),
            Some("{\"data\":{\"viewer\":{\"login\":\"alice\"}}}")
        );
        assert_eq!(extract_json_payload("no json here"), None);
    }

    #[test]
    fn reviews_track_my_draft_and_the_commit_i_reviewed() {
        use serde_json::json;
        let draft = json!({
            "title":"Draft review", "url":"https://github.com/org/repo/pull/1",
            "viewerLatestReview":{"state":"APPROVED", "commit":{"oid":"old"}},
            "headRefOid":"new", "pendingReviews":{"nodes":[{"viewerDidAuthor":true}]}
        });
        let data = json!({"data":{
            "reviewRequested":{"nodes":[draft, {
                "title":"Untouched", "url":"https://github.com/org/repo/pull/2",
                "pendingReviews":{"nodes":[{"viewerDidAuthor":false}]}
            }, {
                "title":"Requested again", "url":"https://github.com/org/repo/pull/3",
                "viewerLatestReview":{"state":"COMMENTED"}
            }]},
            "reviewedByMe":{"nodes":[draft, {
                "title":"New push", "url":"https://github.com/org/repo/pull/4",
                "viewerLatestReview":{"state":"APPROVED", "commit":{"oid":"old"}},
                "headRefOid":"new"
            }, {
                "title":"No push", "url":"https://github.com/org/repo/pull/5",
                "viewerLatestReview":{"state":"CHANGES_REQUESTED", "commit":{"oid":"same"}},
                "headRefOid":"same"
            }]}
        }});
        let snap = parse_graphql_response(&data.to_string(), 0).unwrap();
        assert_eq!(snap.review_prs.len(), 5);
        let find = |title: &str| snap.review_prs.iter().find(|pr| pr.title == title).unwrap();
        assert_eq!(
            find("Draft review").my_review_state.as_deref(),
            Some("PENDING")
        );
        assert!(!find("Draft review").review_head_changed);
        assert!(find("Untouched").my_review_state.is_none());
        assert_eq!(find("Requested again").review_relation, "re_requested");
        assert!(!find("Requested again").review_head_changed);
        assert!(find("New push").review_head_changed);
        assert!(!find("No push").review_head_changed);
    }

    #[test]
    fn ready_to_merge_tracks_only_actionable_authored_prs() {
        use serde_json::json;
        let ready = json!({
            "title": "Feature", "url": "https://github.com/org/repo/pull/1",
            "isDraft": false, "reviewDecision": "APPROVED", "mergeable": "MERGEABLE",
            "mergeStateStatus": "CLEAN", "repository": {"viewerPermission": "WRITE"}
        });
        // No CI configured is fine when GitHub reports a clean merge state.
        let mut mine = vec![ready.clone()];
        for (key, value) in [
            ("isDraft", json!(true)), ("reviewDecision", json!("REVIEW_REQUIRED")),
            ("mergeable", json!("CONFLICTING")), ("mergeStateStatus", json!("BLOCKED")),
            ("mergeStateStatus", json!(null)), ("repository", json!({"viewerPermission":"READ"})),
            ("commits", json!({"nodes":[{"commit":{"statusCheckRollup":{"state":"PENDING"}}}]})),
            ("commits", json!({"nodes":[{"commit":{"statusCheckRollup":{"state":"FAILURE"}}}]})),
        ] {
            let mut blocked = ready.clone();
            blocked[key] = value;
            mine.push(blocked);
        }
        let data = json!({"data": {"myPrs": {"nodes": mine}, "reviewedByMe": {"nodes": [ready]}}});
        let snap = parse_graphql_response(&data.to_string(), 1).unwrap();
        assert!(snap.my_prs[0].ready_to_merge);
        assert_eq!(snap.summary().ready_to_merge_count, 1);
        assert!(!snap.review_prs[0].ready_to_merge);
    }

    #[test]
    fn parse_graphql_response_merges_reviews_and_computes_summary() {
        let sample = r#"{
          "data": {
            "viewer": {
              "login": "Alice",
              "avatarUrl": "https://avatars.githubusercontent.com/u/1"
            },
            "myPrs": {
              "nodes": [
                {
                  "id": "PR_1",
                  "number": 42,
                  "title": "Add permanent GitHub PR deck",
                  "url": "https://github.com/org/rowser/pull/42",
                  "isDraft": false,
                  "createdAt": "2026-12-10T10:00:00Z",
                  "updatedAt": "2026-12-11T09:00:00Z",
                  "additions": 210,
                  "deletions": 14,
                  "reviewDecision": "APPROVED",
                  "mergeable": "MERGEABLE",
                  "headRefName": "feat/github-prs",
                  "baseRefName": "main",
                  "repository": { "nameWithOwner": "org/rowser" },
                  "author": { "login": "Alice", "avatarUrl": "https://avatars.githubusercontent.com/u/1" },
                  "comments": { "totalCount": 3 },
                  "commits": { "nodes": [{ "commit": { "statusCheckRollup": { "state": "FAILURE" } } }] }
                },
                {
                  "id": "PR_2",
                  "number": 43,
                  "title": "WIP: shader refactor",
                  "url": "https://github.com/org/rowser/pull/43",
                  "isDraft": true,
                  "createdAt": "2026-12-11T01:00:00Z",
                  "updatedAt": "2026-12-11T08:00:00Z",
                  "additions": 10,
                  "deletions": 5,
                  "reviewDecision": null,
                  "mergeable": "CONFLICTING",
                  "headRefName": "wip/shader",
                  "baseRefName": "main",
                  "repository": { "nameWithOwner": "org/rowser" },
                  "author": { "login": "Alice", "avatarUrl": null },
                  "comments": { "totalCount": 0 },
                  "commits": { "nodes": [{ "commit": { "statusCheckRollup": null } }] }
                }
              ]
            },
            "reviewRequested": {
              "nodes": [
                {
                  "id": "PR_10",
                  "number": 100,
                  "title": "Fix Wayland scaling",
                  "url": "https://github.com/org/rowser/pull/100",
                  "isDraft": false,
                  "createdAt": "2026-12-10T00:00:00Z",
                  "updatedAt": "2026-12-11T07:00:00Z",
                  "additions": 30,
                  "deletions": 2,
                  "reviewDecision": "REVIEW_REQUIRED",
                  "mergeable": "MERGEABLE",
                  "headRefName": "fix/wayland",
                  "baseRefName": "main",
                  "repository": { "nameWithOwner": "org/rowser" },
                  "author": { "login": "bob", "avatarUrl": null },
                  "comments": { "totalCount": 1 },
                  "viewerLatestReview": null,
                  "commits": { "nodes": [{ "commit": { "statusCheckRollup": { "state": "SUCCESS" } } }] }
                },
                {
                  "id": "PR_11",
                  "number": 101,
                  "title": "Update CEF bindings",
                  "url": "https://github.com/org/rowser/pull/101",
                  "isDraft": false,
                  "createdAt": "2026-12-09T00:00:00Z",
                  "updatedAt": "2026-12-11T06:00:00Z",
                  "additions": 88,
                  "deletions": 40,
                  "reviewDecision": "CHANGES_REQUESTED",
                  "mergeable": "MERGEABLE",
                  "headRefName": "chore/cef",
                  "baseRefName": "main",
                  "repository": { "nameWithOwner": "org/rowser" },
                  "author": { "login": "carol", "avatarUrl": null },
                  "comments": { "totalCount": 5 },
                  "viewerLatestReview": null,
                  "commits": { "nodes": [{ "commit": { "statusCheckRollup": { "state": "PENDING" } } }] }
                }
              ]
            },
            "reviewedByMe": {
              "nodes": [
                {
                  "id": "PR_11",
                  "number": 101,
                  "title": "Update CEF bindings",
                  "url": "https://github.com/org/rowser/pull/101",
                  "isDraft": false,
                  "createdAt": "2026-12-09T00:00:00Z",
                  "updatedAt": "2026-12-11T06:00:00Z",
                  "additions": 88,
                  "deletions": 40,
                  "reviewDecision": "CHANGES_REQUESTED",
                  "mergeable": "MERGEABLE",
                  "headRefName": "chore/cef",
                  "baseRefName": "main",
                  "repository": { "nameWithOwner": "org/rowser" },
                  "author": { "login": "carol", "avatarUrl": null },
                  "comments": { "totalCount": 5 },
                  "viewerLatestReview": { "state": "CHANGES_REQUESTED" },
                  "commits": { "nodes": [{ "commit": { "statusCheckRollup": { "state": "PENDING" } } }] }
                },
                {
                  "id": "PR_12",
                  "number": 102,
                  "title": "Clean up audio FFT math",
                  "url": "https://github.com/org/rowser/pull/102",
                  "isDraft": false,
                  "createdAt": "2026-12-08T00:00:00Z",
                  "updatedAt": "2026-12-11T09:30:00Z",
                  "additions": 12,
                  "deletions": 9,
                  "reviewDecision": "APPROVED",
                  "mergeable": "MERGEABLE",
                  "headRefName": "refactor/fft",
                  "baseRefName": "main",
                  "repository": { "nameWithOwner": "org/rowser" },
                  "author": { "login": "dave", "avatarUrl": null },
                  "comments": { "totalCount": 2 },
                  "viewerLatestReview": { "state": "APPROVED" },
                  "commits": { "nodes": [{ "commit": { "statusCheckRollup": { "state": "SUCCESS" } } }] }
                }
              ]
            }
          }
        }"#;

        let snap = parse_graphql_response(sample, 1_700_000_000).expect("valid graphql response");
        assert_eq!(snap.status, "ready");
        assert_eq!(snap.viewer_login.as_deref(), Some("Alice"));
        assert_eq!(snap.my_prs.len(), 2);
        assert_eq!(snap.my_prs[0].ci_state, "FAILURE");
        assert_eq!(snap.my_prs[0].review_decision, "APPROVED");
        assert!(snap.my_prs[1].is_draft);
        assert_eq!(snap.my_prs[1].ci_state, "NONE");
        assert_eq!(snap.my_prs[1].mergeable, "CONFLICTING");

        // Reviews deduplicated (PR_11 merged as re_requested) and ordered:
        // review_requested (PR_10) -> re_requested (PR_11) -> reviewed (PR_12)
        assert_eq!(snap.review_prs.len(), 3);
        assert_eq!(snap.review_prs[0].id, "PR_10");
        assert_eq!(snap.review_prs[0].review_relation, "review_requested");
        assert_eq!(snap.review_prs[1].id, "PR_11");
        assert_eq!(snap.review_prs[1].review_relation, "re_requested");
        assert_eq!(
            snap.review_prs[1].my_review_state.as_deref(),
            Some("CHANGES_REQUESTED")
        );
        assert_eq!(snap.review_prs[2].id, "PR_12");
        assert_eq!(snap.review_prs[2].review_relation, "reviewed");
        assert_eq!(
            snap.review_prs[2].my_review_state.as_deref(),
            Some("APPROVED")
        );

        // Only authored PRs count: reviewed (not merge-ready) PR_1 and draft PR_2; review queue ignored.
        let summary = snap.summary();
        assert_eq!(summary.my_pr_count, 2);
        assert_eq!(summary.ready_to_merge_count, 0);
        assert_eq!(summary.reviewed_count, 1);
        assert_eq!(summary.unreviewed_count, 0);
        assert_eq!(summary.draft_count, 1);
    }

    #[test]
    fn summary_buckets_partition_authored_prs_and_ignore_bots_and_self_reviews() {
        use serde_json::json;
        let data = json!({"data": {
            "myPrs": {"nodes": [
                {
                    "title": "Ready", "url": "https://github.com/org/repo/pull/1",
                    "author": {"login": "alice"}, "isDraft": false,
                    "reviewDecision": "APPROVED", "mergeable": "MERGEABLE",
                    "mergeStateStatus": "CLEAN", "repository": {"viewerPermission": "WRITE"}
                },
                {
                    "title": "Commented by teammate", "url": "https://github.com/org/repo/pull/2",
                    "author": {"login": "alice"}, "isDraft": false,
                    "reviewDecision": "REVIEW_REQUIRED",
                    "latestReviews": {"nodes": [
                        {"state": "COMMENTED", "author": {"__typename": "User", "login": "bob"}}
                    ]}
                },
                {
                    "title": "Changes requested", "url": "https://github.com/org/repo/pull/3",
                    "author": {"login": "alice"}, "isDraft": false,
                    "reviewDecision": "CHANGES_REQUESTED"
                },
                {
                    "title": "Only bot and self comments", "url": "https://github.com/org/repo/pull/4",
                    "author": {"login": "Alice"}, "isDraft": false,
                    "reviewDecision": "REVIEW_REQUIRED",
                    "latestReviews": {"nodes": [
                        {"state": "COMMENTED", "author": {"__typename": "Bot", "login": "copilot-pull-request-reviewer"}},
                        {"state": "COMMENTED", "author": {"__typename": "User", "login": "alice"}},
                        {"state": "DISMISSED", "author": {"__typename": "User", "login": "carol"}}
                    ]}
                },
                {
                    "title": "Brand new", "url": "https://github.com/org/repo/pull/5",
                    "author": {"login": "alice"}, "isDraft": false
                },
                {
                    "title": "Draft with review", "url": "https://github.com/org/repo/pull/6",
                    "author": {"login": "alice"}, "isDraft": true,
                    "reviewDecision": "APPROVED"
                }
            ]},
            "reviewRequested": {"nodes": [
                {"title": "Others PR", "url": "https://github.com/org/repo/pull/99", "author": {"login": "bob"}}
            ]}
        }});
        let snap = parse_graphql_response(&data.to_string(), 1).unwrap();
        let summary = snap.summary();
        assert_eq!(summary.my_pr_count, 6);
        assert_eq!(summary.ready_to_merge_count, 1);
        assert_eq!(summary.reviewed_count, 2);
        assert_eq!(summary.unreviewed_count, 2);
        assert_eq!(summary.draft_count, 1);
        assert_eq!(
            summary.ready_to_merge_count
                + summary.reviewed_count
                + summary.unreviewed_count
                + summary.draft_count,
            summary.my_pr_count
        );
    }
}

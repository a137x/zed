//! Drives the panel's network actions against the test repository named by
//! SCM_TEST_REMOTE. Every test is ignored, so an ordinary test run never
//! touches the network.

use super::click_tests::{
    click_control, click_menu_entry, head_oid, leak, maybe_bounds, open_menu, open_repository_menu,
    open_repository_submenu, register_github_provider, show_graph_hover_card,
};
use super::*;
use editor::Editor;
use git::status::{FileStatus, StatusCode};
use gpui::{Entity, Subscription, TestAppContext};
use notifications::status_toast::StatusToast;
use serde_json::Value;
use std::cell::RefCell;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};
use util::test::TempTree;
use workspace::ToastView as _;

/// Network operations can take much longer than the local git jobs the other
/// tests wait for.
const NETWORK_WAIT_ATTEMPTS: usize = 6000;

fn test_remote_url() -> String {
    match std::env::var("SCM_TEST_REMOTE") {
        Ok(url) if !url.trim().is_empty() => url.trim().to_owned(),
        _ => panic!("set SCM_TEST_REMOTE to the URL of the test repository"),
    }
}

fn unique_name() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("the clock should be after the epoch")
        .as_millis();
    format!("panel-test-{millis}")
}

/// Clones with the local credential settings the tests rely on, without
/// writing a token anywhere.
#[allow(clippy::disallowed_methods)]
fn clone_test_repository(url: &str, destination: &Path) {
    let output = Command::new("git")
        .env("GIT_CONFIG_GLOBAL", "")
        .env("GIT_CONFIG_SYSTEM", "")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args([
            "-c",
            "credential.helper=",
            "-c",
            "credential.helper=!gh auth git-credential",
            "clone",
            "--quiet",
            url,
        ])
        .arg(destination)
        .output()
        .expect("git should start");
    assert!(
        output.status.success(),
        "cloning the test repository should succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn configure_test_clone(root: &Path) {
    configure_repository(root);
    git_output(root, &["config", "--local", "user.name", "Panel Test"]);
    git_output(
        root,
        &["config", "--local", "user.email", "panel-test@example.com"],
    );
    // An empty helper resets the helpers from the owner's global config, then
    // only the signed-in gh credential helper is used.
    git_output(root, &["config", "--local", "credential.helper", ""]);
    git_output(
        root,
        &[
            "config",
            "--local",
            "--add",
            "credential.helper",
            "!gh auth git-credential",
        ],
    );
}

/// Deletes the remote branches and tags a test created, also when the test
/// panics.
struct RemoteCleanup {
    root: PathBuf,
    branches: Vec<String>,
    tags: Vec<String>,
}

impl RemoteCleanup {
    fn new(root: PathBuf) -> Self {
        Self {
            root,
            branches: Vec::new(),
            tags: Vec::new(),
        }
    }

    fn track_branch(&mut self, branch: &str) {
        self.branches.push(branch.to_owned());
    }

    fn track_tag(&mut self, tag: &str) {
        self.tags.push(tag.to_owned());
    }
}

impl Drop for RemoteCleanup {
    fn drop(&mut self) {
        for branch in &self.branches {
            delete_remote_ref(&self.root, "refs/heads", branch);
        }
        for tag in &self.tags {
            delete_remote_ref(&self.root, "refs/tags", tag);
        }
    }
}

#[allow(clippy::disallowed_methods)]
fn delete_remote_ref(root: &Path, namespace: &str, name: &str) {
    let ref_name = format!("{namespace}/{name}");
    let exists = git_command(root)
        .args([
            "ls-remote",
            "--exit-code",
            "--refs",
            "origin",
            ref_name.as_str(),
        ])
        .output()
        .expect("git should start");
    if !exists.status.success() {
        return;
    }
    let output = git_command(root)
        .args(["push", "--quiet", "origin", "--delete", ref_name.as_str()])
        .output()
        .expect("git should start");
    if !output.status.success() {
        eprintln!(
            "cleanup could not delete {ref_name}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

struct GithubFixture {
    // Declared first so the remote refs are deleted while the clone still
    // exists; the git fixture removes its temporary folder when it drops.
    cleanup: RemoteCleanup,
    seed: PathBuf,
    git: RealGitFixture,
}

impl Deref for GithubFixture {
    type Target = RealGitFixture;

    fn deref(&self) -> &Self::Target {
        &self.git
    }
}

impl DerefMut for GithubFixture {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.git
    }
}

impl GithubFixture {
    fn track_branch(&mut self, branch: &str) {
        self.cleanup.track_branch(branch);
    }

    fn track_tag(&mut self, tag: &str) {
        self.cleanup.track_tag(tag);
    }

    /// Commits and pushes in the second clone, as another person would.
    fn seed_commit_and_push(&mut self, file: &str, contents: &str, message: &str) -> String {
        git_output(
            &self.seed,
            &["pull", "--quiet", "--ff-only", "origin", "main"],
        );
        write_file(&self.seed, file, contents);
        git_output(&self.seed, &["add", "-A"]);
        git_output(&self.seed, &["commit", "--quiet", "-m", message]);
        git_output(&self.seed, &["push", "--quiet", "origin", "main"]);
        git_output(&self.seed, &["rev-parse", "HEAD"])
    }

    /// Pushes a branch from the second clone with one commit of its own.
    fn seed_push_branch(&mut self, branch: &str) {
        git_output(&self.seed, &["switch", "--quiet", "-c", branch]);
        write_file(&self.seed, &format!("{branch}.txt"), "branch\n");
        git_output(&self.seed, &["add", "-A"]);
        git_output(&self.seed, &["commit", "--quiet", "-m", "branch work"]);
        git_output(&self.seed, &["push", "--quiet", "-u", "origin", branch]);
        git_output(&self.seed, &["switch", "--quiet", "main"]);
    }
}

async fn setup_github_fixture(cx: &mut TestAppContext) -> GithubFixture {
    cx.executor().allow_parking();
    init_test(cx);

    let url = test_remote_url();
    let temp_tree = TempTree::new(Value::Object(serde_json::Map::new()));
    let temp_root = temp_tree.path().to_path_buf();

    let root = temp_root.join("work");
    clone_test_repository(&url, &root);
    configure_test_clone(&root);

    let seed = temp_root.join("seed");
    clone_test_repository(&url, &seed);
    configure_test_clone(&seed);

    let cleanup = RemoteCleanup::new(root.clone());
    let git = setup_project_and_panel(cx, temp_tree, root, true).await;
    GithubFixture { cleanup, seed, git }
}

async fn wait_until_github(
    fixture: &mut GithubFixture,
    description: &str,
    mut done: impl FnMut(&mut GithubFixture) -> bool,
) {
    for _ in 0..NETWORK_WAIT_ATTEMPTS {
        if done(fixture) {
            return;
        }
        fixture.cx.background_executor.timer(WAIT_INTERVAL).await;
        fixture.cx.run_until_parked();
        fixture.draw();
    }
    panic!(
        "timed out waiting for {description}; jobs: {}",
        fixture.recent_jobs()
    );
}

/// Waits until one more job named `description` finished than before the
/// action was clicked, then lets the panel clear its remote operation before
/// the next click. The count is taken before clicking because a fast job can
/// finish inside the click helper's own event loop.
async fn wait_for_new_job(fixture: &mut GithubFixture, description: &str, before: usize) {
    wait_until_github(fixture, &format!("a {description} job"), move |fixture| {
        fixture.finished_jobs(description) > before && fixture.repository_is_idle()
    })
    .await;
    fixture.cx.run_until_parked();
    fixture.draw();
}

async fn wait_for_tracking(fixture: &mut GithubFixture, ahead: u32, behind: u32) {
    wait_until_github(fixture, "the upstream tracking status", move |fixture| {
        fixture
            .tracking()
            .is_some_and(|tracking| tracking.ahead == ahead && tracking.behind == behind)
    })
    .await;
}

/// Leaves the initial scan before the panel shows a graph: the repository only
/// lets a fetch invalidate its cached graph after the first scans.
async fn settle_scan_and_show_panel(fixture: &mut GithubFixture) {
    fixture.rescan().await;
    wait_until_github(
        fixture,
        "the repository to leave its initial scan",
        |fixture| {
            fixture
                .cx
                .read(|cx| fixture.repository.read(cx).scan_id > 2)
        },
    )
    .await;
    fixture.show_panel().await;
    wait_until_github(fixture, "the graph log", |fixture| {
        fixture.graph_has_loaded()
    })
    .await;
}

fn remote_ref_exists(fixture: &GithubFixture, namespace: &str, name: &str) -> bool {
    let ref_name = format!("{namespace}/{name}");
    fixture
        .git_allowing_failure(&[
            "ls-remote",
            "--exit-code",
            "--refs",
            "origin",
            ref_name.as_str(),
        ])
        .status
        .success()
}

fn remote_ref_sha(fixture: &GithubFixture, ref_name: &str) -> Option<String> {
    let output = fixture.git_allowing_failure(&["ls-remote", "origin", ref_name]);
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .next()
        .map(str::to_owned)
}

fn watch_status_toasts(
    fixture: &mut GithubFixture,
) -> (Rc<RefCell<Option<Entity<StatusToast>>>>, Subscription) {
    let slot = Rc::new(RefCell::new(None));
    let observer = fixture.cx.update(|_window, cx| {
        let slot = slot.clone();
        cx.observe_new::<StatusToast>(move |_toast, _window, cx| {
            *slot.borrow_mut() = Some(cx.entity());
        })
    });
    (slot, observer)
}

async fn wait_for_status_toast(
    fixture: &mut GithubFixture,
    slot: &Rc<RefCell<Option<Entity<StatusToast>>>>,
) -> Entity<StatusToast> {
    for _ in 0..NETWORK_WAIT_ATTEMPTS {
        if let Some(toast) = slot.borrow().clone() {
            return toast;
        }
        fixture.cx.background_executor.timer(WAIT_INTERVAL).await;
        fixture.cx.run_until_parked();
        fixture.draw();
    }
    panic!(
        "the failed network action should show an error toast; jobs: {}",
        fixture.recent_jobs()
    );
}

fn output_editor_text(fixture: &GithubFixture) -> Option<String> {
    let workspace = fixture.workspace();
    fixture.cx.read(|cx| {
        workspace
            .read(cx)
            .items_of_type::<Editor>(cx)
            .find_map(|editor| {
                let buffer = editor.read(cx).buffer();
                let buffer = buffer.read(cx);
                buffer.as_singleton().map(|buffer| buffer.read(cx).text())
            })
    })
}

fn picker_is_open(fixture: &GithubFixture) -> bool {
    fixture.cx.read(|cx| {
        fixture
            .panel
            .read(cx)
            .workspace
            .upgrade()
            .is_some_and(|workspace| {
                workspace
                    .read(cx)
                    .active_modal::<crate::picker_prompt::PickerPrompt>(cx)
                    .is_some()
            })
    })
}

/// `RealGitFixture::pick` only waits about six seconds, which is short when
/// the picker follows a network command.
async fn pick_github(fixture: &mut GithubFixture, filter: &str) {
    wait_until_github(fixture, "the picker", |fixture| picker_is_open(fixture)).await;
    fixture.pick(filter).await;
}

/// Stages a file the clone did not have, so Commit & Push has a change to
/// commit regardless of what the test repository holds.
async fn stage_new_file(fixture: &mut GithubFixture, path: &str, contents: &str) {
    fixture.wait_for_idle_repository().await;
    write_file(&fixture.root, path, contents);
    fixture.git(&["add", path]);
    fixture.rescan().await;
    let expected = FileStatus::index(StatusCode::Added);
    let path = path.to_owned();
    wait_until_github(fixture, "the staged file", move |fixture| {
        fixture.cached_status(&path) == Some(expected)
    })
    .await;
}

fn expected_commit_url(fixture: &GithubFixture, sha: &str) -> String {
    let remote = fixture.git(&["remote", "get-url", "origin"]);
    let rest = remote
        .strip_prefix("https://github.com/")
        .unwrap_or_else(|| {
            panic!("SCM_TEST_REMOTE should be a https://github.com URL, got {remote}")
        });
    let rest = rest.strip_suffix(".git").unwrap_or(rest);
    let (owner, repo) = rest.split_once('/').unwrap_or_else(|| {
        panic!("the remote URL should name an owner and a repository: {remote}")
    });
    format!("https://github.com/{owner}/{repo}/commit/{sha}")
}

#[gpui::test]
#[ignore = "uses the network; set SCM_TEST_REMOTE and pass --ignored"]
async fn test_github_fetch_pull_push_and_rows(cx: &mut TestAppContext) {
    let mut fixture = setup_github_fixture(cx).await;
    settle_scan_and_show_panel(&mut fixture).await;
    wait_for_tracking(&mut fixture, 0, 0).await;
    fixture.wait_for_change_rows(0).await;

    let name = unique_name();
    let remote_file = format!("{name}-remote.txt");
    let local_file = format!("{name}-local.txt");
    let remote_sha = fixture.seed_commit_and_push(&remote_file, "remote\n", "remote work");
    let fetch_before = fixture.finished_jobs("fetch");
    click_control(&mut fixture, "scm-graph-fetch");
    wait_for_new_job(&mut fixture, "fetch", fetch_before).await;
    wait_for_tracking(&mut fixture, 0, 1).await;
    fixture.wait_for_change_rows(1).await;

    let pull_before = fixture.finished_jobs("pull");
    click_control(&mut fixture, "scm-graph-pull");
    wait_for_new_job(&mut fixture, "pull", pull_before).await;
    let expected = remote_sha.clone();
    wait_until_github(&mut fixture, "the pulled commit", move |fixture| {
        fixture.git(&["rev-parse", "HEAD"]) == expected
    })
    .await;
    fixture.rescan().await;
    wait_for_tracking(&mut fixture, 0, 0).await;
    fixture.wait_for_change_rows(0).await;

    let local_sha = commit_with_git(&mut fixture, &local_file, "local\n", "local work").await;
    wait_for_tracking(&mut fixture, 1, 0).await;
    fixture.wait_for_change_rows(1).await;

    let push_before = fixture.finished_jobs("push");
    click_control(&mut fixture, "scm-graph-push");
    wait_for_new_job(&mut fixture, "push", push_before).await;
    assert_eq!(
        remote_ref_sha(&fixture, "refs/heads/main"),
        Some(local_sha),
        "the push button should update the remote branch"
    );
    fixture.rescan().await;
    wait_for_tracking(&mut fixture, 0, 0).await;
    fixture.wait_for_change_rows(0).await;
}

#[gpui::test]
#[ignore = "uses the network; set SCM_TEST_REMOTE and pass --ignored"]
async fn test_github_pull_rebase_and_fetch_prune(cx: &mut TestAppContext) {
    let mut fixture = setup_github_fixture(cx).await;
    settle_scan_and_show_panel(&mut fixture).await;

    let name = unique_name();
    let remote_file = format!("{name}-remote.txt");
    let local_file = format!("{name}-local.txt");
    let remote_sha = fixture.seed_commit_and_push(&remote_file, "remote\n", "remote work");
    commit_with_git(&mut fixture, &local_file, "local\n", "local work").await;

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Pull, Push");
    let rebase_before = fixture.finished_jobs("pull");
    click_menu_entry(&mut fixture, "Pull (Rebase)");
    wait_for_new_job(&mut fixture, "pull", rebase_before).await;
    let expected = remote_sha.clone();
    wait_until_github(&mut fixture, "the rebased local commit", move |fixture| {
        fixture.git(&["log", "-1", "--format=%s"]) == "local work"
            && fixture.git(&["rev-parse", "HEAD^"]) == expected
    })
    .await;
    fixture.rescan().await;
    // The rebased local commit is now one commit ahead of the upstream.
    wait_for_tracking(&mut fixture, 1, 0).await;
    fixture.wait_for_change_rows(1).await;

    let gone = format!("{name}-gone");
    fixture.track_branch(&gone);
    fixture.seed_push_branch(&gone);

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Pull, Push");
    let fetch_before = fixture.finished_jobs("fetch");
    click_menu_entry(&mut fixture, "Fetch");
    wait_for_new_job(&mut fixture, "fetch", fetch_before).await;
    let fetched = format!("refs/remotes/origin/{gone}");
    let expected = fetched.clone();
    wait_until_github(&mut fixture, "the fetched branch", move |fixture| {
        fixture.ref_exists(&expected)
    })
    .await;

    git_output(
        &fixture.seed,
        &["push", "--quiet", "origin", "--delete", gone.as_str()],
    );
    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Pull, Push");
    let prune_before = fixture.finished_jobs("fetch");
    click_menu_entry(&mut fixture, "Fetch (Prune)");
    wait_for_new_job(&mut fixture, "fetch", prune_before).await;
    wait_until_github(&mut fixture, "the pruned branch", move |fixture| {
        !fixture.ref_exists(&fetched)
    })
    .await;
}

#[gpui::test]
#[ignore = "uses the network; set SCM_TEST_REMOTE and pass --ignored"]
async fn test_github_publish_and_delete_remote_branch(cx: &mut TestAppContext) {
    let mut fixture = setup_github_fixture(cx).await;
    settle_scan_and_show_panel(&mut fixture).await;

    let name = unique_name();
    let branch = format!("{name}-publish");
    // A second unpublished branch keeps the one-option picker shortcut from
    // hiding the branch picker.
    let decoy = format!("{name}-decoy");
    fixture.track_branch(&branch);
    fixture.wait_for_idle_repository().await;
    fixture.git(&["branch", decoy.as_str()]);
    fixture.git(&["switch", "--quiet", "-c", branch.as_str()]);
    fixture.rescan().await;
    let branch_ref = format!("refs/heads/{branch}");
    wait_until_github(&mut fixture, "the checked-out branch", {
        let branch_ref = branch_ref.clone();
        move |fixture| fixture.branch_ref().as_deref() == Some(branch_ref.as_str())
    })
    .await;
    wait_until_github(&mut fixture, "the branch in the list", {
        let branch_ref = branch_ref.clone();
        move |fixture| fixture.branch_listed(&branch_ref)
    })
    .await;

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Branch");
    let publish_before = fixture.finished_jobs("push");
    click_menu_entry(&mut fixture, "Publish Branch...");
    pick_github(&mut fixture, &branch).await;
    wait_for_new_job(&mut fixture, "push", publish_before).await;
    assert!(
        remote_ref_exists(&fixture, "refs/heads", &branch),
        "Publish Branch should create the branch on the remote"
    );
    let upstream_ref = format!("{branch}@{{upstream}}");
    assert_eq!(
        fixture.git(&["rev-parse", "--abbrev-ref", upstream_ref.as_str()]),
        format!("origin/{branch}"),
        "Publish Branch should set the upstream"
    );
    fixture.rescan().await;
    wait_for_tracking(&mut fixture, 0, 0).await;
    fixture.wait_for_change_rows(0).await;

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Pull, Push");
    let publish_fetch_before = fixture.finished_jobs("fetch");
    click_menu_entry(&mut fixture, "Fetch");
    wait_for_new_job(&mut fixture, "fetch", publish_fetch_before).await;
    let fetched = format!("refs/remotes/origin/{branch}");
    wait_until_github(&mut fixture, "the remote branch", move |fixture| {
        fixture.ref_exists(&fetched)
    })
    .await;

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Branch");
    let delete_before = fixture.finished_jobs("push");
    click_menu_entry(&mut fixture, "Delete Remote Branch...");
    pick_github(&mut fixture, &format!("origin/{branch}")).await;
    let (title, _) = fixture.wait_for_prompt().await;
    assert!(
        title.contains(&format!("Delete branch \"origin/{branch}\"")),
        "{title}"
    );
    fixture.answer("Delete Remote Branch");
    wait_for_new_job(&mut fixture, "push", delete_before).await;
    assert!(
        !remote_ref_exists(&fixture, "refs/heads", &branch),
        "Delete Remote Branch should remove the branch from the remote"
    );
}

#[gpui::test]
#[ignore = "uses the network; set SCM_TEST_REMOTE and pass --ignored"]
async fn test_github_sync(cx: &mut TestAppContext) {
    let mut fixture = setup_github_fixture(cx).await;
    settle_scan_and_show_panel(&mut fixture).await;
    wait_for_tracking(&mut fixture, 0, 0).await;

    let name = unique_name();
    // A branch without an upstream is published after the question.
    let branch = format!("{name}-sync");
    fixture.track_branch(&branch);
    fixture.wait_for_idle_repository().await;
    fixture.git(&["switch", "--quiet", "-c", branch.as_str()]);
    fixture.rescan().await;
    let branch_ref = format!("refs/heads/{branch}");
    wait_until_github(&mut fixture, "the checked-out branch", {
        let branch_ref = branch_ref.clone();
        move |fixture| fixture.branch_ref().as_deref() == Some(branch_ref.as_str())
    })
    .await;
    let publish_before = fixture.finished_jobs("push");
    click_control(&mut fixture, "scm-sync");
    let (title, _) = fixture.wait_for_prompt().await;
    assert!(
        title.contains(&format!("Publish \"{branch}\" to \"origin\"")),
        "{title}"
    );
    fixture.answer("Sync");
    wait_for_new_job(&mut fixture, "push", publish_before).await;
    assert!(
        remote_ref_exists(&fixture, "refs/heads", &branch),
        "Sync should publish the new branch"
    );
    fixture.rescan().await;
    wait_for_tracking(&mut fixture, 0, 0).await;
    fixture.wait_for_change_rows(0).await;

    fixture.wait_for_idle_repository().await;
    fixture.git(&["switch", "--quiet", "main"]);
    fixture.rescan().await;
    wait_until_github(&mut fixture, "the main checkout", |fixture| {
        fixture.branch_ref().as_deref() == Some("refs/heads/main")
    })
    .await;
    wait_for_tracking(&mut fixture, 0, 0).await;
    // Ahead: Sync pushes the local commit.
    let local_file = format!("{name}-local.txt");
    let local_sha = commit_with_git(&mut fixture, &local_file, "local\n", "local work").await;
    wait_for_tracking(&mut fixture, 1, 0).await;
    fixture.wait_for_change_rows(1).await;
    let ahead_before = fixture.finished_jobs("push");
    click_control(&mut fixture, "scm-sync");
    wait_for_new_job(&mut fixture, "push", ahead_before).await;
    assert_eq!(remote_ref_sha(&fixture, "refs/heads/main"), Some(local_sha));
    fixture.rescan().await;
    wait_for_tracking(&mut fixture, 0, 0).await;
    fixture.wait_for_change_rows(0).await;

    // Behind: Sync pulls the remote commit.
    let remote_file = format!("{name}-remote.txt");
    let remote_sha = fixture.seed_commit_and_push(&remote_file, "remote\n", "remote work");
    let behind_before = fixture.finished_jobs("push");
    click_control(&mut fixture, "scm-sync");
    wait_for_new_job(&mut fixture, "push", behind_before).await;
    let expected = remote_sha.clone();
    wait_until_github(&mut fixture, "the pulled commit", move |fixture| {
        fixture.git(&["rev-parse", "HEAD"]) == expected
    })
    .await;
    fixture.rescan().await;
    wait_for_tracking(&mut fixture, 0, 0).await;
    fixture.wait_for_change_rows(0).await;

    // Both: Sync merges, then pushes the merge commit.
    let remote2_file = format!("{name}-remote2.txt");
    let local2_file = format!("{name}-local2.txt");
    let remote_sha = fixture.seed_commit_and_push(&remote2_file, "remote2\n", "remote work 2");
    let local_sha = commit_with_git(&mut fixture, &local2_file, "local2\n", "local work 2").await;
    let both_before = fixture.finished_jobs("push");
    click_control(&mut fixture, "scm-sync");
    wait_for_new_job(&mut fixture, "push", both_before).await;
    let head = fixture.git(&["rev-parse", "HEAD"]);
    let parents = fixture.git(&["rev-list", "--parents", "-n", "1", "HEAD"]);
    let parents: Vec<&str> = parents.split_whitespace().collect();
    assert_eq!(parents.len(), 3, "Sync should create a merge commit");
    assert!(parents.contains(&remote_sha.as_str()));
    assert!(parents.contains(&local_sha.as_str()));
    assert_eq!(remote_ref_sha(&fixture, "refs/heads/main"), Some(head));
    fixture.rescan().await;
    wait_for_tracking(&mut fixture, 0, 0).await;
    fixture.wait_for_change_rows(0).await;
}

#[gpui::test]
#[ignore = "uses the network; set SCM_TEST_REMOTE and pass --ignored"]
async fn test_github_commit_and_push(cx: &mut TestAppContext) {
    let mut fixture = setup_github_fixture(cx).await;
    settle_scan_and_show_panel(&mut fixture).await;
    wait_for_tracking(&mut fixture, 0, 0).await;

    let file = format!("{}-commit.txt", unique_name());
    stage_new_file(&mut fixture, &file, "committed\n").await;
    fixture.set_message("panel test commit").await;
    open_menu(&mut fixture, "scm-commit-chevron");
    let push_before = fixture.finished_jobs("push");
    click_menu_entry(&mut fixture, "Commit & Push");
    wait_until_github(&mut fixture, "the commit", |fixture| {
        fixture.git(&["log", "-1", "--format=%s"]) == "panel test commit"
    })
    .await;
    wait_for_new_job(&mut fixture, "push", push_before).await;
    let head = fixture.git(&["rev-parse", "HEAD"]);
    assert_eq!(
        remote_ref_sha(&fixture, "refs/heads/main"),
        Some(head),
        "Commit & Push should push the new commit"
    );
    fixture.rescan().await;
    wait_for_tracking(&mut fixture, 0, 0).await;
    fixture.wait_for_change_rows(0).await;
}

#[gpui::test]
#[ignore = "uses the network; set SCM_TEST_REMOTE and pass --ignored"]
async fn test_github_tag_push_and_delete(cx: &mut TestAppContext) {
    let mut fixture = setup_github_fixture(cx).await;
    settle_scan_and_show_panel(&mut fixture).await;

    let name = unique_name();
    let tag = format!("{name}-tag");
    let decoy = format!("{name}-tag-decoy");
    fixture.track_tag(&tag);
    fixture.track_tag(&decoy);

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Tags");
    click_menu_entry(&mut fixture, "Create Tag...");
    fixture.answer_text_prompt(&tag).await;
    let tag_ref = format!("refs/tags/{tag}");
    wait_until_github(&mut fixture, "the created tag", {
        let tag_ref = tag_ref.clone();
        move |fixture| fixture.ref_exists(&tag_ref)
    })
    .await;

    // A second remote tag keeps the one-option picker shortcut from hiding
    // the tag picker.
    let decoy_ref = format!("refs/tags/{decoy}");
    fixture.wait_for_idle_repository().await;
    fixture.git(&["tag", decoy.as_str()]);
    fixture.git(&[
        "push",
        "--quiet",
        "origin",
        tag_ref.as_str(),
        decoy_ref.as_str(),
    ]);
    assert!(
        remote_ref_exists(&fixture, "refs/tags", &tag),
        "the tag should be pushed to the test repository"
    );
    assert!(
        remote_ref_exists(&fixture, "refs/tags", &decoy),
        "the second tag should be pushed to the test repository"
    );

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Tags");
    let delete_before = fixture.finished_jobs("push");
    click_menu_entry(&mut fixture, "Delete Remote Tag...");
    pick_github(&mut fixture, &tag).await;
    let (title, _) = fixture.wait_for_prompt().await;
    assert!(
        title.contains(&format!("Delete tag \"{tag}\" from \"origin\"")),
        "{title}"
    );
    fixture.answer("Delete Remote Tag");
    wait_for_new_job(&mut fixture, "push", delete_before).await;
    assert!(
        !remote_ref_exists(&fixture, "refs/tags", &tag),
        "Delete Remote Tag should remove the tag from the remote"
    );
}

#[gpui::test]
#[ignore = "uses the network; set SCM_TEST_REMOTE and pass --ignored"]
async fn test_github_rejected_push_shows_error_and_keeps_everything(cx: &mut TestAppContext) {
    let mut fixture = setup_github_fixture(cx).await;
    settle_scan_and_show_panel(&mut fixture).await;
    wait_for_tracking(&mut fixture, 0, 0).await;

    let name = unique_name();
    let remote_file = format!("{name}-remote.txt");
    let local_file = format!("{name}-local.txt");
    let remote_sha = fixture.seed_commit_and_push(&remote_file, "remote\n", "remote work");
    let local_sha = commit_with_git(&mut fixture, &local_file, "local\n", "local work").await;

    // Fetch first so the panel knows about both sides of the divergence.
    let fetch_before = fixture.finished_jobs("fetch");
    click_control(&mut fixture, "scm-graph-fetch");
    wait_for_new_job(&mut fixture, "fetch", fetch_before).await;
    wait_for_tracking(&mut fixture, 1, 1).await;
    fixture.wait_for_change_rows(2).await;

    let (toast_slot, _observer) = watch_status_toasts(&mut fixture);
    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Pull, Push");
    let push_before = fixture.finished_jobs("push");
    click_menu_entry(&mut fixture, "Push");
    wait_for_new_job(&mut fixture, "push", push_before).await;

    assert_eq!(
        fixture.git(&["rev-parse", "HEAD"]),
        local_sha,
        "a rejected push must keep the local commit"
    );
    assert_eq!(read_file(&fixture.root, local_file.as_str()), "local\n");
    assert_eq!(
        remote_ref_sha(&fixture, "refs/heads/main"),
        Some(remote_sha),
        "a rejected push must not change the remote branch"
    );
    wait_for_tracking(&mut fixture, 1, 1).await;
    fixture.wait_for_change_rows(2).await;

    // The toast is created directly by the git error, so its View Log action
    // is the only way for a test to read the message the user sees.
    let toast = wait_for_status_toast(&mut fixture, &toast_slot).await;
    let action = fixture
        .cx
        .read(|cx| toast.read(cx).action())
        .expect("the failed push should offer its log");
    let on_click = action
        .on_click
        .expect("the toast action should be clickable");
    fixture.cx.update(|window, cx| on_click(window, cx));
    fixture.cx.run_until_parked();
    fixture.draw();
    let output = output_editor_text(&fixture).expect("View Log should open the push error");
    assert!(
        output.contains("non-fast-forward")
            || output.contains("[rejected]")
            || output.contains("failed to push"),
        "the push error should explain the rejection: {output}"
    );
}

#[gpui::test]
#[ignore = "uses the network; set SCM_TEST_REMOTE and pass --ignored"]
async fn test_github_hover_card_open_on_github_url(cx: &mut TestAppContext) {
    let mut fixture = setup_github_fixture(cx).await;
    settle_scan_and_show_panel(&mut fixture).await;
    register_github_provider(&mut fixture);
    wait_until_github(&mut fixture, "the GitHub remote", |fixture| {
        fixture.cx.read(|cx| {
            fixture
                .repository
                .read(cx)
                .default_remote_url()
                .is_some_and(|url| url.contains("github.com"))
        })
    })
    .await;

    let head = head_oid(&mut fixture);
    let sha = head.to_string();
    let row = leak(format!("scm-graph-commit-{sha}"));
    wait_until_github(&mut fixture, "the head row", move |fixture| {
        maybe_bounds(fixture, row).is_some()
    })
    .await;

    let expected = expected_commit_url(&fixture, &sha);
    for _ in 0..3 {
        show_graph_hover_card(&mut fixture, row).await;
        click_control(&mut fixture, "scm-graph-hover-open-on-host");
        if fixture.cx.opened_url().is_some() {
            break;
        }
    }
    assert_eq!(
        fixture.cx.opened_url(),
        Some(expected),
        "Open on GitHub should open the commit URL"
    );
}

//! Drives the panel's CHANGES actions against real git repositories created in
//! temporary folders, so stash, discard and commit run the production git path.

use super::RemoteOperation;
use super::ScmPanel;
use super::changes::{ChangeGroup, ChangesSection, CommitKind, StashAction};
use super::graph_filter::GraphFilter;
use crate::branch_diff::BranchDiff;
use crate::git_panel::GitPanel;
use ::settings::SettingsStore;
use fs::RealFs;
use git::Oid;
use git::repository::{LogSource, UpstreamTracking, repo_path};
use git::status::{FileStatus, StatusCode};
use gpui::{Entity, TestAppContext, UpdateGlobal, VisualTestContext};
use project::Project;
use project::git_store::diff_buffer_list::DiffBase;
use project::git_store::{GitStore, Repository, RepositoryId};
use serde_json::Value;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::str::FromStr as _;
use std::sync::Arc;
use std::time::Duration;
use theme::LoadThemes;
use util::test::TempTree;
use workspace::{MultiWorkspace, Workspace};

const HOOKS_DIRECTORY: &str = ".git-hooks-disabled";
const WAIT_ATTEMPTS: usize = 600;
const WAIT_INTERVAL: Duration = Duration::from_millis(10);

fn init_test(cx: &mut TestAppContext) {
    zlog::init_test();

    cx.update(|cx| {
        let settings_store = SettingsStore::test(cx);
        cx.set_global(settings_store);
        // The panel's git commands only run hooks in a trusted worktree, and
        // the owner's own repositories are trusted.
        SettingsStore::update_global(cx, |store, cx| {
            store
                .set_user_settings(r#"{"session":{"trust_all_worktrees":true}}"#, cx)
                .expect("the trust settings should load")
        });
        project::trusted_worktrees::init(Default::default(), cx);
        theme_settings::init(LoadThemes::JustBase, cx);
        language_model::init(cx);
        editor::init(cx);
        crate::init(cx);
    });
}

fn git_command(directory: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .current_dir(directory)
        .env("GIT_CONFIG_GLOBAL", "")
        .env("GIT_CONFIG_SYSTEM", "")
        .env("GIT_TERMINAL_PROMPT", "0")
        // Keep `status` from rewriting the index while the panel runs a git job.
        .env("GIT_OPTIONAL_LOCKS", "0");
    command
}

#[allow(clippy::disallowed_methods)]
fn git_output(directory: &Path, arguments: &[&str]) -> String {
    let output = git_command(directory)
        .args(arguments)
        .output()
        .expect("git should start");
    assert!(
        output.status.success(),
        "git {} failed: {}",
        arguments.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .trim_end()
        .to_owned()
}

#[allow(clippy::disallowed_methods)]
fn git_output_allowing_failure(directory: &Path, arguments: &[&str]) -> Output {
    git_command(directory)
        .args(arguments)
        .output()
        .expect("git should start")
}

fn write_file(root: &Path, path: &str, contents: &str) {
    let path = root.join(path);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("the test should create the parent folder");
    }
    std::fs::write(&path, contents).expect("the test should write the file");
}

fn read_file(root: &Path, path: &str) -> String {
    std::fs::read_to_string(root.join(path)).expect("the test file should exist")
}

/// Git briefly removes a file while stashing or popping it, so polling must
/// treat a missing file as "not settled yet".
fn read_file_if_present(root: &Path, path: &str) -> Option<String> {
    match std::fs::read_to_string(root.join(path)) {
        Ok(contents) => Some(contents),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => panic!("could not read {}: {error}", root.join(path).display()),
    }
}

fn configure_repository(root: &Path) {
    std::fs::create_dir(root.join(HOOKS_DIRECTORY))
        .expect("the test should create the disabled hooks folder");
    for (name, value) in [
        ("user.name", "Test User"),
        ("user.email", "test@example.com"),
        ("commit.gpgsign", "false"),
        ("tag.gpgsign", "false"),
        ("core.hooksPath", HOOKS_DIRECTORY),
        ("core.autocrlf", "false"),
        ("status.showUntrackedFiles", "normal"),
        // The owner's global config must not change how the panel's commands behave.
        ("push.default", "simple"),
        ("pull.rebase", "false"),
        ("merge.ff", "true"),
        ("fetch.prune", "false"),
        ("protocol.file.allow", "always"),
    ] {
        git_output(root, &["config", name, value]);
    }
}

struct RealGitFixture {
    project: Entity<Project>,
    panel: Entity<ScmPanel>,
    repository: Entity<Repository>,
    root: PathBuf,
    cx: VisualTestContext,
    // Dropped last so the project's watchers stop before the folder goes away.
    _temp_tree: TempTree,
}

impl RealGitFixture {
    fn changes(&self) -> Entity<ChangesSection> {
        self.cx.read(|cx| self.panel.read(cx).changes.clone())
    }

    fn id(&self) -> RepositoryId {
        self.cx.read(|cx| self.repository.read(cx).id)
    }

    fn git(&self, arguments: &[&str]) -> String {
        git_output(&self.root, arguments)
    }

    fn git_allowing_failure(&self, arguments: &[&str]) -> Output {
        git_output_allowing_failure(&self.root, arguments)
    }

    /// For polling: a stash command that is still running can leave the stash
    /// ref briefly unreadable, which is not a test failure.
    fn stash_entries(&self) -> Vec<String> {
        let output = self.git_allowing_failure(&["stash", "list", "--format=%gd %gs"]);
        if !output.status.success() {
            return Vec::new();
        }
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect()
    }

    fn repository_is_idle(&self) -> bool {
        self.cx
            .read(|cx| self.repository.read(cx).current_job().is_none())
    }

    /// Saves a stash behind the panel's back, then makes the repository see it.
    async fn stash_with_git(&mut self, file: &str, contents: &str, message: &str) {
        self.wait_for_idle_repository().await;
        write_file(&self.root, file, contents);
        self.git(&["stash", "push", "--quiet", "--message", message]);
        self.rescan().await;
    }

    /// Keeps a git command run by the test from fighting a panel git process
    /// for the index lock.
    async fn wait_for_idle_repository(&mut self) {
        self.wait_until("the repository git worker to become idle", |fixture| {
            fixture.repository_is_idle()
        })
        .await;
    }

    async fn rescan(&mut self) {
        self.cx
            .update(|_, cx| GitStore::rescan_after_global_config_write(cx));
        self.cx.run_until_parked();
    }

    fn cached_status(&self, path: &str) -> Option<FileStatus> {
        self.cx.read(|cx| {
            self.repository
                .read(cx)
                .cached_status()
                .find(|entry| entry.repo_path.as_unix_str() == path)
                .map(|entry| entry.status)
        })
    }

    fn cached_stash_count(&self) -> usize {
        self.cx
            .read(|cx| self.repository.read(cx).cached_stash().entries.len())
    }

    fn branch_ref(&self) -> Option<String> {
        self.cx.read(|cx| {
            self.repository
                .read(cx)
                .branch
                .as_ref()
                .map(|branch| branch.ref_name.to_string())
        })
    }

    fn head_sha(&self) -> Option<String> {
        self.cx.read(|cx| {
            self.repository
                .read(cx)
                .head_commit
                .as_ref()
                .map(|commit| commit.sha.to_string())
        })
    }

    fn message_text(&self) -> Option<String> {
        self.cx.read(|cx| {
            self.repository
                .read(cx)
                .commit_message_buffer()
                .map(|buffer| buffer.read(cx).text())
        })
    }

    async fn set_message(&mut self, message: &str) {
        let project = self.project.clone();
        let buffer = self
            .repository
            .update(&mut self.cx, |repository, cx| {
                let project = project.read(cx);
                repository.open_commit_buffer(
                    Some(project.languages().clone()),
                    project.buffer_store().clone(),
                    cx,
                )
            })
            .await
            .expect("the commit buffer should load")
            .expect("the repository should have a commit buffer");
        buffer.update(&mut self.cx, |buffer, cx| {
            buffer.set_text(message.to_owned(), cx);
        });
    }

    fn prompt(&self) -> (String, String) {
        self.cx
            .pending_prompt()
            .expect("a question should be waiting")
    }

    fn answer(&mut self, button: &str) {
        assert!(
            self.cx.has_pending_prompt(),
            "a question should be waiting before answering {button}"
        );
        self.cx.simulate_prompt_answer(button);
    }

    async fn wait_until(&mut self, description: &str, mut done: impl FnMut(&Self) -> bool) {
        for _ in 0..WAIT_ATTEMPTS {
            if done(self) {
                return;
            }
            self.cx.background_executor.timer(WAIT_INTERVAL).await;
            self.cx.run_until_parked();
        }
        panic!("timed out waiting for {description}");
    }

    async fn wait_for_message(&mut self, expected: &str) {
        let expected = expected.to_owned();
        self.wait_until("the commit message", move |fixture| {
            fixture.message_text().as_deref() == Some(expected.as_str())
        })
        .await;
    }

    fn workspace(&self) -> Entity<Workspace> {
        self.cx.read(|cx| {
            self.panel
                .read(cx)
                .workspace
                .upgrade()
                .expect("the workspace should exist")
        })
    }

    fn draw(&mut self) {
        self.cx.update(|window, cx| window.draw(cx).clear(cx));
        self.cx.run_until_parked();
    }

    fn branch_listed(&self, ref_name: &str) -> bool {
        self.cx.read(|cx| {
            self.repository
                .read(cx)
                .branch_list
                .iter()
                .any(|branch| branch.ref_name.as_str() == ref_name)
        })
    }

    fn ref_exists(&self, ref_name: &str) -> bool {
        self.git_allowing_failure(&["rev-parse", "--verify", "--quiet", ref_name])
            .status
            .success()
    }

    fn temp_path(&self, name: &str) -> PathBuf {
        self.root
            .parent()
            .expect("the repository should sit in the temporary folder")
            .join(name)
    }

    fn finished_jobs(&self, description: &str) -> usize {
        self.cx.read(|cx| {
            let value = self.repository.read(cx).job_debug_queue().to_debug_value();
            value["entries"]
                .as_array()
                .map(|entries| {
                    entries
                        .iter()
                        .filter(|entry| {
                            entry["status"] == "Finished"
                                && entry["description"].as_str() == Some(description)
                        })
                        .count()
                })
                .unwrap_or(0)
        })
    }

    fn unfinished_jobs(&self, description: &str) -> usize {
        self.cx.read(|cx| {
            let value = self.repository.read(cx).job_debug_queue().to_debug_value();
            value["entries"]
                .as_array()
                .map(|entries| {
                    entries
                        .iter()
                        .filter(|entry| {
                            (entry["status"] == "Pending" || entry["status"] == "Running")
                                && entry["description"].as_str() == Some(description)
                        })
                        .count()
                })
                .unwrap_or(0)
        })
    }

    /// Waits until one more job named `description` finished and the
    /// repository is idle again.
    async fn wait_for_new_finished_job(&mut self, description: &str) {
        self.wait_for_finished_jobs(description, 1).await;
    }

    /// Waits until `added` more jobs named `description` finished and the
    /// repository is idle again.
    async fn wait_for_finished_jobs(&mut self, description: &str, added: usize) {
        let minimum = self.finished_jobs(description) + added;
        self.wait_for_jobs_at_least(description, minimum).await;
    }

    /// Waits until at least `minimum` jobs named `description` finished and the
    /// repository is idle again. Take the count before triggering the job: a
    /// fast job can finish while the confirming click is still being delivered,
    /// and counting after it would then wait for a job that never comes.
    async fn wait_for_jobs_at_least(&mut self, description: &str, minimum: usize) {
        for _ in 0..WAIT_ATTEMPTS {
            if self.finished_jobs(description) >= minimum && self.repository_is_idle() {
                return;
            }
            self.cx.background_executor.timer(WAIT_INTERVAL).await;
            self.cx.run_until_parked();
        }
        panic!(
            "timed out waiting for at least {minimum} {description} jobs; \
             finished: {}; idle: {}; modal open: {}; prompt pending: {}; jobs: {}",
            self.finished_jobs(description),
            self.repository_is_idle(),
            self.any_modal_open(),
            self.cx.has_pending_prompt(),
            self.recent_jobs(),
        );
    }

    async fn wait_for_prompt(&mut self) -> (String, String) {
        self.wait_until("the question", |fixture| fixture.cx.has_pending_prompt())
            .await;
        self.prompt()
    }

    fn any_modal_open(&mut self) -> bool {
        let panel = self.panel.clone();
        self.cx.update(|window, cx| {
            let Some(workspace) = panel.read(cx).workspace.upgrade() else {
                return false;
            };
            workspace.update(cx, |workspace, cx| workspace.has_active_modal(window, cx))
        })
    }

    fn recent_jobs(&self) -> String {
        self.cx.read(|cx| {
            let repository = self.repository.read(cx);
            let value = repository.job_debug_queue().to_debug_value();
            let summary = value["summary"].to_string();
            let entries = value["entries"].as_array().cloned().unwrap_or_default();
            let tail: Vec<String> = entries
                .iter()
                .rev()
                .take(8)
                .rev()
                .map(|entry| {
                    format!(
                        "{}/{}",
                        entry["description"].as_str().unwrap_or("?"),
                        entry["status"].as_str().unwrap_or("?")
                    )
                })
                .collect();
            format!(
                "{summary} {tail:?} current={:?}",
                repository.current_job().map(|job| job.message.to_string())
            )
        })
    }

    async fn wait_for_modal(&mut self) {
        let panel = self.panel.clone();
        for _ in 0..WAIT_ATTEMPTS {
            self.draw();
            let open = self.cx.update(|window, cx| {
                let Some(workspace) = panel.read(cx).workspace.upgrade() else {
                    return false;
                };
                workspace.update(cx, |workspace, cx| workspace.has_active_modal(window, cx))
            });
            if open {
                return;
            }
            self.cx.background_executor.timer(WAIT_INTERVAL).await;
            self.cx.run_until_parked();
        }
        panic!("a modal should open");
    }

    /// Types into the modal's focused field and confirms it.
    async fn answer_text_prompt(&mut self, text: &str) {
        self.wait_for_modal().await;
        self.cx.background_executor.timer(WAIT_INTERVAL).await;
        self.cx.run_until_parked();
        self.draw();
        self.cx.simulate_input(text);
        self.cx.run_until_parked();
        self.draw();
        self.cx.dispatch_action(menu::Confirm);
        self.cx.run_until_parked();
    }

    async fn wait_for_picker(&mut self) {
        let panel = self.panel.clone();
        let mut opened = false;
        for _ in 0..WAIT_ATTEMPTS {
            self.draw();
            opened |= self.cx.read(|cx| {
                panel.read(cx).workspace.upgrade().is_some_and(|workspace| {
                    workspace
                        .read(cx)
                        .active_modal::<crate::picker_prompt::PickerPrompt>(cx)
                        .is_some()
                })
            });
            if opened {
                break;
            }
            self.cx.background_executor.timer(WAIT_INTERVAL).await;
            self.cx.run_until_parked();
        }
        assert!(
            opened,
            "a picker should open; any modal: {}; jobs: {}",
            self.any_modal_open(),
            self.recent_jobs()
        );
        self.cx.background_executor.timer(WAIT_INTERVAL).await;
        self.cx.run_until_parked();
        self.draw();
    }

    /// Picks the first entry matching `filter`, or the first entry when it is empty.
    async fn pick(&mut self, filter: &str) {
        self.wait_for_picker().await;
        if filter.is_empty() {
            self.cx.dispatch_action(menu::SelectFirst);
        } else {
            self.cx.simulate_input(filter);
            self.cx.run_until_parked();
            self.draw();
            self.cx.dispatch_action(menu::SelectFirst);
        }
        self.cx.run_until_parked();
        self.draw();
        self.cx.dispatch_action(menu::Confirm);
        self.cx.run_until_parked();
    }

    async fn wait_for_git_picker(&mut self) {
        let panel = self.panel.clone();
        self.wait_until("the branch picker", move |fixture| {
            fixture.cx.read(|cx| {
                panel.read(cx).workspace.upgrade().is_some_and(|workspace| {
                    workspace
                        .read(cx)
                        .active_modal::<crate::git_picker::GitPicker>(cx)
                        .is_some()
                })
            })
        })
        .await;
        self.cx.background_executor.timer(WAIT_INTERVAL).await;
        self.cx.run_until_parked();
        self.draw();
    }

    fn graph(&self) -> Option<Entity<crate::git_graph::SidebarGraph>> {
        self.cx.read(|cx| {
            self.panel
                .read(cx)
                .graph
                .as_ref()
                .map(|(_, graph)| graph.clone())
        })
    }

    async fn show_panel(&mut self) {
        let workspace = self.workspace();
        workspace.update_in(&mut self.cx, |workspace, window, cx| {
            workspace.open_panel::<ScmPanel>(window, cx);
        });
        self.cx.run_until_parked();
        for _ in 0..50 {
            self.draw();
            if self.graph().is_some() {
                return;
            }
            self.cx.background_executor.timer(WAIT_INTERVAL).await;
            self.cx.run_until_parked();
        }
        panic!("the shown panel should build a graph");
    }

    fn graph_log_source(&self) -> Option<LogSource> {
        let graph = self.graph()?;
        Some(self.cx.read(|cx| graph.read(cx).log_source(cx)))
    }

    fn graph_has_loaded(&self) -> bool {
        self.graph()
            .is_some_and(|graph| self.cx.read(|cx| graph.read(cx).has_loaded_log(cx)))
    }

    fn graph_shows(&self, sha: &str) -> bool {
        let oid = Oid::from_str(sha).expect("the sha should parse");
        self.graph()
            .is_some_and(|graph| self.cx.read(|cx| graph.read(cx).shows_commit(oid, cx)))
    }

    fn graph_change_rows(&self) -> Option<usize> {
        let graph = self.graph()?;
        Some(self.cx.read(|cx| graph.read(cx).change_row_count()))
    }

    async fn wait_for_change_rows(&mut self, expected: usize) {
        for _ in 0..WAIT_ATTEMPTS {
            self.draw();
            if self.graph_change_rows() == Some(expected) {
                return;
            }
            self.cx.background_executor.timer(WAIT_INTERVAL).await;
            self.cx.run_until_parked();
        }
        panic!("the graph should show {expected} change rows");
    }

    fn tracking(&self) -> Option<git::repository::UpstreamTrackingStatus> {
        self.cx.read(|cx| {
            self.repository
                .read(cx)
                .branch
                .as_ref()
                .and_then(|branch| branch.upstream.as_ref())
                .and_then(|upstream| match &upstream.tracking {
                    UpstreamTracking::Tracked(status) => Some(*status),
                    _ => None,
                })
        })
    }

    async fn branch_diffs(&self) -> Vec<Entity<BranchDiff>> {
        let workspace = self.workspace();
        self.cx
            .read(|cx| workspace.read(cx).items_of_type::<BranchDiff>(cx).collect())
    }

    /// Waits for the open branch diff to list exactly `count` files and
    /// returns their paths and the base ref it compares against.
    async fn wait_for_diff_files(&mut self, count: usize) -> (DiffBase, Vec<String>) {
        for _ in 0..WAIT_ATTEMPTS {
            let diffs = self.branch_diffs().await;
            if let Some(diff) = diffs.first() {
                let base = self.cx.read(|cx| diff.read(cx).diff_base(cx).clone());
                let list = self.cx.read(|cx| diff.read(cx).branch_diff_list(cx));
                let files = self.cx.read(|cx| {
                    list.read(cx).statuses_by_path().map(|statuses| {
                        statuses
                            .iter()
                            .map(|entry| entry.repo_path.as_unix_str().to_owned())
                            .collect::<Vec<_>>()
                    })
                });
                if let Some(files) = files
                    && files.len() == count
                {
                    return (base, files);
                }
            }
            self.cx.background_executor.timer(WAIT_INTERVAL).await;
            self.cx.run_until_parked();
            self.draw();
        }
        panic!("the branch diff should list {count} files");
    }
}

async fn wait_for_repository(
    project: &Entity<Project>,
    cx: &mut TestAppContext,
) -> Entity<Repository> {
    for _ in 0..WAIT_ATTEMPTS {
        let repository = project.read_with(cx, |project, cx| {
            project
                .git_store()
                .read(cx)
                .repositories()
                .values()
                .next()
                .cloned()
        });
        if let Some(repository) = repository {
            return repository;
        }
        cx.background_executor.timer(WAIT_INTERVAL).await;
        cx.run_until_parked();
    }
    panic!("the project should discover the test repository");
}

async fn setup_real_repository(
    cx: &mut TestAppContext,
    repository_folder: &str,
    initial_files: &[(&str, &str)],
) -> RealGitFixture {
    cx.executor().allow_parking();
    init_test(cx);

    let mut repository_tree = serde_json::Map::new();
    repository_tree.insert(".git".to_owned(), serde_json::json!({}));
    let mut root_tree = serde_json::Map::new();
    root_tree.insert(repository_folder.to_owned(), Value::Object(repository_tree));
    let temp_tree = TempTree::new(Value::Object(root_tree));
    let root = temp_tree.path().join(repository_folder);

    configure_repository(&root);
    for (path, contents) in initial_files {
        write_file(&root, path, contents);
    }
    git_output(&root, &["add", "-A"]);
    git_output(&root, &["commit", "--quiet", "-m", "initial commit"]);

    setup_project_and_panel(cx, temp_tree, root, false).await
}

/// The working repository is a clone of a bare remote in the same temporary
/// folder, so fetch, pull and push run against a real remote without a network.
async fn setup_remote_repository(
    cx: &mut TestAppContext,
    initial_files: &[(&str, &str)],
) -> RemoteGitFixture {
    cx.executor().allow_parking();
    init_test(cx);

    let temp_tree = TempTree::new(Value::Object(serde_json::Map::new()));
    let temp_root = temp_tree.path().to_path_buf();
    let remote = temp_root.join("remote.git");
    let remote_text = remote.to_string_lossy().into_owned();
    git_output(
        &temp_root,
        &["init", "--quiet", "--bare", "-b", "main", &remote_text],
    );

    let seed = temp_root.join("seed");
    std::fs::create_dir(&seed).expect("the test should create the seed folder");
    git_output(&seed, &["init", "--quiet", "-b", "main"]);
    configure_repository(&seed);
    for (path, contents) in initial_files {
        write_file(&seed, path, contents);
    }
    git_output(&seed, &["add", "-A"]);
    git_output(&seed, &["commit", "--quiet", "-m", "initial commit"]);
    git_output(&seed, &["remote", "add", "origin", &remote_text]);
    git_output(&seed, &["push", "--quiet", "-u", "origin", "main"]);

    let root = temp_root.join("work");
    let root_text = root.to_string_lossy().into_owned();
    git_output(&temp_root, &["clone", "--quiet", &remote_text, &root_text]);
    configure_repository(&root);

    let fixture = setup_project_and_panel(cx, temp_tree, root, true).await;
    RemoteGitFixture {
        git: fixture,
        remote,
        seed,
    }
}

async fn setup_project_and_panel(
    cx: &mut TestAppContext,
    temp_tree: TempTree,
    root: PathBuf,
    add_git_panel: bool,
) -> RealGitFixture {
    let fs = RealFs::new(None, cx.executor());
    let project = Project::test(fs, [root.as_path()], cx).await;
    let repository = wait_for_repository(&project, cx).await;
    repository.update(cx, |repository, cx| repository.set_as_active_repository(cx));

    let window_handle =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace = window_handle
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .expect("the test workspace should exist");
    let mut cx = VisualTestContext::from_window(window_handle.into(), cx);
    cx.read(|cx| {
        project
            .read(cx)
            .worktrees(cx)
            .next()
            .expect("the project should have a worktree")
            .read(cx)
            .as_local()
            .expect("the worktree should be local")
            .scan_complete()
    })
    .await;
    cx.executor().run_until_parked();

    project.read_with(&cx, |project, _| {
        project.languages().add(Arc::new(language::Language::new(
            language::LanguageConfig {
                name: "Git Commit".into(),
                ..Default::default()
            },
            None,
        )));
    });

    if add_git_panel {
        // The panel runs fetch, pull and push through the Git Panel.
        let git_panel = workspace.update_in(&mut cx, GitPanel::new_test);
        workspace.update_in(&mut cx, |workspace, window, cx| {
            workspace.add_panel(git_panel, window, cx);
        });
    }

    let async_cx = cx.update(|window, cx| window.to_async(cx));
    let panel = ScmPanel::load(workspace.downgrade(), async_cx)
        .await
        .expect("the panel should load");
    cx.run_until_parked();
    workspace.update_in(&mut cx, |workspace, window, cx| {
        workspace.add_panel(panel.clone(), window, cx);
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();

    let mut fixture = RealGitFixture {
        project,
        panel,
        repository,
        root,
        cx,
        _temp_tree: temp_tree,
    };
    fixture
        .wait_until("the checked-out branch", |fixture| {
            fixture.branch_ref().as_deref() == Some("refs/heads/main")
        })
        .await;
    fixture
        .wait_until("the head commit", |fixture| fixture.head_sha().is_some())
        .await;
    fixture
}

/// A fixture whose repository is cloned from a bare remote, plus the seed
/// clone used to make commits on the remote side of the tests.
struct RemoteGitFixture {
    git: RealGitFixture,
    remote: PathBuf,
    seed: PathBuf,
}

impl Deref for RemoteGitFixture {
    type Target = RealGitFixture;

    fn deref(&self) -> &Self::Target {
        &self.git
    }
}

impl DerefMut for RemoteGitFixture {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.git
    }
}

impl RemoteGitFixture {
    fn remote_command(&self, arguments: &[&str]) -> String {
        git_output(&self.remote, arguments)
    }

    fn remote_branch_sha(&self, branch: &str) -> Option<String> {
        bare_branch_sha(&self.remote, branch)
    }

    /// Commits and pushes in the seed clone, as another person would.
    fn commit_and_push_in_seed(&mut self, file: &str, contents: &str, message: &str) -> String {
        write_file(&self.seed, file, contents);
        git_output(&self.seed, &["add", "-A"]);
        git_output(&self.seed, &["commit", "--quiet", "-m", message]);
        git_output(&self.seed, &["push", "--quiet", "origin", "main"]);
        git_output(&self.seed, &["rev-parse", "HEAD"])
    }

    fn local_sha(&self) -> String {
        self.git.git(&["rev-parse", "HEAD"])
    }

    fn seed_sha(&self) -> String {
        git_output(&self.seed, &["rev-parse", "HEAD"])
    }
}

#[gpui::test]
async fn test_commit_commits_only_the_staged_files(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(
        cx,
        "repo",
        &[("tracked.txt", "base\n"), ("other.txt", "base\n")],
    )
    .await;
    write_file(&fixture.root, "tracked.txt", "staged\n");
    write_file(&fixture.root, "other.txt", "unstaged\n");
    fixture.git(&["add", "tracked.txt"]);
    fixture.rescan().await;
    fixture
        .wait_until("both files to have a status", |fixture| {
            fixture.cached_status("tracked.txt") == Some(FileStatus::index(StatusCode::Modified))
                && fixture.cached_status("other.txt")
                    == Some(FileStatus::worktree(StatusCode::Modified))
        })
        .await;

    fixture.set_message("commit only staged").await;
    let changes = fixture.changes();
    let id = fixture.id();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.commit(id, CommitKind::COMMIT, window, cx)
    });
    fixture
        .wait_until("the commit", |fixture| {
            fixture.git(&["rev-list", "--count", "HEAD"]) == "2"
        })
        .await;

    assert_eq!(
        fixture.git(&["log", "-1", "--format=%s"]),
        "commit only staged"
    );
    assert_eq!(
        fixture.git(&["show", "--name-only", "--format=", "HEAD"]),
        "tracked.txt",
        "only the staged file should be committed"
    );
    assert_eq!(
        fixture.git(&["status", "--porcelain"]),
        " M other.txt",
        "the unstaged change should stay in the working tree"
    );
    fixture.wait_for_message("").await;
}

#[gpui::test]
async fn test_commit_with_nothing_staged_asks_then_stages_all(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    write_file(&fixture.root, "tracked.txt", "changed\n");
    write_file(&fixture.root, "new.txt", "new\n");
    fixture.rescan().await;
    fixture
        .wait_until("the changes", |fixture| {
            fixture.cached_status("tracked.txt") == Some(FileStatus::worktree(StatusCode::Modified))
                && fixture.cached_status("new.txt") == Some(FileStatus::Untracked)
        })
        .await;

    fixture.set_message("commit everything").await;
    let changes = fixture.changes();
    let id = fixture.id();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.commit(id, CommitKind::COMMIT, window, cx)
    });
    fixture
        .wait_until("the question", |fixture| fixture.cx.has_pending_prompt())
        .await;
    assert_eq!(
        fixture.prompt().0,
        "There are no staged changes. Stage all 2 files and commit them?"
    );
    fixture.answer("Stage All and Commit");
    fixture
        .wait_until("the commit", |fixture| {
            fixture.git(&["rev-list", "--count", "HEAD"]) == "2"
        })
        .await;

    assert_eq!(
        fixture.git(&["show", "--name-only", "--format=", "HEAD"]),
        "new.txt\ntracked.txt",
        "both changes should be committed"
    );
    assert_eq!(fixture.git(&["status", "--porcelain"]), "");
    fixture.wait_for_message("").await;
}

#[gpui::test]
async fn test_commit_amend_with_and_without_staged_changes(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    write_file(&fixture.root, "tracked.txt", "staged\n");
    fixture.git(&["add", "tracked.txt"]);
    fixture.rescan().await;
    fixture
        .wait_until("the staged change", |fixture| {
            fixture.cached_status("tracked.txt") == Some(FileStatus::index(StatusCode::Modified))
        })
        .await;

    fixture.set_message("amended with staged changes").await;
    let changes = fixture.changes();
    let id = fixture.id();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.commit(id, CommitKind::COMMIT_AMEND, window, cx)
    });
    fixture
        .wait_until("the amend question", |fixture| {
            fixture.cx.has_pending_prompt()
        })
        .await;
    let (title, _) = fixture.prompt();
    assert!(title.contains("Amend the last commit in \"repo\""));
    fixture.answer("Amend Commit");
    fixture
        .wait_until("the amended commit", |fixture| {
            fixture.git(&["log", "-1", "--format=%s"]) == "amended with staged changes"
        })
        .await;
    assert_eq!(
        fixture.git(&["rev-list", "--count", "HEAD"]),
        "1",
        "amending should replace the commit"
    );
    assert_eq!(
        fixture.git(&["show", "HEAD:tracked.txt"]),
        "staged",
        "the staged change should be in the amended commit"
    );
    fixture.wait_for_message("").await;

    write_file(&fixture.root, "tracked.txt", "left in the working tree\n");
    fixture.rescan().await;
    fixture
        .wait_until("the unstaged change", |fixture| {
            fixture.cached_status("tracked.txt") == Some(FileStatus::worktree(StatusCode::Modified))
        })
        .await;
    fixture.set_message("amended message only").await;
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.commit(id, CommitKind::COMMIT_AMEND, window, cx)
    });
    fixture
        .wait_until("the second amend question", |fixture| {
            fixture.cx.has_pending_prompt()
        })
        .await;
    fixture.answer("Amend Commit");
    fixture
        .wait_until("the message-only amend", |fixture| {
            fixture.git(&["log", "-1", "--format=%s"]) == "amended message only"
        })
        .await;

    assert_eq!(
        fixture.git(&["rev-list", "--count", "HEAD"]),
        "1",
        "the message-only amend should keep one commit"
    );
    assert_eq!(
        fixture.git(&["show", "HEAD:tracked.txt"]),
        "staged",
        "the unstaged change should stay out of the amend"
    );
    assert_eq!(fixture.git(&["status", "--porcelain"]), " M tracked.txt");
    fixture.wait_for_message("").await;
}

#[gpui::test]
async fn test_commit_signed_off(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    write_file(&fixture.root, "tracked.txt", "changed\n");
    fixture.git(&["add", "tracked.txt"]);
    fixture.rescan().await;
    fixture
        .wait_until("the staged change", |fixture| {
            fixture.cached_status("tracked.txt") == Some(FileStatus::index(StatusCode::Modified))
        })
        .await;

    fixture.set_message("signed commit").await;
    let changes = fixture.changes();
    let id = fixture.id();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.commit(id, CommitKind::COMMIT_SIGNED_OFF, window, cx)
    });
    fixture
        .wait_until("the signed-off commit", |fixture| {
            fixture.git(&["rev-list", "--count", "HEAD"]) == "2"
        })
        .await;

    assert_eq!(
        fixture.git(&["log", "-1", "--format=%B"]),
        "signed commit\n\nSigned-off-by: Test User <test@example.com>"
    );
    assert!(
        fixture.git(&["status", "--porcelain"]).is_empty(),
        "the working tree should be clean after committing"
    );
}

#[gpui::test]
async fn test_undo_last_commit_keeps_changes_staged_and_restores_message(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    fixture.wait_for_idle_repository().await;
    write_file(&fixture.root, "tracked.txt", "second\n");
    fixture.git(&["add", "tracked.txt"]);
    fixture.git(&["commit", "--quiet", "-m", "second commit"]);
    fixture.rescan().await;
    let head = fixture.git(&["rev-parse", "HEAD"]);
    fixture
        .wait_until("the repository to see the second commit", move |fixture| {
            fixture.head_sha().as_deref() == Some(head.as_str())
        })
        .await;

    let changes = fixture.changes();
    let id = fixture.id();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.undo_last_commit(id, window, cx)
    });
    fixture
        .wait_until("the undo question", |fixture| {
            fixture.cx.has_pending_prompt()
        })
        .await;
    let (title, detail) = fixture.prompt();
    assert_eq!(title, "Undo the last commit in \"repo\"?");
    assert!(detail.contains("second commit"));
    fixture.answer("Undo Commit");
    fixture
        .wait_until("the undo", |fixture| {
            fixture.git(&["log", "-1", "--format=%s"]) == "initial commit"
        })
        .await;

    assert_eq!(
        fixture.git(&["rev-list", "--count", "HEAD"]),
        "1",
        "the last commit should be gone"
    );
    assert_eq!(
        fixture.git(&["status", "--porcelain"]),
        "M  tracked.txt",
        "the undone changes should stay staged"
    );
    assert_eq!(
        fixture.git(&["diff", "--cached", "--name-only"]),
        "tracked.txt"
    );
    fixture.wait_for_message("second commit\n").await;
}

#[gpui::test]
async fn test_undo_last_commit_refuses_when_head_moved_while_asking(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    write_file(&fixture.root, "tracked.txt", "second\n");
    fixture.git(&["add", "tracked.txt"]);
    fixture.git(&["commit", "--quiet", "-m", "second commit"]);
    fixture.rescan().await;
    fixture
        .wait_until("the second commit", |fixture| {
            fixture.head_sha() == Some(fixture.git(&["rev-parse", "HEAD"]))
        })
        .await;

    let changes = fixture.changes();
    let id = fixture.id();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.undo_last_commit(id, window, cx)
    });
    fixture
        .wait_until("the undo question", |fixture| {
            fixture.cx.has_pending_prompt()
        })
        .await;

    write_file(&fixture.root, "tracked.txt", "newer\n");
    fixture.git(&["add", "tracked.txt"]);
    fixture.git(&["commit", "--quiet", "-m", "newer while asking"]);
    let newer_head = fixture.git(&["rev-parse", "HEAD"]);

    fixture.answer("Undo Commit");
    fixture
        .wait_until("the refused undo", |fixture| {
            fixture.git(&["log", "-1", "--format=%s"]) == "newer while asking"
        })
        .await;
    // The refusal is atomic even when the repository has not seen the new commit yet.
    for _ in 0..20 {
        assert_eq!(fixture.git(&["rev-parse", "HEAD"]), newer_head);
        fixture.cx.background_executor.timer(WAIT_INTERVAL).await;
        fixture.cx.run_until_parked();
    }
    assert_eq!(
        fixture.git(&["rev-list", "--count", "HEAD"]),
        "3",
        "the newer commit should not be undone"
    );
    assert_eq!(fixture.git(&["status", "--porcelain"]), "");
}

#[gpui::test]
async fn test_stash_leaves_untracked_files_alone(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    write_file(&fixture.root, "tracked.txt", "changed\n");
    write_file(&fixture.root, "untracked.txt", "untracked\n");
    fixture.rescan().await;
    fixture
        .wait_until("the changes", |fixture| {
            fixture.cached_status("tracked.txt") == Some(FileStatus::worktree(StatusCode::Modified))
                && fixture.cached_status("untracked.txt") == Some(FileStatus::Untracked)
        })
        .await;

    let changes = fixture.changes();
    let id = fixture.id();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.stash_changes(id, false, window, cx)
    });
    fixture
        .wait_until("the stash question", |fixture| {
            fixture.cx.has_pending_prompt()
        })
        .await;
    assert_eq!(fixture.prompt().0, "Stash changes in \"repo\"?");
    fixture.answer("Stash");
    fixture
        .wait_until("the stash", |fixture| {
            fixture.stash_entries().len() == 1
                && read_file_if_present(&fixture.root, "tracked.txt").as_deref() == Some("base\n")
                && fixture.repository_is_idle()
        })
        .await;

    assert_eq!(
        read_file(&fixture.root, "tracked.txt"),
        "base\n",
        "the tracked change should be stashed"
    );
    assert_eq!(
        read_file(&fixture.root, "untracked.txt"),
        "untracked\n",
        "the untracked file should stay"
    );
    assert_eq!(fixture.git(&["status", "--porcelain"]), "?? untracked.txt");
}

#[gpui::test]
async fn test_stash_include_untracked_takes_everything(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    write_file(&fixture.root, "tracked.txt", "changed\n");
    write_file(&fixture.root, "untracked.txt", "untracked\n");
    fixture.rescan().await;
    fixture
        .wait_until("the changes", |fixture| {
            fixture.cached_status("tracked.txt") == Some(FileStatus::worktree(StatusCode::Modified))
                && fixture.cached_status("untracked.txt") == Some(FileStatus::Untracked)
        })
        .await;

    let changes = fixture.changes();
    let id = fixture.id();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.stash_changes(id, true, window, cx)
    });
    fixture
        .wait_until("the stash question", |fixture| {
            fixture.cx.has_pending_prompt()
        })
        .await;
    assert_eq!(
        fixture.prompt().0,
        "Stash changes, including untracked files, in \"repo\"?"
    );
    fixture.answer("Stash");
    fixture
        .wait_until("the stash", |fixture| {
            fixture.stash_entries().len() == 1
                && fixture.git(&["status", "--porcelain"]).is_empty()
                && fixture.repository_is_idle()
        })
        .await;

    assert_eq!(
        fixture.git(&["status", "--porcelain"]),
        "",
        "everything should be stashed"
    );
    assert!(
        !fixture.root.join("untracked.txt").exists(),
        "the untracked file should be in the stash"
    );
    assert_eq!(
        fixture.git(&["ls-tree", "-r", "--name-only", "stash@{0}^3"]),
        "untracked.txt",
        "the untracked file should be in the stash's untracked tree"
    );
}

#[gpui::test]
async fn test_stash_staged_moves_only_the_index(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    write_file(&fixture.root, "tracked.txt", "staged\n");
    fixture.git(&["add", "tracked.txt"]);
    fixture.rescan().await;
    fixture
        .wait_until("the staged change", |fixture| {
            fixture.cached_status("tracked.txt") == Some(FileStatus::index(StatusCode::Modified))
        })
        .await;

    let changes = fixture.changes();
    let id = fixture.id();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.stash_staged_changes(id, window, cx)
    });
    fixture
        .wait_until("the stash question", |fixture| {
            fixture.cx.has_pending_prompt()
        })
        .await;
    assert_eq!(fixture.prompt().0, "Stash staged changes in \"repo\"?");
    fixture.answer("Stash");
    fixture
        .wait_until("the staged stash", |fixture| {
            fixture.stash_entries().len() == 1
                && fixture.git(&["status", "--porcelain"]).is_empty()
                && fixture.repository_is_idle()
        })
        .await;

    assert_eq!(read_file(&fixture.root, "tracked.txt"), "base\n");
    assert_eq!(
        fixture.git(&["status", "--porcelain"]),
        "",
        "the staged change should be stashed and the index restored"
    );
    assert_eq!(
        fixture.git(&["stash", "show", "--name-only", "stash@{0}"]),
        "tracked.txt"
    );
}

#[gpui::test]
async fn test_apply_latest_stash(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    fixture
        .stash_with_git("tracked.txt", "stashed\n", "work one")
        .await;
    fixture
        .wait_until("the repository stash", |fixture| {
            fixture.cached_stash_count() == 1
        })
        .await;

    let changes = fixture.changes();
    let id = fixture.id();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.apply_latest_stash(id, window, cx)
    });
    fixture
        .wait_until("the apply question", |fixture| {
            fixture.cx.has_pending_prompt()
        })
        .await;
    let (title, _) = fixture.prompt();
    assert!(title.contains("Apply latest stash #0"));
    assert!(title.contains("work one"));
    fixture.answer("Apply Stash");
    fixture
        .wait_until("the applied stash", |fixture| {
            read_file_if_present(&fixture.root, "tracked.txt").as_deref() == Some("stashed\n")
                && fixture.stash_entries().len() == 1
                && fixture.repository_is_idle()
        })
        .await;

    assert_eq!(
        fixture.stash_entries().len(),
        1,
        "applying should keep the stash"
    );
    assert_eq!(fixture.git(&["status", "--porcelain"]), " M tracked.txt");
}

#[gpui::test]
async fn test_pop_latest_stash(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    fixture
        .stash_with_git("tracked.txt", "stashed\n", "work one")
        .await;
    fixture
        .wait_until("the repository stash", |fixture| {
            fixture.cached_stash_count() == 1
        })
        .await;

    let changes = fixture.changes();
    let id = fixture.id();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.pop_latest_stash(id, window, cx)
    });
    fixture
        .wait_until("the pop question", |fixture| {
            fixture.cx.has_pending_prompt()
        })
        .await;
    let (title, _) = fixture.prompt();
    assert!(title.contains("Pop latest stash #0"));
    fixture.answer("Pop Stash");
    fixture
        .wait_until("the popped stash", |fixture| {
            read_file_if_present(&fixture.root, "tracked.txt").as_deref() == Some("stashed\n")
                && fixture.stash_entries().is_empty()
                && fixture.repository_is_idle()
        })
        .await;

    assert_eq!(fixture.git(&["stash", "list"]), "");
    assert_eq!(fixture.git(&["status", "--porcelain"]), " M tracked.txt");
}

/// Two stashes are needed for the picker; the older one is chosen with the
/// keyboard so the picked index is not the latest one.
#[gpui::test]
async fn test_apply_chosen_stash(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    fixture
        .stash_with_git("tracked.txt", "older\n", "older work")
        .await;
    fixture
        .stash_with_git("tracked.txt", "newer\n", "newer work")
        .await;
    fixture
        .wait_until("both stashes", |fixture| fixture.cached_stash_count() == 2)
        .await;

    let changes = fixture.changes();
    let id = fixture.id();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.choose_stash(id, StashAction::Apply, window, cx)
    });
    fixture
        .wait_until("the stash picker", |fixture| {
            let workspace = fixture
                .cx
                .read(|cx| fixture.panel.read(cx).workspace.clone());
            workspace.upgrade().is_some_and(|workspace| {
                workspace.read_with(&fixture.cx, |workspace, cx| {
                    workspace
                        .active_modal::<crate::picker_prompt::PickerPrompt>(cx)
                        .is_some()
                })
            })
        })
        .await;
    fixture.cx.background_executor.timer(WAIT_INTERVAL).await;
    fixture.cx.run_until_parked();
    fixture.cx.dispatch_action(menu::SelectNext);
    fixture.cx.dispatch_action(menu::Confirm);
    fixture
        .wait_until("the apply question", |fixture| {
            fixture.cx.has_pending_prompt()
        })
        .await;
    let (title, _) = fixture.prompt();
    assert!(
        title.contains("Apply stash #1"),
        "wrong stash picked: {title}"
    );
    assert!(title.contains("older work"));
    fixture.answer("Apply Stash");
    fixture
        .wait_until("the applied stash", |fixture| {
            read_file_if_present(&fixture.root, "tracked.txt").as_deref() == Some("older\n")
                && fixture.stash_entries().len() == 2
                && fixture.repository_is_idle()
        })
        .await;

    assert_eq!(
        fixture.stash_entries().len(),
        2,
        "applying a chosen stash should keep both stashes"
    );
}

#[gpui::test]
async fn test_pop_chosen_stash(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    fixture
        .stash_with_git("tracked.txt", "older\n", "older work")
        .await;
    fixture
        .stash_with_git("tracked.txt", "newer\n", "newer work")
        .await;
    fixture
        .wait_until("both stashes", |fixture| fixture.cached_stash_count() == 2)
        .await;

    let changes = fixture.changes();
    let id = fixture.id();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.choose_stash(id, StashAction::Pop, window, cx)
    });
    fixture
        .wait_until("the stash picker", |fixture| {
            let workspace = fixture
                .cx
                .read(|cx| fixture.panel.read(cx).workspace.clone());
            workspace.upgrade().is_some_and(|workspace| {
                workspace.read_with(&fixture.cx, |workspace, cx| {
                    workspace
                        .active_modal::<crate::picker_prompt::PickerPrompt>(cx)
                        .is_some()
                })
            })
        })
        .await;
    fixture.cx.background_executor.timer(WAIT_INTERVAL).await;
    fixture.cx.run_until_parked();
    fixture.cx.dispatch_action(menu::SelectNext);
    fixture.cx.dispatch_action(menu::Confirm);
    fixture
        .wait_until("the pop question", |fixture| {
            fixture.cx.has_pending_prompt()
        })
        .await;
    let (title, _) = fixture.prompt();
    assert!(
        title.contains("Pop stash #1"),
        "wrong stash picked: {title}"
    );
    assert!(title.contains("older work"));
    fixture.answer("Pop Stash");
    fixture
        .wait_until("the popped stash", |fixture| {
            read_file_if_present(&fixture.root, "tracked.txt").as_deref() == Some("older\n")
                && fixture.stash_entries().len() == 1
                && fixture.repository_is_idle()
        })
        .await;

    assert!(
        fixture.git(&["stash", "list"]).contains("newer work"),
        "the newer stash should remain"
    );
}

#[gpui::test]
async fn test_drop_one_stash_while_a_newer_stash_is_added(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    fixture
        .stash_with_git("tracked.txt", "older\n", "older work")
        .await;
    fixture
        .wait_until("the stash", |fixture| fixture.cached_stash_count() == 1)
        .await;

    let changes = fixture.changes();
    let id = fixture.id();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.choose_stash(id, StashAction::Drop, window, cx)
    });
    fixture
        .wait_until("the drop question", |fixture| {
            fixture.cx.has_pending_prompt()
        })
        .await;
    let (title, _) = fixture.prompt();
    assert!(title.contains("Drop stash #0"));
    assert!(title.contains("older work"));

    fixture
        .stash_with_git("tracked.txt", "newer\n", "newer work")
        .await;
    fixture.answer("Drop Stash");
    fixture
        .wait_until("the dropped stash", |fixture| {
            stash_entries_are(&fixture, &["newer work"]) && fixture.repository_is_idle()
        })
        .await;

    assert_eq!(
        fixture.git(&["stash", "list"]).lines().count(),
        1,
        "only the stash named in the question should be dropped"
    );
}

fn stash_entries_are(fixture: &RealGitFixture, messages: &[&str]) -> bool {
    let entries = fixture.stash_entries();
    entries.len() == messages.len()
        && messages
            .iter()
            .all(|message| entries.iter().any(|entry| entry.contains(message)))
}

#[gpui::test]
async fn test_drop_all_stashes(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    fixture
        .stash_with_git("tracked.txt", "older\n", "older work")
        .await;
    fixture
        .stash_with_git("tracked.txt", "newer\n", "newer work")
        .await;
    fixture
        .wait_until("both stashes", |fixture| fixture.cached_stash_count() == 2)
        .await;

    let changes = fixture.changes();
    let id = fixture.id();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.drop_all_stashes(id, window, cx)
    });
    fixture
        .wait_until("the drop-all question", |fixture| {
            fixture.cx.has_pending_prompt()
        })
        .await;
    assert_eq!(fixture.prompt().0, "Drop all 2 stashes in \"repo\"?");
    fixture.answer("Drop All Stashes");
    fixture
        .wait_until("the dropped stashes", |fixture| {
            fixture.stash_entries().is_empty() && fixture.repository_is_idle()
        })
        .await;

    assert_eq!(fixture.git(&["stash", "list"]), "");
}

#[gpui::test]
async fn test_discard_tracked_file_restores_it(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    write_file(&fixture.root, "tracked.txt", "changed\n");
    fixture.rescan().await;
    fixture
        .wait_until("the modified status", |fixture| {
            fixture.cached_status("tracked.txt") == Some(FileStatus::worktree(StatusCode::Modified))
        })
        .await;

    let repository = fixture.repository.clone();
    let changes = fixture.changes();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.discard(
            repository,
            repo_path("tracked.txt"),
            ChangeGroup::Changes,
            window,
            cx,
        )
    });
    fixture
        .wait_until("the discard question", |fixture| {
            fixture.cx.has_pending_prompt()
        })
        .await;
    assert_eq!(fixture.prompt().0, "Discard changes to \"tracked.txt\"?");
    fixture.answer("Discard");
    fixture
        .wait_until("the discarded change", |fixture| {
            read_file(&fixture.root, "tracked.txt") == "base\n"
        })
        .await;

    assert_eq!(fixture.git(&["status", "--porcelain"]), "");
}

#[gpui::test]
async fn test_discard_partly_staged_file_keeps_the_staged_part(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    write_file(&fixture.root, "tracked.txt", "staged\n");
    fixture.git(&["add", "tracked.txt"]);
    write_file(&fixture.root, "tracked.txt", "unstaged\n");
    fixture.rescan().await;
    fixture
        .wait_until("the partly staged status", |fixture| {
            fixture.cached_status("tracked.txt")
                == Some(FileStatus::Tracked(git::status::TrackedStatus {
                    index_status: StatusCode::Modified,
                    worktree_status: StatusCode::Modified,
                }))
        })
        .await;

    let repository = fixture.repository.clone();
    let changes = fixture.changes();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.discard(
            repository,
            repo_path("tracked.txt"),
            ChangeGroup::Changes,
            window,
            cx,
        )
    });
    fixture
        .wait_until("the discard question", |fixture| {
            fixture.cx.has_pending_prompt()
        })
        .await;
    fixture.answer("Discard");
    fixture
        .wait_until("the discarded unstaged part", |fixture| {
            read_file(&fixture.root, "tracked.txt") == "staged\n"
        })
        .await;

    assert_eq!(
        fixture.git(&["status", "--porcelain"]),
        "M  tracked.txt",
        "the staged change should stay"
    );
    assert_eq!(fixture.git(&["diff", "--name-only"]), "");
}

#[gpui::test]
async fn test_discard_folder_restores_its_files(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(
        cx,
        "repo",
        &[("dir/one.txt", "one\n"), ("dir/two.txt", "two\n")],
    )
    .await;
    write_file(&fixture.root, "dir/one.txt", "changed one\n");
    write_file(&fixture.root, "dir/two.txt", "changed two\n");
    fixture.rescan().await;
    fixture
        .wait_until("both changes", |fixture| {
            fixture.cached_status("dir/one.txt") == Some(FileStatus::worktree(StatusCode::Modified))
                && fixture.cached_status("dir/two.txt")
                    == Some(FileStatus::worktree(StatusCode::Modified))
        })
        .await;

    let repository = fixture.repository.clone();
    let changes = fixture.changes();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.discard_folder(
            repository,
            ChangeGroup::Changes,
            repo_path("dir"),
            "dir".into(),
            window,
            cx,
        )
    });
    fixture
        .wait_until("the discard folder question", |fixture| {
            fixture.cx.has_pending_prompt()
        })
        .await;
    assert_eq!(fixture.prompt().0, "Discard changes to \"dir\" (2 files)?");
    fixture.answer("Discard");
    fixture
        .wait_until("the discarded folder", |fixture| {
            read_file(&fixture.root, "dir/one.txt") == "one\n"
                && read_file(&fixture.root, "dir/two.txt") == "two\n"
        })
        .await;

    assert_eq!(fixture.git(&["status", "--porcelain"]), "");
}

#[gpui::test]
async fn test_discard_all_changes(cx: &mut TestAppContext) {
    let mut fixture =
        setup_real_repository(cx, "repo", &[("one.txt", "one\n"), ("two.txt", "two\n")]).await;
    write_file(&fixture.root, "one.txt", "changed one\n");
    write_file(&fixture.root, "two.txt", "changed two\n");
    fixture.rescan().await;
    fixture
        .wait_until("both changes", |fixture| {
            fixture.cached_status("one.txt") == Some(FileStatus::worktree(StatusCode::Modified))
                && fixture.cached_status("two.txt")
                    == Some(FileStatus::worktree(StatusCode::Modified))
        })
        .await;

    let changes = fixture.changes();
    let id = fixture.id();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.discard_all_changes(id, window, cx)
    });
    fixture
        .wait_until("the discard all question", |fixture| {
            fixture.cx.has_pending_prompt()
        })
        .await;
    assert_eq!(
        fixture.prompt().0,
        "Discard all changes in \"repo\" (2 files)?"
    );
    fixture.answer("Discard All");
    fixture
        .wait_until("every discarded change", |fixture| {
            read_file(&fixture.root, "one.txt") == "one\n"
                && read_file(&fixture.root, "two.txt") == "two\n"
        })
        .await;

    assert_eq!(fixture.git(&["status", "--porcelain"]), "");
}

#[gpui::test]
async fn test_stage_and_unstage_file_folder_and_everything(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(
        cx,
        "repo",
        &[
            ("one.txt", "one\n"),
            ("two.txt", "two\n"),
            ("dir/inner.txt", "inner\n"),
        ],
    )
    .await;
    write_file(&fixture.root, "one.txt", "changed one\n");
    write_file(&fixture.root, "two.txt", "changed two\n");
    write_file(&fixture.root, "dir/inner.txt", "changed inner\n");
    fixture.rescan().await;
    fixture
        .wait_until("all changes", |fixture| {
            ["one.txt", "two.txt", "dir/inner.txt"]
                .into_iter()
                .all(|path| {
                    fixture.cached_status(path) == Some(FileStatus::worktree(StatusCode::Modified))
                })
        })
        .await;

    let repository = fixture.repository.clone();
    let changes = fixture.changes();
    changes.update(&mut fixture.cx, |changes, cx| {
        changes.set_staged(repository.clone(), vec![repo_path("one.txt")], true, cx)
    });
    fixture
        .wait_until("one staged file", |fixture| {
            fixture.git(&["diff", "--cached", "--name-only"]) == "one.txt"
                && fixture.cached_status("one.txt") == Some(FileStatus::index(StatusCode::Modified))
        })
        .await;

    changes.update(&mut fixture.cx, |changes, cx| {
        changes.set_staged(repository.clone(), vec![repo_path("one.txt")], false, cx)
    });
    fixture
        .wait_until("no staged files", |fixture| {
            fixture.git(&["diff", "--cached", "--name-only"]).is_empty()
                && fixture.cached_status("one.txt")
                    == Some(FileStatus::worktree(StatusCode::Modified))
        })
        .await;

    changes.update(&mut fixture.cx, |changes, cx| {
        changes.set_folder_staged(
            repository.clone(),
            ChangeGroup::Changes,
            repo_path("dir"),
            cx,
        )
    });
    fixture
        .wait_until("the folder staged", |fixture| {
            fixture.git(&["diff", "--cached", "--name-only"]) == "dir/inner.txt"
                && fixture.cached_status("dir/inner.txt")
                    == Some(FileStatus::index(StatusCode::Modified))
        })
        .await;

    changes.update(&mut fixture.cx, |changes, cx| {
        changes.set_folder_staged(
            repository.clone(),
            ChangeGroup::Staged,
            repo_path("dir"),
            cx,
        )
    });
    fixture
        .wait_until("the folder unstaged", |fixture| {
            fixture.git(&["diff", "--cached", "--name-only"]).is_empty()
                && fixture.cached_status("dir/inner.txt")
                    == Some(FileStatus::worktree(StatusCode::Modified))
        })
        .await;

    let id = fixture.id();
    changes.update(&mut fixture.cx, |changes, cx| {
        changes.set_all_staged_for(id, true, cx)
    });
    fixture
        .wait_until("everything staged", |fixture| {
            fixture.git(&["diff", "--cached", "--name-only"]) == "dir/inner.txt\none.txt\ntwo.txt"
                && ["one.txt", "two.txt", "dir/inner.txt"]
                    .into_iter()
                    .all(|path| {
                        fixture.cached_status(path) == Some(FileStatus::index(StatusCode::Modified))
                    })
        })
        .await;

    changes.update(&mut fixture.cx, |changes, cx| {
        changes.set_all_staged_for(id, false, cx)
    });
    fixture
        .wait_until("everything unstaged", |fixture| {
            fixture.git(&["diff", "--cached", "--name-only"]).is_empty()
                && ["one.txt", "two.txt", "dir/inner.txt"]
                    .into_iter()
                    .all(|path| {
                        fixture.cached_status(path)
                            == Some(FileStatus::worktree(StatusCode::Modified))
                    })
        })
        .await;
}

#[gpui::test]
async fn test_changes_list_shows_files_and_status_letters(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(
        cx,
        "repo",
        &[
            ("conflict.txt", "base\n"),
            ("tracked.txt", "base\n"),
            ("deleted.txt", "delete me\n"),
            ("old-name.txt", "rename me\n"),
            ("unmodified.txt", "keep\n"),
        ],
    )
    .await;
    git_output(&fixture.root, &["checkout", "--quiet", "-b", "other"]);
    write_file(&fixture.root, "conflict.txt", "other\n");
    fixture.git(&["commit", "--quiet", "-am", "other side"]);
    git_output(&fixture.root, &["checkout", "--quiet", "main"]);
    write_file(&fixture.root, "conflict.txt", "main\n");
    fixture.git(&["commit", "--quiet", "-am", "main side"]);
    let merge = fixture.git_allowing_failure(&["merge", "other"]);
    assert!(
        !merge.status.success(),
        "the merge should conflict: {}",
        String::from_utf8_lossy(&merge.stderr)
    );

    write_file(&fixture.root, "added.txt", "added\n");
    fixture.git(&["add", "added.txt"]);
    write_file(&fixture.root, "untracked.txt", "untracked\n");
    write_file(&fixture.root, "tracked.txt", "changed\n");
    fixture.git(&["mv", "old-name.txt", "renamed.txt"]);
    fixture.git(&["rm", "--quiet", "deleted.txt"]);
    fixture.rescan().await;

    fixture
        .wait_until("every status", |fixture| {
            fixture.cached_status("added.txt") == Some(FileStatus::index(StatusCode::Added))
                && fixture.cached_status("deleted.txt")
                    == Some(FileStatus::index(StatusCode::Deleted))
                && fixture.cached_status("old-name.txt")
                    == Some(FileStatus::index(StatusCode::Deleted))
                && fixture.cached_status("renamed.txt")
                    == Some(FileStatus::index(StatusCode::Added))
                && fixture.cached_status("tracked.txt")
                    == Some(FileStatus::worktree(StatusCode::Modified))
                && fixture.cached_status("untracked.txt") == Some(FileStatus::Untracked)
                && fixture
                    .cached_status("conflict.txt")
                    .is_some_and(FileStatus::is_conflicted)
        })
        .await;

    let changes = fixture.changes();
    changes.update(&mut fixture.cx, |changes, cx| changes.rebuild_rows(cx));
    let id = fixture.id();
    let rows = changes.read_with(&fixture.cx, |changes, _| changes.file_rows_for_test(id));
    // The shared status scan runs git with --no-renames, so a rename reaches the
    // panel as a deleted old path plus an added new path.
    assert_eq!(
        rows,
        vec![
            (ChangeGroup::Staged, "added.txt".to_owned(), "A"),
            (ChangeGroup::Staged, "deleted.txt".to_owned(), "D"),
            (ChangeGroup::Staged, "old-name.txt".to_owned(), "D"),
            (ChangeGroup::Staged, "renamed.txt".to_owned(), "A"),
            (ChangeGroup::Changes, "conflict.txt".to_owned(), "!"),
            (ChangeGroup::Changes, "tracked.txt".to_owned(), "M"),
            (ChangeGroup::Changes, "untracked.txt".to_owned(), "U"),
        ],
        "the CHANGES list should show each file in its group with its status letter"
    );
    assert!(
        fixture.cached_status("unmodified.txt").is_none(),
        "an unchanged file should not be listed"
    );
}

/// Moving an untracked file to the real Trash cannot be undone in a test, so
/// this one is ignored and runs once by name.
#[gpui::test]
#[ignore]
async fn test_discard_untracked_file_trashes_it(cx: &mut TestAppContext) {
    let mut fixture =
        setup_real_repository(cx, "scm-panel-test", &[("tracked.txt", "base\n")]).await;
    write_file(&fixture.root, "untracked.txt", "tiny\n");
    fixture.rescan().await;
    fixture
        .wait_until("the untracked status", |fixture| {
            fixture.cached_status("untracked.txt") == Some(FileStatus::Untracked)
        })
        .await;
    // Trashing needs the project's worktree to know the file, not just git.
    let project_path = fixture
        .cx
        .read(|cx| {
            fixture
                .repository
                .read(cx)
                .repo_path_to_project_path(&repo_path("untracked.txt"), cx)
        })
        .expect("the untracked file should be in the project");
    fixture
        .wait_until("the project entry", |fixture| {
            fixture.cx.read(|cx| {
                fixture
                    .project
                    .read(cx)
                    .entry_for_path(&project_path, cx)
                    .is_some()
            })
        })
        .await;

    let repository = fixture.repository.clone();
    let changes = fixture.changes();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.discard(
            repository,
            repo_path("untracked.txt"),
            ChangeGroup::Changes,
            window,
            cx,
        )
    });
    fixture
        .wait_until("the trash question", |fixture| {
            fixture.cx.has_pending_prompt()
        })
        .await;
    assert_eq!(fixture.prompt().0, "Trash \"untracked.txt\"?");
    fixture.answer("Trash");
    fixture
        .wait_until("the trashed file", |fixture| {
            !fixture.root.join("untracked.txt").exists()
                && fixture.git(&["status", "--porcelain"]).is_empty()
        })
        .await;
}

fn run_remote_operation(fixture: &mut RealGitFixture, operation: RemoteOperation) {
    let changes = fixture.changes();
    let id = fixture.id();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.run_remote_operation_for(id, operation, window, cx);
    });
    fixture.cx.run_until_parked();
    fixture.draw();
}

/// The commit a branch points at in a bare repository.
fn bare_branch_sha(directory: &Path, branch: &str) -> Option<String> {
    let output = git_output(
        directory,
        &["ls-remote", ".", &format!("refs/heads/{branch}")],
    );
    output.split_whitespace().next().map(str::to_owned)
}

fn sync_repository(fixture: &mut RealGitFixture) {
    let changes = fixture.changes();
    let id = fixture.id();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.sync_repository(id, window, cx);
    });
    fixture.cx.run_until_parked();
    fixture.draw();
}

/// Commits behind the panel's back, then makes the repository see the commit.
async fn commit_with_git(
    fixture: &mut RealGitFixture,
    file: &str,
    contents: &str,
    message: &str,
) -> String {
    fixture.wait_for_idle_repository().await;
    write_file(&fixture.root, file, contents);
    fixture.git(&["add", "-A"]);
    fixture.git(&["commit", "--quiet", "-m", message]);
    fixture.rescan().await;
    let sha = fixture.git(&["rev-parse", "HEAD"]);
    let expected = sha.clone();
    fixture
        .wait_until("the head commit", move |fixture| {
            fixture.head_sha().as_deref() == Some(expected.as_str())
        })
        .await;
    sha
}

#[gpui::test]
async fn test_create_branch_switches_to_the_new_branch(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    fixture.wait_for_idle_repository().await;
    let changes = fixture.changes();
    let id = fixture.id();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.create_branch(id, window, cx)
    });
    fixture.answer_text_prompt("topic").await;
    fixture
        .wait_until("the created branch", |fixture| {
            fixture.git(&["symbolic-ref", "--short", "HEAD"]) == "topic"
        })
        .await;

    assert!(fixture.ref_exists("refs/heads/topic"));
    assert_eq!(
        fixture.git(&["rev-parse", "topic"]),
        fixture.git(&["rev-parse", "HEAD"]),
        "creating a branch should switch to it"
    );
    fixture
        .wait_until("the repository branch", |fixture| {
            fixture.branch_ref().as_deref() == Some("refs/heads/topic")
        })
        .await;
}

#[gpui::test]
async fn test_create_branch_from_a_picked_branch(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    fixture.wait_for_idle_repository().await;
    fixture.git(&["switch", "--quiet", "-c", "base-branch"]);
    write_file(&fixture.root, "base.txt", "base\n");
    fixture.git(&["add", "-A"]);
    fixture.git(&["commit", "--quiet", "-m", "base work"]);
    let base_sha = fixture.git(&["rev-parse", "HEAD"]);
    fixture.git(&["switch", "--quiet", "main"]);
    fixture.rescan().await;

    let changes = fixture.changes();
    let id = fixture.id();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.create_branch_from(id, window, cx)
    });
    fixture.pick("base-branch").await;
    fixture.answer_text_prompt("from-base").await;
    let expected = base_sha.clone();
    fixture
        .wait_until("the branch from the picked base", move |fixture| {
            fixture
                .git_allowing_failure(&["rev-parse", "--verify", "--quiet", "from-base"])
                .status
                .success()
                && fixture.git(&["rev-parse", "from-base"]) == expected
        })
        .await;

    assert_eq!(
        fixture.git(&["symbolic-ref", "--short", "HEAD"]),
        "from-base",
        "the new branch should be checked out"
    );
}

#[gpui::test]
async fn test_switch_branch_through_the_checkout_picker(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    fixture.wait_for_idle_repository().await;
    fixture.git(&["branch", "feature"]);
    fixture.rescan().await;
    fixture
        .wait_until("the feature branch in the list", |fixture| {
            fixture.branch_listed("refs/heads/feature")
        })
        .await;

    let changes = fixture.changes();
    let id = fixture.id();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.checkout_to(id, window, cx)
    });
    fixture.wait_for_git_picker().await;
    for _ in 0..10 {
        fixture.cx.background_executor.timer(WAIT_INTERVAL).await;
        fixture.cx.run_until_parked();
        fixture.draw();
    }
    fixture.cx.simulate_input("feature");
    fixture.cx.run_until_parked();
    fixture.draw();
    fixture.cx.dispatch_action(menu::Confirm);
    fixture
        .wait_until("the switched branch", |fixture| {
            fixture.git(&["symbolic-ref", "--short", "HEAD"]) == "feature"
        })
        .await;

    assert_eq!(
        fixture.git(&["log", "-1", "--format=%s"]),
        "initial commit",
        "switching should not move the branch"
    );
}

#[gpui::test]
async fn test_rename_branch_renames_the_checked_out_branch(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    fixture.wait_for_idle_repository().await;
    let changes = fixture.changes();
    let id = fixture.id();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.rename_branch(id, window, cx)
    });
    fixture.answer_text_prompt("trunk").await;
    fixture
        .wait_until("the renamed branch", |fixture| {
            fixture.git(&["symbolic-ref", "--short", "HEAD"]) == "trunk"
        })
        .await;

    assert!(fixture.ref_exists("refs/heads/trunk"));
    assert!(
        !fixture.ref_exists("refs/heads/main"),
        "the old branch name should be gone"
    );
}

#[gpui::test]
async fn test_delete_a_merged_branch(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    fixture.wait_for_idle_repository().await;
    fixture.git(&["branch", "feature"]);
    fixture.rescan().await;

    let changes = fixture.changes();
    let id = fixture.id();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.delete_branch(id, window, cx)
    });
    let (title, _) = fixture.wait_for_prompt().await;
    assert!(title.contains("Delete branch \"feature\""), "{title}");
    fixture.answer("Delete Branch");
    fixture.wait_for_new_finished_job("delete_branch").await;

    assert!(
        !fixture.ref_exists("refs/heads/feature"),
        "a merged branch should be deleted"
    );
}

#[gpui::test]
async fn test_delete_an_unmerged_branch_is_refused(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    fixture.wait_for_idle_repository().await;
    fixture.git(&["switch", "--quiet", "-c", "feature"]);
    write_file(&fixture.root, "feature.txt", "feature\n");
    fixture.git(&["add", "-A"]);
    fixture.git(&["commit", "--quiet", "-m", "unmerged work"]);
    fixture.git(&["switch", "--quiet", "main"]);
    fixture.rescan().await;
    fixture
        .wait_until("the main checkout", |fixture| {
            fixture.branch_ref().as_deref() == Some("refs/heads/main")
        })
        .await;

    let changes = fixture.changes();
    let id = fixture.id();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.delete_branch(id, window, cx)
    });
    fixture.wait_for_prompt().await;
    fixture.answer("Delete Branch");
    fixture.wait_for_new_finished_job("delete_branch").await;

    assert!(
        fixture.ref_exists("refs/heads/feature"),
        "git refuses to delete a branch with commits no other branch contains"
    );
}

#[gpui::test]
async fn test_merge_fast_forwards(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    fixture.wait_for_idle_repository().await;
    fixture.git(&["switch", "--quiet", "-c", "feature"]);
    write_file(&fixture.root, "feature.txt", "feature\n");
    fixture.git(&["add", "-A"]);
    fixture.git(&["commit", "--quiet", "-m", "feature work"]);
    let feature_sha = fixture.git(&["rev-parse", "HEAD"]);
    fixture.git(&["switch", "--quiet", "main"]);
    fixture.rescan().await;

    let changes = fixture.changes();
    let id = fixture.id();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.merge_branch(id, window, cx)
    });
    let (title, _) = fixture.wait_for_prompt().await;
    assert!(title.contains("Merge \"feature\" into \"main\""), "{title}");
    fixture.answer("Merge");
    fixture.wait_for_new_finished_job("merge").await;
    let expected = feature_sha.clone();
    fixture
        .wait_until("the fast-forwarded merge", move |fixture| {
            fixture.git(&["rev-parse", "HEAD"]) == expected
        })
        .await;

    assert_eq!(fixture.git(&["rev-list", "--count", "HEAD"]), "2");
    assert_eq!(
        fixture
            .git(&["rev-list", "--parents", "-n", "1", "HEAD"])
            .split_whitespace()
            .count(),
        2,
        "a fast-forward keeps one parent"
    );
}

#[gpui::test]
async fn test_merge_creates_a_merge_commit(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    fixture.wait_for_idle_repository().await;
    fixture.git(&["switch", "--quiet", "-c", "feature"]);
    write_file(&fixture.root, "feature.txt", "feature\n");
    fixture.git(&["add", "-A"]);
    fixture.git(&["commit", "--quiet", "-m", "feature work"]);
    fixture.git(&["switch", "--quiet", "main"]);
    write_file(&fixture.root, "main.txt", "main\n");
    fixture.git(&["add", "-A"]);
    fixture.git(&["commit", "--quiet", "-m", "main work"]);
    let main_sha = fixture.git(&["rev-parse", "HEAD"]);
    fixture.rescan().await;
    fixture
        .wait_until("the main head", move |fixture| {
            fixture.head_sha().as_deref() == Some(main_sha.as_str())
                && fixture.branch_ref().as_deref() == Some("refs/heads/main")
        })
        .await;

    let changes = fixture.changes();
    let id = fixture.id();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.merge_branch(id, window, cx)
    });
    fixture.wait_for_prompt().await;
    fixture.answer("Merge");
    fixture.wait_for_new_finished_job("merge").await;
    fixture
        .wait_until("the merge commit", |fixture| {
            fixture
                .git(&["rev-list", "--parents", "-n", "1", "HEAD"])
                .split_whitespace()
                .count()
                == 3
        })
        .await;

    let subjects = fixture.git(&["log", "--format=%s", "-1"]);
    assert!(
        subjects.starts_with("Merge branch '") && subjects.contains("feature"),
        "git should write the merge message, got {subjects}"
    );
}

#[gpui::test]
async fn test_merge_conflict_marks_the_file_conflicted(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("conflict.txt", "base\n")]).await;
    fixture.wait_for_idle_repository().await;
    fixture.git(&["switch", "--quiet", "-c", "feature"]);
    write_file(&fixture.root, "conflict.txt", "feature\n");
    fixture.git(&["commit", "--quiet", "-am", "feature side"]);
    fixture.git(&["switch", "--quiet", "main"]);
    write_file(&fixture.root, "conflict.txt", "main\n");
    fixture.git(&["commit", "--quiet", "-am", "main side"]);
    let main_sha = fixture.git(&["rev-parse", "HEAD"]);
    fixture.rescan().await;
    fixture
        .wait_until("the main head", move |fixture| {
            fixture.head_sha().as_deref() == Some(main_sha.as_str())
                && fixture.branch_ref().as_deref() == Some("refs/heads/main")
        })
        .await;

    let changes = fixture.changes();
    let id = fixture.id();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.merge_branch(id, window, cx)
    });
    fixture.wait_for_prompt().await;
    fixture.answer("Merge");
    fixture.wait_for_new_finished_job("merge").await;
    fixture
        .wait_until("the conflicted file", |fixture| {
            fixture
                .git(&["status", "--porcelain"])
                .lines()
                .any(|line| line.starts_with("UU conflict.txt"))
        })
        .await;
    fixture
        .wait_until("the panel's conflicted status", |fixture| {
            fixture
                .cached_status("conflict.txt")
                .is_some_and(|status| status.is_conflicted())
        })
        .await;

    assert!(fixture.root.join(".git/MERGE_HEAD").exists());
}

#[gpui::test]
async fn test_rebase_replays_the_branch_on_another(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    fixture.wait_for_idle_repository().await;
    fixture.git(&["switch", "--quiet", "-c", "feature"]);
    write_file(&fixture.root, "feature.txt", "feature\n");
    fixture.git(&["add", "-A"]);
    fixture.git(&["commit", "--quiet", "-m", "feature work"]);
    let feature_sha = fixture.git(&["rev-parse", "HEAD"]);
    fixture.git(&["switch", "--quiet", "main"]);
    write_file(&fixture.root, "main.txt", "main\n");
    fixture.git(&["add", "-A"]);
    fixture.git(&["commit", "--quiet", "-m", "main work"]);
    let main_sha = fixture.git(&["rev-parse", "HEAD"]);
    fixture.git(&["switch", "--quiet", "feature"]);
    fixture.rescan().await;
    fixture
        .wait_until("the feature checkout", move |fixture| {
            fixture.branch_ref().as_deref() == Some("refs/heads/feature")
                && fixture.head_sha().as_deref() == Some(feature_sha.as_str())
        })
        .await;

    let changes = fixture.changes();
    let id = fixture.id();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.rebase_branch(id, window, cx)
    });
    let (title, _) = fixture.wait_for_prompt().await;
    assert!(
        title.contains("Rebase \"feature\" onto \"main\""),
        "{title}"
    );
    fixture.answer("Rebase");
    fixture.wait_for_new_finished_job("rebase").await;
    let expected = main_sha.clone();
    fixture
        .wait_until("the rebased commit", move |fixture| {
            fixture.git(&["rev-parse", "HEAD^"]) == expected
        })
        .await;

    assert_eq!(fixture.git(&["log", "-1", "--format=%s"]), "feature work");
    assert_eq!(fixture.git(&["rev-list", "--count", "HEAD"]), "3");
    assert!(fixture.git(&["status", "--porcelain"]).is_empty());
}

#[gpui::test]
async fn test_rebase_conflict_can_be_aborted(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("conflict.txt", "base\n")]).await;
    fixture.wait_for_idle_repository().await;
    fixture.git(&["switch", "--quiet", "-c", "feature"]);
    write_file(&fixture.root, "conflict.txt", "feature\n");
    fixture.git(&["commit", "--quiet", "-am", "feature side"]);
    let feature_sha = fixture.git(&["rev-parse", "HEAD"]);
    fixture.git(&["switch", "--quiet", "main"]);
    write_file(&fixture.root, "conflict.txt", "main\n");
    fixture.git(&["commit", "--quiet", "-am", "main side"]);
    fixture.git(&["switch", "--quiet", "feature"]);
    fixture.rescan().await;
    let feature_head = feature_sha.clone();
    fixture
        .wait_until("the feature checkout", move |fixture| {
            fixture.branch_ref().as_deref() == Some("refs/heads/feature")
                && fixture.head_sha().as_deref() == Some(feature_head.as_str())
        })
        .await;

    let changes = fixture.changes();
    let id = fixture.id();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.rebase_branch(id, window, cx)
    });
    fixture.wait_for_prompt().await;
    fixture.answer("Rebase");
    fixture.wait_for_new_finished_job("rebase").await;
    fixture
        .wait_until("the conflicted rebase", |fixture| {
            fixture.root.join(".git/rebase-merge").exists()
                && fixture
                    .git(&["status", "--porcelain"])
                    .lines()
                    .any(|line| line.starts_with("UU conflict.txt"))
        })
        .await;

    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.abort_rebase(id, window, cx)
    });
    let (title, _) = fixture.wait_for_prompt().await;
    assert!(title.contains("Abort the rebase in \"repo\""), "{title}");
    fixture.answer("Abort Rebase");
    fixture.wait_for_new_finished_job("abort rebase").await;
    let expected = feature_sha.clone();
    fixture
        .wait_until("the aborted rebase", move |fixture| {
            !fixture.root.join(".git/rebase-merge").exists()
                && fixture.git(&["rev-parse", "HEAD"]) == expected
                && fixture.git(&["status", "--porcelain"]).is_empty()
        })
        .await;
}

#[gpui::test]
async fn test_create_and_delete_a_tag(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    fixture.wait_for_idle_repository().await;
    let head = fixture.git(&["rev-parse", "HEAD"]);
    let changes = fixture.changes();
    let id = fixture.id();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.create_tag(id, window, cx)
    });
    fixture.answer_text_prompt("v1").await;
    fixture.wait_for_new_finished_job("create_ref").await;
    assert_eq!(fixture.git(&["rev-parse", "v1"]), head);

    fixture.git(&["tag", "v2"]);
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.delete_tag(id, window, cx)
    });
    fixture.pick("v2").await;
    let (title, _) = fixture.wait_for_prompt().await;
    assert!(title.contains("Delete tag \"v2\""), "{title}");
    fixture.answer("Delete Tag");
    fixture.wait_for_new_finished_job("edit_ref").await;

    assert!(fixture.ref_exists("refs/tags/v1"));
    assert!(
        !fixture.ref_exists("refs/tags/v2"),
        "the deleted tag should be gone"
    );
}

#[gpui::test]
async fn test_delete_a_tag_on_the_remote(cx: &mut TestAppContext) {
    let mut fixture = setup_remote_repository(cx, &[("tracked.txt", "base\n")]).await;
    fixture.wait_for_idle_repository().await;
    fixture.git(&["tag", "v1"]);
    fixture.git(&["push", "--quiet", "origin", "v1"]);

    let changes = fixture.changes();
    let id = fixture.id();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.delete_remote_tag(id, window, cx)
    });
    let (title, _) = fixture.wait_for_prompt().await;
    assert!(
        title.contains("Delete tag \"v1\" from \"origin\""),
        "{title}"
    );
    fixture.answer("Delete Remote Tag");
    fixture.wait_for_new_finished_job("push").await;

    assert_eq!(
        fixture.remote_command(&["tag", "--list"]),
        "",
        "the tag should be gone from the remote"
    );
    assert!(
        fixture.ref_exists("refs/tags/v1"),
        "the local tag should stay"
    );
}

#[gpui::test]
async fn test_add_and_remove_a_remote(cx: &mut TestAppContext) {
    let mut fixture = setup_remote_repository(cx, &[("tracked.txt", "base\n")]).await;
    fixture.wait_for_idle_repository().await;
    let second = fixture.temp_path("second.git");
    let second_text = second.to_string_lossy().into_owned();
    git_output(
        &fixture.root,
        &["init", "--quiet", "--bare", "-b", "main", &second_text],
    );

    let changes = fixture.changes();
    let id = fixture.id();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.add_remote(id, window, cx)
    });
    fixture.answer_text_prompt("fork").await;
    fixture.answer_text_prompt(&second_text).await;
    fixture.wait_for_new_finished_job("create_remote").await;
    assert_eq!(fixture.git(&["remote", "get-url", "fork"]), second_text);

    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.remove_remote(id, window, cx)
    });
    fixture.pick("fork").await;
    let (title, _) = fixture.wait_for_prompt().await;
    assert!(title.contains("Remove remote \"fork\""), "{title}");
    fixture.answer("Remove Remote");
    fixture.wait_for_new_finished_job("remove_remote").await;

    assert!(
        !fixture
            .git(&["remote"])
            .lines()
            .any(|remote| remote == "fork"),
        "the removed remote should be gone"
    );
}

#[gpui::test]
async fn test_publish_a_branch(cx: &mut TestAppContext) {
    let mut fixture = setup_remote_repository(cx, &[("tracked.txt", "base\n")]).await;
    fixture.wait_for_idle_repository().await;
    fixture.git(&["switch", "--quiet", "-c", "topic"]);
    fixture.rescan().await;
    fixture
        .wait_until("the topic checkout", |fixture| {
            fixture.branch_ref().as_deref() == Some("refs/heads/topic")
        })
        .await;
    let local = fixture.local_sha();

    let changes = fixture.changes();
    let id = fixture.id();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.publish_branch(id, window, cx)
    });
    fixture.wait_for_new_finished_job("push").await;
    let remote = fixture.remote.clone();
    let expected = local.clone();
    fixture
        .wait_until("the published branch", move |_fixture| {
            bare_branch_sha(&remote, "topic").as_deref() == Some(expected.as_str())
        })
        .await;

    assert_eq!(
        fixture.git(&["rev-parse", "--abbrev-ref", "topic@{upstream}"]),
        "origin/topic",
        "publishing should set the upstream"
    );
}

#[gpui::test]
async fn test_pull_fast_forwards(cx: &mut TestAppContext) {
    let mut fixture = setup_remote_repository(cx, &[("tracked.txt", "base\n")]).await;
    let remote_sha = fixture.commit_and_push_in_seed("remote.txt", "remote\n", "remote work");
    let expected = remote_sha.clone();

    run_remote_operation(&mut fixture, RemoteOperation::Pull);
    fixture.wait_for_new_finished_job("pull").await;
    fixture
        .wait_until("the pulled commit", move |fixture| {
            fixture.git(&["rev-parse", "HEAD"]) == expected
        })
        .await;

    assert_eq!(fixture.git(&["log", "-1", "--format=%s"]), "remote work");
}

#[gpui::test]
async fn test_pull_rebase_replays_the_local_commit(cx: &mut TestAppContext) {
    let mut fixture = setup_remote_repository(cx, &[("tracked.txt", "base\n")]).await;
    let remote_sha = fixture.commit_and_push_in_seed("remote.txt", "remote\n", "remote work");
    commit_with_git(&mut fixture, "local.txt", "local\n", "local work").await;

    run_remote_operation(&mut fixture, RemoteOperation::PullRebase);
    fixture.wait_for_new_finished_job("pull").await;
    let expected = remote_sha.clone();
    fixture
        .wait_until("the rebased local commit", move |fixture| {
            fixture.git(&["log", "-1", "--format=%s"]) == "local work"
                && fixture.git(&["rev-parse", "HEAD^"]) == expected
        })
        .await;

    assert!(fixture.git(&["status", "--porcelain"]).is_empty());
    assert_eq!(fixture.git(&["rev-list", "--count", "HEAD"]), "3");
}

#[gpui::test]
async fn test_pull_from_a_picked_remote(cx: &mut TestAppContext) {
    let mut fixture = setup_remote_repository(cx, &[("tracked.txt", "base\n")]).await;
    let fork = fixture.temp_path("fork.git");
    let fork_text = fork.to_string_lossy().into_owned();
    git_output(
        &fixture.root,
        &["init", "--quiet", "--bare", "-b", "main", &fork_text],
    );
    fixture.wait_for_idle_repository().await;
    fixture.git(&["remote", "add", "fork", &fork_text]);
    git_output(&fixture.seed, &["remote", "add", "fork", &fork_text]);
    write_file(&fixture.seed, "fork.txt", "fork\n");
    git_output(&fixture.seed, &["add", "-A"]);
    git_output(&fixture.seed, &["commit", "--quiet", "-m", "fork work"]);
    git_output(&fixture.seed, &["push", "--quiet", "fork", "main"]);
    let fork_sha = git_output(&fixture.seed, &["rev-parse", "HEAD"]);
    fixture.rescan().await;

    let changes = fixture.changes();
    let id = fixture.id();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.pull_from(id, window, cx)
    });
    fixture.pick("fork").await;
    fixture.wait_for_new_finished_job("pull").await;
    let expected = fork_sha.clone();
    fixture
        .wait_until("the pulled fork commit", move |fixture| {
            fixture.git(&["rev-parse", "HEAD"]) == expected
        })
        .await;

    assert_eq!(fixture.git(&["log", "-1", "--format=%s"]), "fork work");
}

#[gpui::test]
async fn test_push_updates_the_remote(cx: &mut TestAppContext) {
    let mut fixture = setup_remote_repository(cx, &[("tracked.txt", "base\n")]).await;
    let local = commit_with_git(&mut fixture, "local.txt", "local\n", "local work").await;

    run_remote_operation(&mut fixture, RemoteOperation::Push);
    fixture.wait_for_new_finished_job("push").await;
    let remote = fixture.remote.clone();
    let expected = local.clone();
    fixture
        .wait_until("the pushed commit", move |_fixture| {
            bare_branch_sha(&remote, "main").as_deref() == Some(expected.as_str())
        })
        .await;

    assert_eq!(fixture.remote_branch_sha("main"), Some(local));
}

#[gpui::test]
async fn test_push_to_a_picked_remote(cx: &mut TestAppContext) {
    let mut fixture = setup_remote_repository(cx, &[("tracked.txt", "base\n")]).await;
    let fork = fixture.temp_path("fork.git");
    let fork_text = fork.to_string_lossy().into_owned();
    git_output(
        &fixture.root,
        &["init", "--quiet", "--bare", "-b", "main", &fork_text],
    );
    fixture.wait_for_idle_repository().await;
    fixture.git(&["remote", "add", "fork", &fork_text]);
    let origin_before = fixture
        .remote_branch_sha("main")
        .expect("origin should have main");
    let local = commit_with_git(&mut fixture, "local.txt", "local\n", "local work").await;
    fixture.rescan().await;

    let changes = fixture.changes();
    let id = fixture.id();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.push_to(id, window, cx)
    });
    fixture.pick("fork").await;
    fixture.wait_for_new_finished_job("push").await;
    let expected = local.clone();
    fixture
        .wait_until("the fork's commit", move |_fixture| {
            bare_branch_sha(&fork, "main").as_deref() == Some(expected.as_str())
        })
        .await;

    assert_eq!(
        fixture.remote_branch_sha("main"),
        Some(origin_before),
        "pushing to the picked remote must not update the original"
    );
    assert_eq!(
        fixture.git(&["rev-parse", "--abbrev-ref", "main@{upstream}"]),
        "origin/main",
        "pushing to another remote should leave the upstream alone"
    );
}

#[gpui::test]
async fn test_fetch_updates_the_remote_branch(cx: &mut TestAppContext) {
    let mut fixture = setup_remote_repository(cx, &[("tracked.txt", "base\n")]).await;
    let remote_sha = fixture.commit_and_push_in_seed("remote.txt", "remote\n", "remote work");
    let expected = remote_sha.clone();

    run_remote_operation(&mut fixture, RemoteOperation::Fetch);
    fixture.wait_for_new_finished_job("fetch").await;
    fixture
        .wait_until("the fetched remote branch", move |fixture| {
            fixture.git(&["rev-parse", "refs/remotes/origin/main"]) == expected
        })
        .await;
    fixture
        .wait_until("the incoming count", |fixture| {
            fixture
                .tracking()
                .is_some_and(|tracking| tracking.ahead == 0 && tracking.behind == 1)
        })
        .await;

    assert_eq!(
        fixture.git(&["log", "-1", "--format=%s"]),
        "initial commit",
        "fetch must not move the local branch"
    );
}

#[gpui::test]
async fn test_fetch_prune_drops_the_deleted_remote_branch(cx: &mut TestAppContext) {
    let mut fixture = setup_remote_repository(cx, &[("tracked.txt", "base\n")]).await;
    git_output(&fixture.seed, &["switch", "--quiet", "-c", "gone"]);
    write_file(&fixture.seed, "gone.txt", "gone\n");
    git_output(&fixture.seed, &["add", "-A"]);
    git_output(&fixture.seed, &["commit", "--quiet", "-m", "gone work"]);
    git_output(&fixture.seed, &["push", "--quiet", "-u", "origin", "gone"]);
    git_output(&fixture.seed, &["switch", "--quiet", "main"]);

    run_remote_operation(&mut fixture, RemoteOperation::Fetch);
    fixture.wait_for_new_finished_job("fetch").await;
    fixture
        .wait_until("the fetched branch", |fixture| {
            fixture.ref_exists("refs/remotes/origin/gone")
        })
        .await;

    git_output(
        &fixture.seed,
        &["push", "--quiet", "origin", "--delete", "gone"],
    );
    let changes = fixture.changes();
    let id = fixture.id();
    changes.update(&mut fixture.cx, |changes, cx| changes.fetch_prune(id, cx));
    fixture.wait_for_new_finished_job("fetch").await;
    fixture
        .wait_until("the pruned branch", |fixture| {
            !fixture.ref_exists("refs/remotes/origin/gone")
        })
        .await;
}

#[gpui::test]
async fn test_delete_a_remote_branch(cx: &mut TestAppContext) {
    let mut fixture = setup_remote_repository(cx, &[("tracked.txt", "base\n")]).await;
    git_output(&fixture.seed, &["switch", "--quiet", "-c", "feature"]);
    write_file(&fixture.seed, "feature.txt", "feature\n");
    git_output(&fixture.seed, &["add", "-A"]);
    git_output(&fixture.seed, &["commit", "--quiet", "-m", "feature work"]);
    git_output(
        &fixture.seed,
        &["push", "--quiet", "-u", "origin", "feature"],
    );
    git_output(&fixture.seed, &["switch", "--quiet", "main"]);

    run_remote_operation(&mut fixture, RemoteOperation::Fetch);
    fixture.wait_for_new_finished_job("fetch").await;
    fixture
        .wait_until("the fetched branch", |fixture| {
            fixture.ref_exists("refs/remotes/origin/feature")
        })
        .await;
    fixture.rescan().await;

    let changes = fixture.changes();
    let id = fixture.id();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.delete_remote_branch(id, window, cx)
    });
    fixture.pick("origin/feature").await;
    let (title, _) = fixture.wait_for_prompt().await;
    assert!(
        title.contains("Delete branch \"origin/feature\" from \"origin\""),
        "{title}"
    );
    fixture.answer("Delete Remote Branch");
    fixture.wait_for_new_finished_job("push").await;

    assert_eq!(
        fixture.remote_command(&["branch", "--list", "feature"]),
        "",
        "the branch should be deleted on the remote"
    );
}

#[gpui::test]
async fn test_sync_in_step_does_nothing(cx: &mut TestAppContext) {
    let mut fixture = setup_remote_repository(cx, &[("tracked.txt", "base\n")]).await;
    fixture
        .wait_until("the tracked upstream", |fixture| {
            fixture.tracking().is_some()
        })
        .await;
    let before = fixture.seed_sha();

    sync_repository(&mut fixture);
    fixture.wait_for_new_finished_job("push").await;

    assert_eq!(
        fixture.git(&["rev-parse", "HEAD"]),
        before,
        "in step, sync should leave the local branch alone"
    );
    assert_eq!(fixture.remote_branch_sha("main"), Some(before));
    assert!(!fixture.cx.has_pending_prompt());
}

#[gpui::test]
async fn test_sync_ahead_pushes(cx: &mut TestAppContext) {
    let mut fixture = setup_remote_repository(cx, &[("tracked.txt", "base\n")]).await;
    let local = commit_with_git(&mut fixture, "local.txt", "local\n", "local work").await;

    sync_repository(&mut fixture);
    fixture.wait_for_new_finished_job("push").await;
    let remote = fixture.remote.clone();
    let expected = local.clone();
    fixture
        .wait_until("the pushed commit", move |_fixture| {
            bare_branch_sha(&remote, "main").as_deref() == Some(expected.as_str())
        })
        .await;

    assert_eq!(fixture.git(&["rev-parse", "HEAD"]), local);
}

#[gpui::test]
async fn test_sync_behind_pulls(cx: &mut TestAppContext) {
    let mut fixture = setup_remote_repository(cx, &[("tracked.txt", "base\n")]).await;
    let remote_sha = fixture.commit_and_push_in_seed("remote.txt", "remote\n", "remote work");

    sync_repository(&mut fixture);
    fixture.wait_for_new_finished_job("push").await;
    let expected = remote_sha.clone();
    fixture
        .wait_until("the pulled commit", move |fixture| {
            fixture.git(&["rev-parse", "HEAD"]) == expected
        })
        .await;

    assert_eq!(fixture.git(&["log", "-1", "--format=%s"]), "remote work");
}

#[gpui::test]
async fn test_sync_both_pulls_then_pushes(cx: &mut TestAppContext) {
    let mut fixture = setup_remote_repository(cx, &[("tracked.txt", "base\n")]).await;
    let remote_sha = fixture.commit_and_push_in_seed("remote.txt", "remote\n", "remote work");
    let local_sha = commit_with_git(&mut fixture, "local.txt", "local\n", "local work").await;

    sync_repository(&mut fixture);
    fixture.wait_for_new_finished_job("push").await;
    let remote = fixture.remote.clone();
    fixture
        .wait_until("the merged and pushed head", move |fixture| {
            let head = fixture.git(&["rev-parse", "HEAD"]);
            bare_branch_sha(&remote, "main") == Some(head)
        })
        .await;

    let parents = fixture.git(&["rev-list", "--parents", "-n", "1", "HEAD"]);
    let parents: Vec<&str> = parents.split_whitespace().collect();
    assert_eq!(parents.len(), 3, "the pull should create a merge commit");
    assert!(parents.contains(&remote_sha.as_str()));
    assert!(parents.contains(&local_sha.as_str()));
}

#[gpui::test]
async fn test_sync_publishes_a_new_branch(cx: &mut TestAppContext) {
    let mut fixture = setup_remote_repository(cx, &[("tracked.txt", "base\n")]).await;
    fixture.wait_for_idle_repository().await;
    fixture.git(&["switch", "--quiet", "-c", "topic"]);
    fixture.rescan().await;
    fixture
        .wait_until("the topic checkout", |fixture| {
            fixture.branch_ref().as_deref() == Some("refs/heads/topic")
        })
        .await;

    sync_repository(&mut fixture);
    let (title, _) = fixture.wait_for_prompt().await;
    assert!(title.contains("Publish \"topic\" to \"origin\""), "{title}");
    fixture.answer("Sync");
    fixture.wait_for_new_finished_job("push").await;
    let remote = fixture.remote.clone();
    fixture
        .wait_until("the published branch", move |fixture| {
            let head = fixture.git(&["rev-parse", "HEAD"]);
            bare_branch_sha(&remote, "topic") == Some(head)
        })
        .await;

    assert_eq!(
        fixture.git(&["rev-parse", "--abbrev-ref", "topic@{upstream}"]),
        "origin/topic"
    );
}

#[gpui::test]
async fn test_sync_follows_remote_push_default(cx: &mut TestAppContext) {
    let mut fixture = setup_remote_repository(cx, &[("tracked.txt", "base\n")]).await;
    let fork = fixture.temp_path("fork.git");
    let fork_text = fork.to_string_lossy().into_owned();
    git_output(
        &fixture.root,
        &["init", "--quiet", "--bare", "-b", "main", &fork_text],
    );
    fixture.wait_for_idle_repository().await;
    fixture.git(&["remote", "add", "fork", &fork_text]);
    fixture.git(&["config", "remote.pushDefault", "fork"]);
    let local = commit_with_git(&mut fixture, "local.txt", "local\n", "local work").await;
    let origin_before = fixture
        .remote_branch_sha("main")
        .expect("origin should have main");

    sync_repository(&mut fixture);
    fixture.pick("fork").await;
    let (title, _) = fixture.wait_for_prompt().await;
    assert!(title.contains("Push \"main\" to \"fork\""), "{title}");
    fixture.answer("Sync");
    fixture.wait_for_new_finished_job("push").await;
    let expected = local.clone();
    fixture
        .wait_until("the fork's commit", move |_fixture| {
            bare_branch_sha(&fork, "main").as_deref() == Some(expected.as_str())
        })
        .await;

    assert_eq!(
        fixture.remote_branch_sha("main"),
        Some(origin_before),
        "sync must never push to the original remote when a push default names the fork"
    );
}

#[gpui::test]
async fn test_commit_and_push_pushes_the_commit(cx: &mut TestAppContext) {
    let mut fixture = setup_remote_repository(cx, &[("tracked.txt", "base\n")]).await;
    fixture.wait_for_idle_repository().await;
    write_file(&fixture.root, "tracked.txt", "changed\n");
    fixture.git(&["add", "tracked.txt"]);
    fixture.rescan().await;
    fixture
        .wait_until("the staged change", |fixture| {
            fixture.cached_status("tracked.txt") == Some(FileStatus::index(StatusCode::Modified))
        })
        .await;
    fixture.set_message("commit and push").await;

    let changes = fixture.changes();
    let id = fixture.id();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.commit(id, CommitKind::COMMIT_AND_PUSH, window, cx)
    });
    fixture
        .wait_until("the commit", |fixture| {
            fixture.git(&["rev-list", "--count", "HEAD"]) == "2"
        })
        .await;
    fixture.wait_for_new_finished_job("push").await;
    let remote = fixture.remote.clone();
    let head = fixture.git(&["rev-parse", "HEAD"]);
    let expected = head.clone();
    fixture
        .wait_until("the pushed commit", move |_fixture| {
            bare_branch_sha(&remote, "main").as_deref() == Some(expected.as_str())
        })
        .await;

    assert_eq!(
        fixture.git(&["log", "-1", "--format=%s"]),
        "commit and push"
    );
}

#[cfg(unix)]
#[gpui::test]
async fn test_commit_and_push_does_not_push_a_failed_commit(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;

    let mut fixture = setup_remote_repository(cx, &[("tracked.txt", "base\n")]).await;
    fixture.wait_for_idle_repository().await;
    let hooks = fixture.root.join("failing-hooks");
    std::fs::create_dir(&hooks).expect("the test should create the hooks folder");
    let hook = hooks.join("pre-commit");
    write_file(&hooks, "pre-commit", "#!/bin/sh\nexit 1\n");
    let mut permissions = std::fs::metadata(&hook)
        .expect("the hook should exist")
        .permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&hook, permissions).expect("the hook should be executable");
    let hooks_text = hooks.to_string_lossy().into_owned();
    fixture.git(&["config", "core.hooksPath", &hooks_text]);

    write_file(&fixture.root, "tracked.txt", "changed\n");
    fixture.git(&["add", "tracked.txt"]);
    fixture.rescan().await;
    fixture
        .wait_until("the staged change", |fixture| {
            fixture.cached_status("tracked.txt") == Some(FileStatus::index(StatusCode::Modified))
        })
        .await;
    fixture.set_message("failing commit").await;

    let local_before = fixture.local_sha();
    let remote_before = fixture
        .remote_branch_sha("main")
        .expect("origin should have main");
    let changes = fixture.changes();
    let id = fixture.id();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.commit(id, CommitKind::COMMIT_AND_PUSH, window, cx)
    });
    fixture.wait_for_new_finished_job("commit").await;
    // Restoring the message happens after the job result, which can take
    // longer when many tests run at once.
    for _ in 0..WAIT_ATTEMPTS {
        if fixture.message_text().as_deref() == Some("failing commit") {
            break;
        }
        fixture.cx.background_executor.timer(WAIT_INTERVAL).await;
        fixture.cx.run_until_parked();
        fixture.draw();
    }

    assert_eq!(
        fixture.git(&["rev-list", "--count", "HEAD"]),
        "1",
        "the failing hook should stop the commit"
    );
    assert_eq!(fixture.git(&["rev-parse", "HEAD"]), local_before);
    assert_eq!(
        fixture.remote_branch_sha("main"),
        Some(remote_before),
        "nothing should be pushed after a failed commit"
    );
    assert!(
        !fixture.cx.has_pending_prompt(),
        "a failed commit should not ask to push"
    );
    assert_eq!(
        fixture.message_text().as_deref(),
        Some("failing commit"),
        "the message should stay for the user to retry; jobs: {}; prompt: {}",
        fixture.recent_jobs(),
        fixture.cx.has_pending_prompt()
    );
}

#[gpui::test]
async fn test_delete_worktree_refuses_uncommitted_changes(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    fixture.wait_for_idle_repository().await;
    let worktree = fixture.temp_path("wt-uncommitted");
    let worktree_text = worktree.to_string_lossy().into_owned();
    fixture.git(&["worktree", "add", "--detach", &worktree_text, "HEAD"]);
    write_file(&worktree, "dirty.txt", "dirty\n");

    let changes = fixture.changes();
    let id = fixture.id();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.delete_worktree(id, window, cx)
    });
    fixture.wait_for_new_finished_job("check worktree").await;
    fixture.draw();

    assert!(
        !fixture.cx.has_pending_prompt(),
        "the worktree should not reach the delete question"
    );
    assert!(
        worktree.exists(),
        "a worktree with uncommitted changes must not be deleted"
    );
    assert!(
        fixture
            .git(&["worktree", "list"])
            .contains("wt-uncommitted"),
        "git should still track the worktree"
    );
}

#[gpui::test]
async fn test_delete_worktree_refuses_a_detached_commit_on_no_branch(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    fixture.wait_for_idle_repository().await;
    let worktree = fixture.temp_path("wt-detached");
    let worktree_text = worktree.to_string_lossy().into_owned();
    fixture.git(&["worktree", "add", "--detach", &worktree_text, "HEAD"]);
    write_file(&worktree, "detached.txt", "detached\n");
    git_output(&worktree, &["add", "-A"]);
    git_output(&worktree, &["commit", "--quiet", "-m", "detached work"]);
    let sha = git_output(&worktree, &["rev-parse", "HEAD"]);
    assert_eq!(
        fixture.git(&["branch", "--all", "--contains", &sha]),
        "",
        "the fixture commit should be on no branch"
    );

    let changes = fixture.changes();
    let id = fixture.id();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.delete_worktree(id, window, cx)
    });
    fixture.wait_for_finished_jobs("check worktree", 2).await;
    fixture.draw();

    assert!(
        !fixture.cx.has_pending_prompt(),
        "the worktree should not reach the delete question"
    );
    assert!(
        worktree.exists(),
        "a worktree with commits on no branch must not be deleted"
    );
}

/// Moving the worktree to the real Trash cannot be undone, so this test is
/// ignored and runs once by name.
#[gpui::test]
#[ignore]
async fn test_delete_worktree_moves_it_to_the_trash(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    fixture.wait_for_idle_repository().await;
    let worktree = fixture.temp_path("scm-panel-test");
    let worktree_text = worktree.to_string_lossy().into_owned();
    fixture.git(&[
        "worktree",
        "add",
        "--quiet",
        "-b",
        "wt-branch",
        &worktree_text,
        "main",
    ]);

    let changes = fixture.changes();
    let id = fixture.id();
    changes.update_in(&mut fixture.cx, |changes, window, cx| {
        changes.delete_worktree(id, window, cx)
    });
    let (title, _) = fixture.wait_for_prompt().await;
    assert!(title.contains("Delete worktree"), "{title}");
    fixture.answer("Delete Worktree");
    fixture.wait_for_new_finished_job("delete worktree").await;
    for _ in 0..100 {
        if !worktree.exists()
            && !fixture
                .git(&["worktree", "list"])
                .contains("scm-panel-test")
        {
            return;
        }
        fixture.cx.background_executor.timer(WAIT_INTERVAL).await;
        fixture.cx.run_until_parked();
        fixture.draw();
    }
    panic!("the worktree should be moved to the trash and removed from git");
}

#[gpui::test]
async fn test_graph_all_auto_and_picked_branches(cx: &mut TestAppContext) {
    let mut fixture = setup_remote_repository(cx, &[("tracked.txt", "base\n")]).await;
    fixture.wait_for_idle_repository().await;
    fixture.git(&["switch", "--quiet", "-c", "feature"]);
    write_file(&fixture.root, "feature.txt", "feature\n");
    fixture.git(&["add", "-A"]);
    fixture.git(&["commit", "--quiet", "-m", "feature work"]);
    let feature_sha = fixture.git(&["rev-parse", "HEAD"]);
    fixture.git(&["switch", "--quiet", "main"]);
    write_file(&fixture.root, "main.txt", "main\n");
    fixture.git(&["add", "-A"]);
    fixture.git(&["commit", "--quiet", "-m", "main work"]);
    let main_sha = fixture.git(&["rev-parse", "HEAD"]);
    fixture.git(&["push", "--quiet", "origin", "main"]);
    fixture.rescan().await;
    fixture
        .wait_until("both branches in the list", |fixture| {
            fixture.branch_listed("refs/heads/main") && fixture.branch_listed("refs/heads/feature")
        })
        .await;
    fixture.show_panel().await;

    fixture
        .wait_until("the full graph", |fixture| {
            fixture.graph_has_loaded()
                && fixture.graph_shows(&main_sha)
                && fixture.graph_shows(&feature_sha)
        })
        .await;
    assert_eq!(fixture.graph_log_source(), Some(LogSource::All));

    let panel = fixture.panel.clone();
    panel.update(&mut fixture.cx, |panel, cx| {
        panel.apply_graph_filter(GraphFilter::Auto, cx);
    });
    let expected_main = main_sha.clone();
    let hidden_feature = feature_sha.clone();
    fixture
        .wait_until("the auto graph", move |fixture| {
            fixture.graph_has_loaded()
                && fixture.graph_shows(&expected_main)
                && !fixture.graph_shows(&hidden_feature)
        })
        .await;
    assert_eq!(
        fixture.graph_log_source(),
        Some(LogSource::Refs(vec![
            "refs/heads/main".into(),
            "refs/remotes/origin/main".into(),
        ])),
        "Auto should follow the checked out branch and its upstream"
    );

    let panel = fixture.panel.clone();
    panel.update(&mut fixture.cx, |panel, cx| {
        panel.apply_graph_filter(GraphFilter::Refs(vec!["refs/heads/feature".into()]), cx);
    });
    let shown_feature = feature_sha.clone();
    let hidden_main = main_sha.clone();
    fixture
        .wait_until("the picked branch graph", move |fixture| {
            fixture.graph_has_loaded()
                && fixture.graph_shows(&shown_feature)
                && !fixture.graph_shows(&hidden_main)
        })
        .await;
    assert_eq!(
        fixture.graph_log_source(),
        Some(LogSource::Refs(vec!["refs/heads/feature".into()]))
    );
}

#[gpui::test]
async fn test_graph_incoming_and_outgoing_rows(cx: &mut TestAppContext) {
    let mut fixture = setup_remote_repository(cx, &[("tracked.txt", "base\n")]).await;
    fixture
        .wait_until("the tracked upstream", |fixture| {
            fixture.tracking().is_some()
        })
        .await;
    // The repository keeps its cached graph data from the initial scan until a
    // later scan lets a fetch invalidate it, so settle one scan first.
    fixture.rescan().await;
    fixture
        .wait_until("the repository to leave its initial scan", |fixture| {
            fixture
                .cx
                .read(|cx| fixture.repository.read(cx).scan_id > 2)
        })
        .await;
    fixture.show_panel().await;
    fixture.wait_for_change_rows(0).await;

    let remote_sha = fixture.commit_and_push_in_seed("remote.txt", "remote\n", "remote work");
    run_remote_operation(&mut fixture, RemoteOperation::Fetch);
    fixture.wait_for_new_finished_job("fetch").await;
    fixture
        .wait_until("the incoming commits", |fixture| {
            fixture
                .tracking()
                .is_some_and(|tracking| tracking.ahead == 0 && tracking.behind == 1)
        })
        .await;
    fixture.wait_for_change_rows(1).await;

    run_remote_operation(&mut fixture, RemoteOperation::Pull);
    fixture.wait_for_new_finished_job("pull").await;
    let expected = remote_sha.clone();
    fixture
        .wait_until("the pulled commit", move |fixture| {
            fixture.git(&["rev-parse", "HEAD"]) == expected
        })
        .await;
    fixture.rescan().await;
    fixture
        .wait_until("the pulled branch status", |fixture| {
            fixture
                .tracking()
                .is_some_and(|tracking| tracking.ahead == 0 && tracking.behind == 0)
        })
        .await;
    fixture.wait_for_change_rows(0).await;

    let local = commit_with_git(&mut fixture, "local.txt", "local\n", "local work").await;
    fixture
        .wait_until("the outgoing commit", |fixture| {
            fixture
                .tracking()
                .is_some_and(|tracking| tracking.ahead == 1 && tracking.behind == 0)
        })
        .await;
    fixture.wait_for_change_rows(1).await;

    run_remote_operation(&mut fixture, RemoteOperation::Push);
    fixture.wait_for_new_finished_job("push").await;
    fixture.rescan().await;
    fixture
        .wait_until("the pushed branch status", |fixture| {
            fixture
                .tracking()
                .is_some_and(|tracking| tracking.ahead == 0 && tracking.behind == 0)
        })
        .await;
    fixture.wait_for_change_rows(0).await;

    assert_eq!(
        fixture.remote_branch_sha("main"),
        Some(local),
        "the pushed commit should be on the remote"
    );
}

#[gpui::test]
async fn test_review_branch_lists_the_default_branch_files(cx: &mut TestAppContext) {
    let mut fixture = setup_remote_repository(cx, &[("tracked.txt", "base\n")]).await;
    commit_with_git(&mut fixture, "main-only.txt", "main\n", "main work").await;

    let panel = fixture.panel.clone();
    panel.update_in(&mut fixture.cx, |panel, window, cx| {
        panel.review_branch(window, cx);
    });
    let (base, files) = fixture.wait_for_diff_files(1).await;

    assert_eq!(
        base,
        DiffBase::Merge {
            base_ref: "origin/main".into(),
        },
        "the default branch should be the diff base"
    );
    assert_eq!(files, vec!["main-only.txt".to_owned()]);
}

#[gpui::test]
async fn test_review_branch_lists_the_feature_branch_files(cx: &mut TestAppContext) {
    let mut fixture = setup_remote_repository(cx, &[("tracked.txt", "base\n")]).await;
    fixture.wait_for_idle_repository().await;
    fixture.git(&["switch", "--quiet", "-c", "feature"]);
    write_file(&fixture.root, "feature.txt", "feature\n");
    fixture.git(&["add", "-A"]);
    fixture.git(&["commit", "--quiet", "-m", "feature work"]);
    fixture.rescan().await;
    fixture
        .wait_until("the feature checkout", |fixture| {
            fixture.branch_ref().as_deref() == Some("refs/heads/feature")
        })
        .await;

    let panel = fixture.panel.clone();
    panel.update_in(&mut fixture.cx, |panel, window, cx| {
        panel.review_branch(window, cx);
    });
    let (base, files) = fixture.wait_for_diff_files(1).await;

    assert_eq!(
        base,
        DiffBase::Merge {
            base_ref: "origin/main".into(),
        }
    );
    assert_eq!(files, vec!["feature.txt".to_owned()]);
}

#[cfg(test)]
#[path = "click_tests.rs"]
mod click_tests;

#[cfg(test)]
#[path = "github_tests.rs"]
mod github_tests;

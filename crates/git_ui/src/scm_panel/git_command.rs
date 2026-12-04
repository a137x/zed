//! Runs read-only git commands that the Repository API does not expose.

use std::path::PathBuf;

use anyhow::{Context as _, anyhow};
use gpui::{App, BackgroundExecutor, Entity, Task, WeakEntity};
use project::git_store::Repository;
use util::command::new_command;
use workspace::Workspace;

use crate::git_panel::show_error_toast;

/// Runs `arguments` and returns git's standard output. Failures are reported
/// as a toast and yield `None`.
pub(super) fn capture_git(
    workspace: WeakEntity<Workspace>,
    repository: Entity<Repository>,
    operation: &'static str,
    arguments: Vec<String>,
    cx: &mut App,
) -> Task<Option<String>> {
    let output = execute_for(repository, &arguments, cx);
    cx.spawn(async move |cx| match output.await {
        Ok(output) => Some(output),
        Err(error) => {
            if let Some(workspace) = workspace.upgrade() {
                cx.update(|cx| show_error_toast(workspace, operation, error, cx));
            }
            None
        }
    })
}

/// Runs `arguments` without showing a toast on failure, for background reads
/// whose caller can decide whether the error is worth reporting.
pub(super) fn capture_git_result(
    repository: Entity<Repository>,
    arguments: Vec<String>,
    cx: &mut App,
) -> Task<anyhow::Result<String>> {
    execute_for(repository, &arguments, cx)
}

fn execute_for(
    repository: Entity<Repository>,
    arguments: &[String],
    cx: &mut App,
) -> Task<anyhow::Result<String>> {
    let work_directory = repository
        .read(cx)
        .work_directory_abs_path
        .as_ref()
        .to_path_buf();
    execute(
        work_directory,
        arguments.to_vec(),
        cx.background_executor().clone(),
    )
}

fn execute(
    work_directory: PathBuf,
    arguments: Vec<String>,
    background_executor: BackgroundExecutor,
) -> Task<anyhow::Result<String>> {
    background_executor.spawn(async move {
        let output = new_command("git")
            .current_dir(&work_directory)
            .env("GIT_TERMINAL_PROMPT", "0")
            .args(&arguments)
            .output()
            .await
            .with_context(|| format!("failed to run git {}", arguments.join(" ")))?;
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if output.status.success() {
            return Ok(stdout);
        }
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        let message = match (stdout.is_empty(), stderr.is_empty()) {
            (true, true) => format!("git {} exited with {}", arguments.join(" "), output.status),
            (false, true) => stdout,
            (true, false) => stderr,
            // Merges and rebases put their conflict list on stdout and the
            // summary on stderr; both matter to the user.
            (false, false) => format!("{stderr}\n{stdout}"),
        };
        Err(anyhow!(message))
    })
}

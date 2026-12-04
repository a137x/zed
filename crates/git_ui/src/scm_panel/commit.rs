use super::RemoteOperation;
use super::changes::{ChangesSection, CommitKind, CommitMode};
use super::head_check::HeadCheck;
use anyhow::anyhow;
use git::repository::CommitOptions;
use gpui::Context;
use gpui::Entity;
use gpui::Focusable;
use gpui::PromptLevel;
use gpui::TaskExt;
use gpui::Window;
use language::Buffer;
use project::git_store::{Repository, RepositoryId};
use util::ResultExt as _;

const COMMIT_HEAD_CHANGED_MESSAGE: &str =
    "The branch or last commit changed while you were deciding. Nothing was committed.";

impl ChangesSection {
    pub(super) fn commit(
        &mut self,
        id: RepositoryId,
        kind: CommitKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.repository(id, cx) else {
            return;
        };
        if self.committing_repositories.contains(&id) {
            return;
        }

        let (has_staged, has_conflicts, stage_paths) = {
            let repository = repository.read(cx);
            let mut has_staged = false;
            let mut has_conflicts = false;
            let mut stage_paths = Vec::new();
            for entry in repository
                .cached_status()
                .filter(|entry| !entry.status.is_ignored())
            {
                if entry.status.is_conflicted() {
                    has_conflicts = true;
                    continue;
                }
                if entry.status.staging().has_staged() {
                    has_staged = true;
                }
                if entry.status.staging().has_unstaged() {
                    stage_paths.push(entry.repo_path);
                }
            }
            (has_staged, has_conflicts, stage_paths)
        };
        if has_conflicts {
            let error =
                anyhow!("There are still conflicts. You must stage these before committing.");
            self.show_error("commit", error, cx);
            return;
        }
        if kind.mode == CommitMode::StagedOnly && !has_staged {
            self.show_notice("There are no staged changes to commit.", cx);
            return;
        }
        if !kind.amend && !has_staged && stage_paths.is_empty() {
            self.show_notice("There are no changes to commit.", cx);
            return;
        }
        let Some(message_buffer) = repository.read(cx).commit_message_buffer().cloned() else {
            self.open_commit_message_editor(id, window, cx);
            return;
        };
        let message = message_buffer.read(cx).text();
        if message.trim().is_empty() {
            self.open_commit_message_editor(id, window, cx);
            return;
        }

        let name = repository.read(cx).display_name();
        let head = if kind.amend {
            let Some(head) = repository.read(cx).head_commit.clone() else {
                self.show_notice("There is no commit to amend.", cx);
                return;
            };
            Some((HeadCheck::capture(repository.read(cx)), head))
        } else {
            None
        };
        let stage_question = if kind.mode == CommitMode::Default && !kind.amend && !has_staged {
            Some(format!(
                "There are no staged changes. Stage all {} files and commit them?",
                stage_paths.len()
            ))
        } else {
            None
        };
        let stage_answer = stage_question.map(|question| {
            window.prompt(
                PromptLevel::Warning,
                &question,
                None,
                &["Stage All and Commit", "Cancel"],
                cx,
            )
        });

        repository.update(cx, |repository, cx| repository.set_as_active_repository(cx));
        self.committing_repositories.insert(id);
        cx.notify();

        let options = CommitOptions {
            amend: kind.amend,
            signoff: kind.signoff,
            allow_empty: false,
            no_verify: false,
        };
        let askpass = self.askpass_delegate("git commit", window, cx);
        let workspace = self.workspace.clone();
        let scm_panel = self.scm_panel.clone();

        cx.spawn_in(window, async move |this, cx| {
            let result = async {
                if let Some(stage_answer) = stage_answer
                    && !matches!(stage_answer.await, Ok(0))
                {
                    return anyhow::Ok(());
                }

                if let Some((head_check, head)) = head {
                    let pushed = repository
                        .update(cx, |repository, _| repository.check_for_pushed_commits())
                        .await;
                    let pushed_to = match pushed {
                        Ok(Ok(branches)) => branches,
                        Ok(Err(error)) => {
                            Self::show_error_in(&this, "commit", error, cx);
                            return anyhow::Ok(());
                        }
                        Err(_) => {
                            let error =
                                anyhow!("The repository stopped responding during the push check.");
                            Self::show_error_in(&this, "commit", error, cx);
                            return anyhow::Ok(());
                        }
                    };
                    let subject = head.message.lines().next().unwrap_or_default().trim();
                    let mut detail = format!("The commit \"{subject}\" will be amended.");
                    if !pushed_to.is_empty() {
                        let names = pushed_to
                            .iter()
                            .map(|name| name.as_ref())
                            .collect::<Vec<_>>()
                            .join(", ");
                        detail.push_str(&format!(" It was already pushed to {names}."));
                    }
                    let prompt = cx.update(|window, cx| {
                        window.prompt(
                            PromptLevel::Warning,
                            &format!("Amend the last commit in \"{name}\"?"),
                            Some(&detail),
                            &["Amend Commit", "Cancel"],
                            cx,
                        )
                    })?;
                    if !matches!(prompt.await, Ok(0)) {
                        return anyhow::Ok(());
                    }
                    let unchanged = repository
                        .read_with(cx, |repository, _| head_check.is_unchanged(repository));
                    if !unchanged {
                        super::branch::show_head_changed_toast(
                            &workspace,
                            COMMIT_HEAD_CHANGED_MESSAGE,
                            cx,
                        );
                        return anyhow::Ok(());
                    }
                }

                let stage_all = match kind.mode {
                    CommitMode::StagedOnly => false,
                    CommitMode::All => true,
                    CommitMode::Default => !kind.amend && !has_staged,
                };
                if stage_all {
                    let stage = repository.update(cx, |repository, cx| {
                        repository.stage_entries(stage_paths, cx)
                    });
                    if let Err(error) = stage.await {
                        Self::show_error_in(&this, "add", error, cx);
                        return anyhow::Ok(());
                    }
                }

                let commit = repository.update(cx, |repository, cx| {
                    repository.commit(message.into(), None, options, askpass, cx)
                });
                match commit.await {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => {
                        Self::show_error_in(&this, "commit", error, cx);
                        Self::keep_failed_commit_message(&repository, &message_buffer, cx);
                        return anyhow::Ok(());
                    }
                    Err(_) => {
                        let error = anyhow!("The repository stopped responding during the commit.");
                        Self::show_error_in(&this, "commit", error, cx);
                        Self::keep_failed_commit_message(&repository, &message_buffer, cx);
                        return anyhow::Ok(());
                    }
                }

                if let Some(buffer) = repository.read_with(cx, |repository, _| {
                    repository.commit_message_buffer().cloned()
                }) {
                    buffer.update(cx, |buffer, cx| buffer.set_text(String::new(), cx));
                }

                if kind.push_after_commit {
                    cx.update(|window, cx| {
                        if let Some(scm_panel) = scm_panel.upgrade() {
                            scm_panel.update(cx, |scm_panel, cx| {
                                scm_panel.run_remote_operation(
                                    repository,
                                    RemoteOperation::Push,
                                    window,
                                    cx,
                                );
                            });
                        }
                    })?;
                }

                anyhow::Ok(())
            }
            .await;

            this.update(cx, |this, cx| {
                this.committing_repositories.remove(&id);
                cx.notify();
            })
            .log_err();
            result
        })
        .detach_and_log_err(cx);
    }

    /// Another `open_commit_buffer` call can replace the repository's buffer
    /// after this commit captured its message from the previous one. Put the
    /// message back so a failed commit does not lose what the user typed.
    fn keep_failed_commit_message<C: gpui::AppContext>(
        repository: &Entity<Repository>,
        message_buffer: &Entity<Buffer>,
        cx: &mut C,
    ) {
        let message = cx.read_entity(message_buffer, |buffer, _| buffer.text());
        if message.trim().is_empty() {
            return;
        }
        let current_buffer = cx.read_entity(repository, |repository, _| {
            repository.commit_message_buffer().cloned()
        });
        if let Some(current_buffer) = current_buffer
            && current_buffer != *message_buffer
            && cx.read_entity(&current_buffer, |buffer, _| buffer.text().trim().is_empty())
        {
            cx.update_entity(&current_buffer, |buffer, cx| {
                buffer.set_text(message, cx);
            });
        }
    }

    fn open_commit_message_editor(
        &mut self,
        id: RepositoryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.expanded_repositories.insert(id) {
            self.failed_commit_editors.remove(&id);
            self.rebuild_rows(cx);
        }
        if let Some(editor) = self.commit_editors.get(&id).cloned() {
            let focus_handle = editor.read(cx).focus_handle(cx);
            window.focus(&focus_handle, cx);
        } else {
            self.failed_commit_editors.remove(&id);
            self.focus_commit_editors.insert(id);
            self.ensure_commit_editor(id, window, cx);
        }
        cx.notify();
    }

    pub(super) fn commit_from_repository_row(
        &mut self,
        id: RepositoryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.repository(id, cx) else {
            return;
        };
        let message_is_empty = repository
            .read(cx)
            .commit_message_buffer()
            .map(|buffer| buffer.read(cx).text().trim().is_empty())
            .unwrap_or(true);
        if !message_is_empty {
            self.commit(id, CommitKind::COMMIT, window, cx);
            return;
        }
        if self.expanded_repositories.insert(id) {
            self.failed_commit_editors.remove(&id);
            self.rebuild_rows(cx);
        }
        if !self.commit_editors.contains_key(&id) {
            self.focus_commit_editors.insert(id);
        }
        self.ensure_commit_editor(id, window, cx);
        if let Some(editor) = self.commit_editors.get(&id).cloned() {
            self.focus_commit_editors.remove(&id);
            let focus_handle = editor.read(cx).focus_handle(cx);
            window.focus(&focus_handle, cx);
        }
        cx.notify();
    }
}

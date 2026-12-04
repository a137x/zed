use super::changes::{ChangesSection, local_tag_names, remote_tag_names};
use super::head_check::HeadCheck;
use crate::picker_prompt;
use anyhow::anyhow;
use git::repository::ResetMode;
use gpui::AsyncWindowContext;
use gpui::Context;
use gpui::Entity;
use gpui::PromptLevel;
use gpui::SharedString;
use gpui::TaskExt;
use gpui::WeakEntity;
use gpui::Window;
use gpui::rems;
use project::git_store::CommitDataState;
use project::git_store::Repository;
use project::git_store::RepositoryId;
use std::str::FromStr as _;
use workspace::Toast;
use workspace::Workspace;
use workspace::notifications::NotificationId;

const UNDO_HEAD_CHANGED_MESSAGE: &str =
    "The branch or last commit changed while you were deciding. The commit was not undone.";
const MERGE_HEAD_CHANGED_MESSAGE: &str =
    "The branch or last commit changed while you were deciding. Nothing was merged.";
const REBASE_HEAD_CHANGED_MESSAGE: &str =
    "The branch or last commit changed while you were deciding. Nothing was rebased.";

impl ChangesSection {
    pub(super) fn undo_last_commit(
        &mut self,
        id: RepositoryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.repository(id, cx) else {
            return;
        };
        let Some(head) = repository.read(cx).head_commit.clone() else {
            return;
        };
        let Some(head_oid) = git::Oid::from_str(&head.sha).ok() else {
            return;
        };
        let head_check = HeadCheck::capture(repository.read(cx));
        let name = repository.read(cx).display_name();
        let message = head.message;
        let project = self.project.clone();
        let is_local = self.commands_available(cx);
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |this, cx| {
            let commit_data = repository.update(cx, |repository, cx| {
                repository.fetch_commit_data(head_oid, true, cx).clone()
            });
            let parents = match commit_data {
                CommitDataState::Loaded(data) => data.parents.clone(),
                CommitDataState::Loading(Some(receiver)) => match receiver.await {
                    Ok(data) => data.parents.clone(),
                    Err(_) => {
                        let error =
                            anyhow!("The last commit could not be inspected before undoing it.");
                        Self::show_error_in(&this, "undo commit", error, cx);
                        return anyhow::Ok(());
                    }
                },
                CommitDataState::Loading(None) => {
                    let error =
                        anyhow!("The last commit could not be inspected before undoing it.");
                    Self::show_error_in(&this, "undo commit", error, cx);
                    return anyhow::Ok(());
                }
            };
            let parent = if parents.len() == 1 {
                parents.first().map(|parent| parent.to_string())
            } else {
                None
            };
            let Some(parent) = parent else {
                let error = if parents.is_empty() {
                    anyhow!("The repository's first commit cannot be undone.")
                } else {
                    anyhow!("Merge commits cannot be undone from the Source Control panel.")
                };
                Self::show_error_in(&this, "undo commit", error, cx);
                return anyhow::Ok(());
            };

            let pushed = repository
                .update(cx, |repository, _| repository.check_for_pushed_commits())
                .await;
            let pushed_to = match pushed {
                Ok(Ok(branches)) => branches,
                Ok(Err(error)) => {
                    Self::show_error_in(&this, "undo commit", error, cx);
                    return anyhow::Ok(());
                }
                Err(_) => {
                    let error = anyhow!("The repository stopped responding during the push check.");
                    Self::show_error_in(&this, "undo commit", error, cx);
                    return anyhow::Ok(());
                }
            };

            let subject = message.lines().next().unwrap_or_default();
            let mut detail =
                format!("The commit \"{subject}\" will be removed and its changes stay staged.");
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
                    &format!("Undo the last commit in \"{name}\"?"),
                    Some(&detail),
                    &["Undo Commit", "Cancel"],
                    cx,
                )
            })?;
            if !matches!(prompt.await, Ok(0)) {
                return anyhow::Ok(());
            }

            let unchanged =
                repository.read_with(cx, |repository, _| head_check.is_unchanged(repository));
            if !unchanged {
                show_head_changed_toast(&workspace, UNDO_HEAD_CHANGED_MESSAGE, cx);
                return anyhow::Ok(());
            }

            if is_local {
                // The old value makes git refuse the undo if HEAD moved after
                // the check above, even while this command waited in the queue.
                let update = repository.update(cx, |repository, _| {
                    repository.run_git_command(
                        "undo commit",
                        vec![
                            "update-ref".to_owned(),
                            "-m".to_owned(),
                            "undo last commit".to_owned(),
                            "HEAD".to_owned(),
                            parent,
                            head_oid.to_string(),
                        ],
                    )
                });
                match update.await {
                    Ok(Ok(_)) => {}
                    Ok(Err(error)) => {
                        Self::show_error_in(&this, "undo commit", error, cx);
                        return anyhow::Ok(());
                    }
                    Err(_) => {
                        let error = anyhow!("The repository stopped responding during the reset.");
                        Self::show_error_in(&this, "undo commit", error, cx);
                        return anyhow::Ok(());
                    }
                }
            } else {
                let reset = repository.update(cx, |repository, cx| {
                    repository.reset(parent, ResetMode::Soft, cx)
                });
                match reset.await {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => {
                        Self::show_error_in(&this, "undo commit", error, cx);
                        return anyhow::Ok(());
                    }
                    Err(_) => {
                        let error = anyhow!("The repository stopped responding during the reset.");
                        Self::show_error_in(&this, "undo commit", error, cx);
                        return anyhow::Ok(());
                    }
                }
            }

            if let Some(project) = project {
                let open = repository.update(cx, |repository, cx| {
                    let project = project.read(cx);
                    repository.open_commit_buffer(
                        Some(project.languages().clone()),
                        project.buffer_store().clone(),
                        cx,
                    )
                });
                match open.await {
                    Ok(Some(buffer)) => {
                        // A message typed while the question was open is newer
                        // than the one the undone commit had.
                        if buffer.read_with(cx, |buffer, _| buffer.text().trim().is_empty()) {
                            buffer.update(cx, |buffer, cx| {
                                buffer.set_text(message.to_string(), cx);
                            });
                        }
                    }
                    Ok(None) => {}
                    Err(error) => {
                        Self::show_error_in(&this, "restore commit message", error, cx);
                    }
                }
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    pub(super) fn abort_rebase(
        &mut self,
        id: RepositoryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.repository(id, cx) else {
            return;
        };
        if !self.commands_available(cx) {
            return;
        }
        let name = repository.read(cx).display_name();
        let prompt = window.prompt(
            PromptLevel::Warning,
            &format!("Abort the rebase in \"{name}\"?"),
            Some("The rebase will stop and your conflict resolutions will be discarded."),
            &["Abort Rebase", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if !matches!(prompt.await, Ok(0)) {
                return anyhow::Ok(());
            }
            let abort = repository.update(cx, |repository, _| {
                repository.run_git_command(
                    "abort rebase",
                    vec!["rebase".to_owned(), "--abort".to_owned()],
                )
            });
            match abort.await {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => {
                    Self::show_error_in(&this, "abort rebase", error, cx);
                }
                Err(_) => {
                    let error =
                        anyhow!("The repository stopped responding during the rebase abort.");
                    Self::show_error_in(&this, "abort rebase", error, cx);
                }
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    pub(super) fn merge_branch(
        &mut self,
        id: RepositoryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.repository(id, cx) else {
            return;
        };
        if !self.commands_available(cx) {
            return;
        }
        let Some(branch) = repository.read(cx).branch.clone() else {
            let error = anyhow!("This repository has no checked out branch to merge into.");
            self.show_error("merge", error, cx);
            return;
        };
        let current_branch = branch.name().to_owned();
        let repository_name = repository.read(cx).display_name();
        let head_check = HeadCheck::capture(repository.read(cx));
        let branches = repository.update(cx, |repository, _| repository.branches());
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |this, cx| {
            let branches = match branches.await {
                Ok(Ok(branches)) => branches,
                Ok(Err(error)) => {
                    Self::show_error_in(&this, "merge", error, cx);
                    return anyhow::Ok(());
                }
                Err(_) => {
                    let error =
                        anyhow!("The repository stopped responding while listing branches.");
                    Self::show_error_in(&this, "merge", error, cx);
                    return anyhow::Ok(());
                }
            };
            let branch_names = branches
                .branches
                .into_iter()
                .filter(|branch| !branch.is_remote() && branch.name() != current_branch)
                .map(|branch| SharedString::from(branch.name().to_owned()))
                .collect::<Vec<SharedString>>();
            if branch_names.is_empty() {
                let error = anyhow!("There is no other branch to merge into \"{current_branch}\".");
                Self::show_error_in(&this, "merge", error, cx);
                return anyhow::Ok(());
            }
            let selection = cx.update(|window, cx| {
                picker_prompt::prompt(
                    &format!("Pick a branch to merge into \"{current_branch}\""),
                    branch_names.clone(),
                    workspace.clone(),
                    window,
                    cx,
                )
            })?;
            let Some(selection) = selection.await else {
                return anyhow::Ok(());
            };
            let Some(branch_name) = branch_names.get(selection) else {
                return anyhow::Ok(());
            };
            let prompt = this.update_in(cx, |_this, window, cx| {
                window.prompt(
                    PromptLevel::Warning,
                    &format!(
                        "Merge \"{branch_name}\" into \"{current_branch}\" in \"{repository_name}\"?"
                    ),
                    Some("This creates a merge commit on the current branch."),
                    &["Merge", "Cancel"],
                    cx,
                )
            })?;
            if !matches!(prompt.await, Ok(0)) {
                return anyhow::Ok(());
            }
            let unchanged =
                repository.read_with(cx, |repository, _| head_check.is_unchanged(repository));
            if !unchanged {
                show_head_changed_toast(&workspace, MERGE_HEAD_CHANGED_MESSAGE, cx);
                return anyhow::Ok(());
            }
            let merge = repository.update(cx, |repository, _| {
                repository.run_git_command(
                    "merge",
                    vec!["merge".to_owned(), local_branch_ref(branch_name)],
                )
            });
            match merge.await {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => {
                    Self::show_error_in(&this, "merge", error, cx);
                }
                Err(_) => {
                    let error = anyhow!("The repository stopped responding during the merge.");
                    Self::show_error_in(&this, "merge", error, cx);
                }
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    pub(super) fn rebase_branch(
        &mut self,
        id: RepositoryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.repository(id, cx) else {
            return;
        };
        if !self.commands_available(cx) {
            return;
        }
        let Some(branch) = repository.read(cx).branch.clone() else {
            let error = anyhow!("This repository has no checked out branch to rebase.");
            self.show_error("rebase", error, cx);
            return;
        };
        let current_branch = branch.name().to_owned();
        let repository_name = repository.read(cx).display_name();
        let head_check = HeadCheck::capture(repository.read(cx));
        let branches = repository.update(cx, |repository, _| repository.branches());
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |this, cx| {
            let branches = match branches.await {
                Ok(Ok(branches)) => branches,
                Ok(Err(error)) => {
                    Self::show_error_in(&this, "rebase", error, cx);
                    return anyhow::Ok(());
                }
                Err(_) => {
                    let error = anyhow!("The repository stopped responding while listing branches.");
                    Self::show_error_in(&this, "rebase", error, cx);
                    return anyhow::Ok(());
                }
            };
            let branch_names = branches
                .branches
                .into_iter()
                .filter(|branch| !branch.is_remote() && branch.name() != current_branch)
                .map(|branch| SharedString::from(branch.name().to_owned()))
                .collect::<Vec<SharedString>>();
            if branch_names.is_empty() {
                let error = anyhow!("There is no other branch to rebase onto.");
                Self::show_error_in(&this, "rebase", error, cx);
                return anyhow::Ok(());
            }
            let selection = cx.update(|window, cx| {
                picker_prompt::prompt(
                    "Pick a branch to rebase onto",
                    branch_names.clone(),
                    workspace.clone(),
                    window,
                    cx,
                )
            })?;
            let Some(selection) = selection.await else {
                return anyhow::Ok(());
            };
            let Some(branch_name) = branch_names.get(selection) else {
                return anyhow::Ok(());
            };
            let prompt = this.update_in(cx, |_this, window, cx| {
                window.prompt(
                    PromptLevel::Warning,
                    &format!(
                        "Rebase \"{current_branch}\" onto \"{branch_name}\" in \"{repository_name}\"?"
                    ),
                    Some("This rewrites the commits on the current branch."),
                    &["Rebase", "Cancel"],
                    cx,
                )
            })?;
            if !matches!(prompt.await, Ok(0)) {
                return anyhow::Ok(());
            }
            let unchanged =
                repository.read_with(cx, |repository, _| head_check.is_unchanged(repository));
            if !unchanged {
                show_head_changed_toast(&workspace, REBASE_HEAD_CHANGED_MESSAGE, cx);
                return anyhow::Ok(());
            }
            let rebase = repository.update(cx, |repository, _| {
                repository.run_git_command(
                    "rebase",
                    vec!["rebase".to_owned(), local_branch_ref(branch_name)],
                )
            });
            match rebase.await {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => {
                    Self::show_error_in(&this, "rebase", error, cx);
                }
                Err(_) => {
                    let error = anyhow!("The repository stopped responding during the rebase.");
                    Self::show_error_in(&this, "rebase", error, cx);
                }
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    pub(super) fn create_branch(
        &mut self,
        id: RepositoryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.repository(id, cx) else {
            return;
        };
        let name_prompt = super::text_prompt::prompt(
            "Create Branch",
            "New branch name",
            self.workspace.clone(),
            window,
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let Some(name) = name_prompt.await else {
                return anyhow::Ok(());
            };
            let name = git::normalize_branch_name(&name);
            if name.is_empty() {
                return anyhow::Ok(());
            }
            let creation = repository.update(cx, |repository, _| {
                repository.create_branch(name.clone(), None)
            });
            match creation.await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    Self::show_error_in(&this, "create branch", error, cx);
                }
                Err(_) => {
                    let error =
                        anyhow!("The repository stopped responding while creating the branch.");
                    Self::show_error_in(&this, "create branch", error, cx);
                }
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    pub(super) fn create_branch_from(
        &mut self,
        id: RepositoryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.repository(id, cx) else {
            return;
        };
        let branches = repository.update(cx, |repository, _| repository.branches());
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |this, cx| {
            let branches = match branches.await {
                Ok(Ok(branches)) => branches,
                Ok(Err(error)) => {
                    Self::show_error_in(&this, "create branch", error, cx);
                    return anyhow::Ok(());
                }
                Err(_) => {
                    let error =
                        anyhow!("The repository stopped responding while listing branches.");
                    Self::show_error_in(&this, "create branch", error, cx);
                    return anyhow::Ok(());
                }
            };
            let branch_names = branches
                .branches
                .into_iter()
                .filter(|branch| !branch.is_remote())
                .map(|branch| SharedString::from(branch.name().to_owned()))
                .collect::<Vec<SharedString>>();
            if branch_names.is_empty() {
                let error = anyhow!("This repository has no branch to base a new one on.");
                Self::show_error_in(&this, "create branch", error, cx);
                return anyhow::Ok(());
            }
            let selection = cx.update(|window, cx| {
                picker_prompt::prompt(
                    "Pick a branch to base the new branch on",
                    branch_names.clone(),
                    workspace.clone(),
                    window,
                    cx,
                )
            })?;
            let Some(selection) = selection.await else {
                return anyhow::Ok(());
            };
            let Some(base_branch) = branch_names.get(selection) else {
                return anyhow::Ok(());
            };
            let name_prompt = this.update_in(cx, |this, window, cx| {
                super::text_prompt::prompt(
                    format!("Create Branch From \"{base_branch}\""),
                    "New branch name",
                    this.workspace.clone(),
                    window,
                    cx,
                )
            })?;
            let Some(name) = name_prompt.await else {
                return anyhow::Ok(());
            };
            let name = git::normalize_branch_name(&name);
            if name.is_empty() {
                return anyhow::Ok(());
            }
            let creation = repository.update(cx, |repository, _| {
                repository.create_branch(name.clone(), Some(base_branch.to_string()))
            });
            match creation.await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    Self::show_error_in(&this, "create branch", error, cx);
                }
                Err(_) => {
                    let error =
                        anyhow!("The repository stopped responding while creating the branch.");
                    Self::show_error_in(&this, "create branch", error, cx);
                }
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    pub(super) fn rename_branch(
        &mut self,
        id: RepositoryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.repository(id, cx) else {
            return;
        };
        let Some(branch) = repository.read(cx).branch.clone() else {
            let error = anyhow!("This repository has no checked out branch to rename.");
            self.show_error("rename branch", error, cx);
            return;
        };
        let current_branch = branch.name().to_owned();
        let name_prompt = super::text_prompt::prompt(
            format!("Rename Branch \"{current_branch}\""),
            "New branch name",
            self.workspace.clone(),
            window,
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let Some(name) = name_prompt.await else {
                return anyhow::Ok(());
            };
            let name = git::normalize_branch_name(&name);
            if name.is_empty() || name == current_branch {
                return anyhow::Ok(());
            }
            let rename = repository.update(cx, |repository, _| {
                repository.rename_branch(current_branch.clone(), name.clone())
            });
            match rename.await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    Self::show_error_in(&this, "rename branch", error, cx);
                }
                Err(_) => {
                    let error =
                        anyhow!("The repository stopped responding while renaming the branch.");
                    Self::show_error_in(&this, "rename branch", error, cx);
                }
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    pub(super) fn delete_branch(
        &mut self,
        id: RepositoryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.repository(id, cx) else {
            return;
        };
        let current_branch = repository
            .read(cx)
            .branch
            .as_ref()
            .map(|branch| branch.name().to_owned());
        let repository_name = repository.read(cx).display_name();
        let branches = repository.update(cx, |repository, _| repository.branches());
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |this, cx| {
            let branches = match branches.await {
                Ok(Ok(branches)) => branches,
                Ok(Err(error)) => {
                    Self::show_error_in(&this, "delete branch", error, cx);
                    return anyhow::Ok(());
                }
                Err(_) => {
                    let error =
                        anyhow!("The repository stopped responding while listing branches.");
                    Self::show_error_in(&this, "delete branch", error, cx);
                    return anyhow::Ok(());
                }
            };
            let branch_names = branches
                .branches
                .into_iter()
                .filter(|branch| {
                    !branch.is_remote() && Some(branch.name()) != current_branch.as_deref()
                })
                .map(|branch| SharedString::from(branch.name().to_owned()))
                .collect::<Vec<SharedString>>();
            if branch_names.is_empty() {
                let error = anyhow!("There is no other local branch to delete.");
                Self::show_error_in(&this, "delete branch", error, cx);
                return anyhow::Ok(());
            }
            let selection = cx.update(|window, cx| {
                picker_prompt::prompt(
                    "Pick a branch to delete",
                    branch_names.clone(),
                    workspace.clone(),
                    window,
                    cx,
                )
            })?;
            let Some(selection) = selection.await else {
                return anyhow::Ok(());
            };
            let Some(branch_name) = branch_names.get(selection) else {
                return anyhow::Ok(());
            };
            let branch_name = branch_name.to_string();
            let prompt = this.update_in(cx, |_this, window, cx| {
                window.prompt(
                    PromptLevel::Warning,
                    &format!("Delete branch \"{branch_name}\" in \"{repository_name}\"?"),
                    Some("Git refuses to delete a branch with commits that are not merged."),
                    &["Delete Branch", "Cancel"],
                    cx,
                )
            })?;
            if !matches!(prompt.await, Ok(0)) {
                return anyhow::Ok(());
            }
            let deletion = repository.update(cx, |repository, _| {
                repository.delete_branch(false, branch_name, false)
            });
            match deletion.await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    Self::show_error_in(&this, "delete branch", error, cx);
                }
                Err(_) => {
                    let error =
                        anyhow!("The repository stopped responding while deleting the branch.");
                    Self::show_error_in(&this, "delete branch", error, cx);
                }
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    pub(super) fn delete_remote_branch(
        &mut self,
        id: RepositoryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.repository(id, cx) else {
            return;
        };
        if !self.commands_available(cx) {
            return;
        }
        let repository_name = repository.read(cx).display_name();
        let branches = repository.update(cx, |repository, _| repository.branches());
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |this, cx| {
            let branches = match branches.await {
                Ok(Ok(branches)) => branches,
                Ok(Err(error)) => {
                    Self::show_error_in(&this, "delete branch", error, cx);
                    return anyhow::Ok(());
                }
                Err(_) => {
                    let error =
                        anyhow!("The repository stopped responding while listing branches.");
                    Self::show_error_in(&this, "delete branch", error, cx);
                    return anyhow::Ok(());
                }
            };
            let remote_branches = branches
                .branches
                .into_iter()
                .filter_map(|branch| {
                    if !branch.is_remote() || branch.name().ends_with("/HEAD") {
                        return None;
                    }
                    let remote = branch.remote_name()?;
                    let name = branch
                        .name()
                        .strip_prefix(&format!("{remote}/"))?
                        .to_owned();
                    Some((
                        remote.to_owned(),
                        name,
                        SharedString::from(branch.name().to_owned()),
                    ))
                })
                .collect::<Vec<(String, String, SharedString)>>();
            if remote_branches.is_empty() {
                let error = anyhow!("This repository has no remote branches to delete.");
                Self::show_error_in(&this, "delete branch", error, cx);
                return anyhow::Ok(());
            }
            let labels = remote_branches
                .iter()
                .map(|(_, _, label)| label.clone())
                .collect::<Vec<SharedString>>();
            let selection = cx.update(|window, cx| {
                picker_prompt::prompt(
                    "Pick a remote branch to delete",
                    labels.clone(),
                    workspace.clone(),
                    window,
                    cx,
                )
            })?;
            let Some(selection) = selection.await else {
                return anyhow::Ok(());
            };
            let Some((remote, branch_name, label)) = remote_branches.get(selection) else {
                return anyhow::Ok(());
            };
            let prompt = this.update_in(cx, |_this, window, cx| {
                window.prompt(
                    PromptLevel::Warning,
                    &format!(
                        "Delete branch \"{label}\" from \"{remote}\" in \"{repository_name}\"?"
                    ),
                    Some("This deletes the branch on the remote."),
                    &["Delete Remote Branch", "Cancel"],
                    cx,
                )
            })?;
            if !matches!(prompt.await, Ok(0)) {
                return anyhow::Ok(());
            }
            let remote_branch = local_branch_ref(branch_name);
            let askpass = this.update_in(cx, |this, window, cx| {
                this.askpass_delegate(
                    format!("git push {remote} --delete {remote_branch}"),
                    window,
                    cx,
                )
            })?;
            let deletion = repository.update(cx, |repository, cx| {
                // An empty source ref in a push refspec deletes the destination ref.
                repository.push(
                    SharedString::default(),
                    remote_branch.into(),
                    remote.to_owned().into(),
                    None,
                    askpass,
                    cx,
                )
            });
            match deletion.await {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => {
                    Self::show_error_in(&this, "delete branch", error, cx);
                }
                Err(_) => {
                    let error =
                        anyhow!("The repository stopped responding while deleting the branch.");
                    Self::show_error_in(&this, "delete branch", error, cx);
                }
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    pub(super) fn create_tag(
        &mut self,
        id: RepositoryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.repository(id, cx) else {
            return;
        };
        if repository.read(cx).head_commit.is_none() {
            let error = anyhow!("This repository has no commit to tag.");
            self.show_error("create tag", error, cx);
            return;
        }
        let name_prompt = super::text_prompt::prompt(
            "Create Tag",
            "Tag name",
            self.workspace.clone(),
            window,
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let Some(tag_name) = name_prompt.await else {
                return anyhow::Ok(());
            };
            let tag_name = tag_name.trim().to_owned();
            if tag_name.is_empty() {
                return anyhow::Ok(());
            }
            // Read HEAD after the name is entered: the branch may have moved
            // while the prompt was open.
            let head_sha = repository.read_with(cx, |repository, _| {
                repository
                    .head_commit
                    .as_ref()
                    .map(|head| head.sha.to_string())
            });
            let Some(head_sha) = head_sha else {
                let error = anyhow!("This repository has no commit to tag.");
                Self::show_error_in(&this, "create tag", error, cx);
                return anyhow::Ok(());
            };
            let creation = repository.update(cx, |repository, _| {
                repository.create_tag(tag_name, head_sha)
            });
            match creation.await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    Self::show_error_in(&this, "create tag", error, cx);
                }
                Err(_) => {
                    let error =
                        anyhow!("The repository stopped responding while creating the tag.");
                    Self::show_error_in(&this, "create tag", error, cx);
                }
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    pub(super) fn delete_tag(
        &mut self,
        id: RepositoryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.repository(id, cx) else {
            return;
        };
        // Listing tags runs git locally; in an SSH project the repository is elsewhere.
        if !self.commands_available(cx) {
            return;
        }
        let repository_name = repository.read(cx).display_name();
        let tags = super::git_command::capture_git(
            self.workspace.clone(),
            repository.clone(),
            "list tags",
            vec!["tag".to_owned(), "--list".to_owned()],
            cx,
        );
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |this, cx| {
            let Some(output) = tags.await else {
                return anyhow::Ok(());
            };
            let tags = local_tag_names(&output);
            if tags.is_empty() {
                let error = anyhow!("This repository has no tags.");
                Self::show_error_in(&this, "delete tag", error, cx);
                return anyhow::Ok(());
            }
            let selection = cx.update(|window, cx| {
                picker_prompt::prompt(
                    "Pick a tag to delete",
                    tags.clone(),
                    workspace.clone(),
                    window,
                    cx,
                )
            })?;
            let Some(selection) = selection.await else {
                return anyhow::Ok(());
            };
            let Some(tag_name) = tags.get(selection) else {
                return anyhow::Ok(());
            };
            let tag_name = tag_name.to_string();
            let confirmation = this.update_in(cx, |_this, window, cx| {
                window.prompt(
                    PromptLevel::Warning,
                    &format!("Delete tag \"{tag_name}\" in \"{repository_name}\"?"),
                    Some("The tag is removed from this repository only."),
                    &["Delete Tag", "Cancel"],
                    cx,
                )
            })?;
            if !matches!(confirmation.await, Ok(0)) {
                return anyhow::Ok(());
            }
            let deletion = repository.update(cx, |repository, _| {
                repository.delete_ref(format!("refs/tags/{tag_name}"))
            });
            match deletion.await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    Self::show_error_in(&this, "delete tag", error, cx);
                }
                Err(_) => {
                    let error =
                        anyhow!("The repository stopped responding while deleting the tag.");
                    Self::show_error_in(&this, "delete tag", error, cx);
                }
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    pub(super) fn delete_remote_tag(
        &mut self,
        id: RepositoryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.repository(id, cx) else {
            return;
        };
        if !self.commands_available(cx) {
            return;
        }
        let repository_name = repository.read(cx).display_name();
        let remotes = repository.update(cx, |repository, _| repository.get_remotes(None, false));
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |this, cx| {
            let remotes = match remotes.await {
                Ok(Ok(remotes)) => remotes,
                Ok(Err(error)) => {
                    Self::show_error_in(&this, "delete tag", error, cx);
                    return anyhow::Ok(());
                }
                Err(_) => {
                    let error =
                        anyhow!("The repository stopped responding while looking for a remote.");
                    Self::show_error_in(&this, "delete tag", error, cx);
                    return anyhow::Ok(());
                }
            };
            let remote_name = match remotes.len() {
                0 => {
                    let error = anyhow!("No remote is configured for this repository.");
                    Self::show_error_in(&this, "delete tag", error, cx);
                    return anyhow::Ok(());
                }
                1 => match remotes.first() {
                    Some(remote) => remote.name.to_string(),
                    None => return anyhow::Ok(()),
                },
                _ => {
                    let names = remotes
                        .iter()
                        .map(|remote| remote.name.clone())
                        .collect::<Vec<_>>();
                    let selection = cx.update(|window, cx| {
                        picker_prompt::prompt(
                            "Pick a remote to delete a tag from",
                            names,
                            workspace.clone(),
                            window,
                            cx,
                        )
                    })?;
                    let Some(selection) = selection.await else {
                        return anyhow::Ok(());
                    };
                    let Some(remote) = remotes.get(selection) else {
                        return anyhow::Ok(());
                    };
                    remote.name.to_string()
                }
            };
            let tags = cx.update(|_, cx| {
                super::git_command::capture_git(
                    workspace.clone(),
                    repository.clone(),
                    "list remote tags",
                    vec![
                        "ls-remote".to_owned(),
                        "--tags".to_owned(),
                        remote_name.clone(),
                    ],
                    cx,
                )
            })?;
            let Some(output) = tags.await else {
                return anyhow::Ok(());
            };
            let tags = remote_tag_names(&output);
            if tags.is_empty() {
                let error = anyhow!("Remote \"{remote_name}\" has no tags.");
                Self::show_error_in(&this, "delete tag", error, cx);
                return anyhow::Ok(());
            }
            let selection = cx.update(|window, cx| {
                picker_prompt::prompt(
                    "Pick a remote tag to delete",
                    tags.clone(),
                    workspace.clone(),
                    window,
                    cx,
                )
            })?;
            let Some(selection) = selection.await else {
                return anyhow::Ok(());
            };
            let Some(tag_name) = tags.get(selection) else {
                return anyhow::Ok(());
            };
            let confirmation = this.update_in(cx, |_this, window, cx| {
                window.prompt(
                    PromptLevel::Warning,
                    &format!(
                        "Delete tag \"{tag_name}\" from \"{remote_name}\" in \"{repository_name}\"?"
                    ),
                    Some("The tag is removed from the remote."),
                    &["Delete Remote Tag", "Cancel"],
                    cx,
                )
            })?;
            if !matches!(confirmation.await, Ok(0)) {
                return anyhow::Ok(());
            }
            let tag_ref = format!("refs/tags/{tag_name}");
            let askpass = this.update_in(cx, |this, window, cx| {
                this.askpass_delegate(
                    format!("git push {remote_name} --delete {tag_ref}"),
                    window,
                    cx,
                )
            })?;
            let deletion = repository.update(cx, |repository, cx| {
                // An empty source ref in a push refspec deletes the destination ref.
                repository.push(
                    SharedString::default(),
                    tag_ref.into(),
                    remote_name.clone().into(),
                    None,
                    askpass,
                    cx,
                )
            });
            match deletion.await {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => {
                    Self::show_error_in(&this, "delete tag", error, cx);
                }
                Err(_) => {
                    let error =
                        anyhow!("The repository stopped responding while deleting the tag.");
                    Self::show_error_in(&this, "delete tag", error, cx);
                }
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    pub(super) fn delete_worktree(
        &mut self,
        id: RepositoryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.repository(id, cx) else {
            return;
        };
        let repository_name = repository.read(cx).display_name();
        let current_path = repository.read(cx).work_directory_abs_path.clone();
        let fs = self
            .project
            .as_ref()
            .map(|project| project.read(cx).fs().clone());
        let worktrees = repository.update(cx, |repository, _| repository.worktrees());
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |this, cx| {
            let worktrees = match worktrees.await {
                Ok(Ok(worktrees)) => worktrees,
                Ok(Err(error)) => {
                    Self::show_error_in(&this, "delete worktree", error, cx);
                    return anyhow::Ok(());
                }
                Err(_) => {
                    let error =
                        anyhow!("The repository stopped responding while listing worktrees.");
                    Self::show_error_in(&this, "delete worktree", error, cx);
                    return anyhow::Ok(());
                }
            };
            let worktrees = worktrees
                .into_iter()
                .filter(|worktree| {
                    !worktree.is_main
                        && !worktree.is_bare
                        && worktree.path.as_path() != current_path.as_ref()
                })
                .map(|worktree| {
                    let label = SharedString::from(format!(
                        "{} ({})",
                        worktree.display_name(),
                        worktree.path.display()
                    ));
                    (worktree.path, label, worktree.ref_name, worktree.sha)
                })
                .collect::<Vec<(
                    std::path::PathBuf,
                    SharedString,
                    Option<SharedString>,
                    SharedString,
                )>>();
            if worktrees.is_empty() {
                let error = anyhow!("This repository has no other worktree to delete.");
                Self::show_error_in(&this, "delete worktree", error, cx);
                return anyhow::Ok(());
            }
            let labels = worktrees
                .iter()
                .map(|(_, label, _, _)| label.clone())
                .collect::<Vec<SharedString>>();
            let selection = cx.update(|window, cx| {
                picker_prompt::prompt(
                    "Pick a worktree to delete",
                    labels.clone(),
                    workspace.clone(),
                    window,
                    cx,
                )
            })?;
            let Some(selection) = selection.await else {
                return anyhow::Ok(());
            };
            let Some((path, label, ref_name, sha)) = worktrees.get(selection) else {
                return anyhow::Ok(());
            };
            let path = path.clone();
            let label = label.clone();
            let path_display = path.display().to_string();

            if let Err(error) = check_worktree_for_deletion(
                &repository,
                &path_display,
                &label,
                ref_name.is_none().then(|| sha.to_string()),
                cx,
            )
            .await
            {
                Self::show_error_in(&this, "delete worktree", error, cx);
                return anyhow::Ok(());
            }

            let confirmation = this.update_in(cx, |_this, window, cx| {
                window.prompt(
                    PromptLevel::Warning,
                    &format!("Delete worktree \"{label}\" from \"{repository_name}\"?"),
                    Some("Its folder is moved to the trash."),
                    &["Delete Worktree", "Cancel"],
                    cx,
                )
            })?;
            if !matches!(confirmation.await, Ok(0)) {
                return anyhow::Ok(());
            }

            let Some(fs) = fs else {
                let error =
                    anyhow!("Could not move the worktree to the trash: no project file system.");
                Self::show_error_in(&this, "delete worktree", error, cx);
                return anyhow::Ok(());
            };
            // The worktree can change while the question is open; check its
            // current HEAD again right before its folder goes to the trash.
            if let Err(error) = check_worktree_for_deletion(
                &repository,
                &path_display,
                &label,
                Some("HEAD".to_owned()),
                cx,
            )
            .await
            {
                Self::show_error_in(&this, "delete worktree", error, cx);
                return anyhow::Ok(());
            }
            if let Err(error) = fs.trash(&path, project::RemoveOptions::default()).await {
                let error = error.context(format!(
                    "Could not move \"{}\" to the trash",
                    path.display()
                ));
                Self::show_error_in(&this, "delete worktree", error, cx);
                return anyhow::Ok(());
            }

            let removal = repository.update(cx, |repository, _| {
                repository.run_git_command(
                    "delete worktree",
                    vec![
                        "worktree".to_owned(),
                        "remove".to_owned(),
                        path_display.clone(),
                    ],
                )
            });
            match removal.await {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => {
                    Self::show_error_in(&this, "delete worktree", error, cx);
                }
                Err(_) => {
                    let error =
                        anyhow!("The repository stopped responding while deleting the worktree.");
                    Self::show_error_in(&this, "delete worktree", error, cx);
                }
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    pub(super) fn checkout_to(
        &mut self,
        id: RepositoryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.repository(id, cx) else {
            return;
        };
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        workspace.update(cx, |workspace, cx| {
            let workspace_handle = workspace.weak_handle();
            workspace.toggle_modal(window, cx, |window, cx| {
                crate::git_picker::GitPicker::new(
                    workspace_handle,
                    Some(repository),
                    crate::git_picker::GitPickerTab::Branches,
                    rems(34.),
                    window,
                    cx,
                )
            });
        });
    }
}

pub(super) fn show_head_changed_toast(
    workspace: &WeakEntity<Workspace>,
    message: &'static str,
    cx: &mut AsyncWindowContext,
) {
    let Some(workspace) = workspace.upgrade() else {
        return;
    };
    workspace.update(cx, |workspace, cx| {
        struct HeadChangedWhileDeciding;
        workspace.show_toast(
            Toast::new(
                NotificationId::unique::<HeadChangedWhileDeciding>(),
                message,
            )
            .autohide(),
            cx,
        );
    });
}

/// The full ref name, so that in a merge or rebase a tag with the same name
/// is not taken instead.
pub(super) fn local_branch_ref(branch_name: &str) -> String {
    format!("refs/heads/{branch_name}")
}

/// Checks that a worktree can be deleted. Called again after the confirmation
/// question, when another process may have changed the worktree meanwhile.
async fn check_worktree_for_deletion(
    repository: &Entity<Repository>,
    path_display: &str,
    label: &SharedString,
    contained_revision: Option<String>,
    cx: &mut AsyncWindowContext,
) -> anyhow::Result<()> {
    // Git's own check ignores ignored files, which it then deletes for
    // good; refuse anything with changes so the folder is never touched.
    let status = repository.update(cx, |repository, _| {
        repository.run_git_command(
            "check worktree",
            vec![
                "-C".to_owned(),
                path_display.to_owned(),
                "status".to_owned(),
                "--porcelain".to_owned(),
            ],
        )
    });
    match status.await {
        Ok(Ok(output)) if output.trim().is_empty() => {}
        Ok(Ok(_)) => {
            return Err(anyhow!(
                "The worktree \"{label}\" has uncommitted changes, so it was not deleted."
            ));
        }
        Ok(Err(error)) => return Err(error),
        Err(_) => {
            return Err(anyhow!(
                "The repository stopped responding while checking the worktree."
            ));
        }
    }

    let Some(revision) = contained_revision else {
        return Ok(());
    };
    let contains = repository.update(cx, |repository, _| {
        repository.run_git_command(
            "check worktree",
            vec![
                "-C".to_owned(),
                path_display.to_owned(),
                // `git branch --contains` prints a "(no branch)" marker when the
                // worktree's detached HEAD is the revision, so list refs directly.
                "for-each-ref".to_owned(),
                "--contains".to_owned(),
                revision,
                "--format=%(refname)".to_owned(),
                "refs/heads".to_owned(),
                "refs/remotes".to_owned(),
            ],
        )
    });
    match contains.await {
        Ok(Ok(output)) if output.trim().is_empty() => Err(anyhow!(
            "The worktree \"{label}\" has a detached HEAD whose commit is on no branch, so it was not deleted."
        )),
        Ok(Ok(_)) => Ok(()),
        Ok(Err(error)) => Err(error),
        Err(_) => Err(anyhow!(
            "The repository stopped responding while checking the worktree."
        )),
    }
}

use super::changes::{ChangesSection, StashAction};
use crate::commit_view::CommitView;
use crate::commit_view::CommitViewOptions;
use crate::picker_prompt;
use anyhow::anyhow;
use git::Oid;
use git::repository::RepoPath;
use git::stash::GitStash;
use gpui::AsyncWindowContext;
use gpui::Context;
use gpui::Entity;
use gpui::PromptLevel;
use gpui::SharedString;
use gpui::TaskExt;
use gpui::WeakEntity;
use gpui::Window;
use project::git_store::Repository;
use project::git_store::RepositoryId;
use project::git_store::StatusEntry;
use std::str::FromStr as _;
use util::ResultExt as _;
use workspace::Toast;
use workspace::Workspace;
use workspace::notifications::NotificationId;

const STASH_CHANGED_MESSAGE: &str =
    "The stash changed while you were deciding. Nothing was changed.";

impl ChangesSection {
    pub(super) fn stash_all_changes(
        &mut self,
        id: RepositoryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.repository(id, cx) else {
            return;
        };
        let (name, count, paths) = {
            let repository = repository.read(cx);
            (
                repository.display_name(),
                repository
                    .cached_status()
                    .filter(|entry| !entry.status.is_ignored())
                    .count(),
                paths_to_stash(repository.cached_status(), true),
            )
        };
        if count == 0 {
            return;
        }
        let prompt = window.prompt(
            PromptLevel::Warning,
            &format!("Stash all changes in \"{name}\" ({count} files)?"),
            None,
            &["Stash", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if !matches!(prompt.await, Ok(0)) {
                return;
            }
            let stash = repository.update(cx, |repository, cx| {
                repository.stash_entries(paths, None, cx)
            });
            if let Err(error) = stash.await {
                Self::show_error_in(&this, "stash", error, cx);
            }
        })
        .detach();
    }

    pub(super) fn stash_changes(
        &mut self,
        id: RepositoryId,
        include_untracked: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.repository(id, cx) else {
            return;
        };
        let (repository_name, paths) = {
            let repository = repository.read(cx);
            (
                repository.display_name(),
                paths_to_stash(repository.cached_status(), include_untracked),
            )
        };
        let question = if include_untracked {
            format!("Stash changes, including untracked files, in \"{repository_name}\"?")
        } else {
            format!("Stash changes in \"{repository_name}\"?")
        };
        let prompt = window.prompt(
            PromptLevel::Warning,
            &question,
            Some("Your changes will be moved into a stash."),
            &["Stash", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if !matches!(prompt.await, Ok(0)) {
                return;
            }
            // An empty pathspec would make `git stash push` stash everything.
            if paths.is_empty() {
                return;
            }
            let stash = repository.update(cx, |repository, cx| {
                repository.stash_entries(paths, None, cx)
            });
            if let Err(error) = stash.await {
                Self::show_error_in(&this, "stash", error, cx);
            }
        })
        .detach();
    }

    pub(super) fn stash_staged_changes(
        &mut self,
        id: RepositoryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.repository(id, cx) else {
            return;
        };
        let repository_name = repository.read(cx).display_name();
        let prompt = window.prompt(
            PromptLevel::Warning,
            &format!("Stash staged changes in \"{repository_name}\"?"),
            Some("Your staged changes will be moved into a stash."),
            &["Stash", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if !matches!(prompt.await, Ok(0)) {
                return;
            }
            let stash = repository.update(cx, |repository, cx| repository.stash_staged(None, cx));
            if let Err(error) = stash.await {
                Self::show_error_in(&this, "stash staged", error, cx);
            }
        })
        .detach();
    }

    pub(super) fn apply_latest_stash(
        &mut self,
        id: RepositoryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.repository(id, cx) else {
            return;
        };
        let (repository_name, latest_entry) = {
            let repository = repository.read(cx);
            (
                repository.display_name(),
                repository.cached_stash().entries.first().cloned(),
            )
        };
        let Some(entry) = latest_entry else {
            let error = anyhow!("This repository has no stashes.");
            self.show_error("stash apply", error, cx);
            return;
        };
        let stash_oid = entry.oid;
        let prompt = window.prompt(
            PromptLevel::Warning,
            &format!(
                "Apply latest stash #{} \"{}\" in \"{repository_name}\"?",
                entry.index, entry.message
            ),
            Some("Your changes will be applied to the working files."),
            &["Apply Stash", "Cancel"],
            cx,
        );
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |this, cx| {
            if !matches!(prompt.await, Ok(0)) {
                return;
            }
            let index = match lookup_stash(&workspace, &repository, stash_oid, cx).await {
                StashLookup::Found(index) => index,
                StashLookup::Gone => {
                    show_stash_changed_toast(&workspace, cx);
                    return;
                }
                // The failed read has already been reported.
                StashLookup::Unreadable => return,
            };
            let apply =
                repository.update(cx, |repository, cx| repository.stash_apply(Some(index), cx));
            if let Err(error) = apply.await {
                Self::show_error_in(&this, "stash apply", error, cx);
            }
        })
        .detach();
    }

    pub(super) fn pop_latest_stash(
        &mut self,
        id: RepositoryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.repository(id, cx) else {
            return;
        };
        let (repository_name, latest_entry) = {
            let repository = repository.read(cx);
            (
                repository.display_name(),
                repository.cached_stash().entries.first().cloned(),
            )
        };
        let Some(entry) = latest_entry else {
            let error = anyhow!("This repository has no stashes.");
            self.show_error("stash pop", error, cx);
            return;
        };
        let stash_oid = entry.oid;
        let prompt = window.prompt(
            PromptLevel::Warning,
            &format!(
                "Pop latest stash #{} \"{}\" in \"{repository_name}\"?",
                entry.index, entry.message
            ),
            Some("Your changes will be applied to the working files and the stash entry removed."),
            &["Pop Stash", "Cancel"],
            cx,
        );
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |this, cx| {
            if !matches!(prompt.await, Ok(0)) {
                return;
            }
            let index = match lookup_stash(&workspace, &repository, stash_oid, cx).await {
                StashLookup::Found(index) => index,
                StashLookup::Gone => {
                    show_stash_changed_toast(&workspace, cx);
                    return;
                }
                // The failed read has already been reported.
                StashLookup::Unreadable => return,
            };
            let pop = repository.update(cx, |repository, cx| repository.stash_pop(Some(index), cx));
            if let Err(error) = pop.await {
                Self::show_error_in(&this, "stash pop", error, cx);
            }
        })
        .detach();
    }

    pub(super) fn choose_stash(
        &mut self,
        id: RepositoryId,
        action: StashAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.repository(id, cx) else {
            return;
        };
        let entries = repository.read(cx).cached_stash().entries.to_vec();
        if entries.is_empty() {
            let error = anyhow!("This repository has no stashes.");
            self.show_error("stash", error, cx);
            return;
        }
        let options = entries
            .iter()
            .map(|entry| SharedString::from(format!("#{}: {}", entry.index, entry.message)))
            .collect::<Vec<SharedString>>();
        let repository_name = repository.read(cx).display_name();
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |this, cx| {
            let prompt = match action {
                StashAction::Apply => "Pick a stash to apply",
                StashAction::Pop => "Pick a stash to pop",
                StashAction::Drop => "Pick a stash to drop",
                StashAction::View => "Pick a stash to view",
            };
            let selection = cx.update(|window, cx| {
                picker_prompt::prompt(
                    prompt,
                    options.clone(),
                    workspace.clone(),
                    window,
                    cx,
                )
            })?;
            let Some(selection) = selection.await else {
                return anyhow::Ok(());
            };
            let Some(entry) = entries.get(selection) else {
                return anyhow::Ok(());
            };
            let stash_oid = entry.oid;
            match action {
                StashAction::Apply => {
                    let confirmation = this.update_in(cx, |_this, window, cx| {
                        window.prompt(
                            PromptLevel::Warning,
                            &format!(
                                "Apply stash #{} \"{}\" in \"{repository_name}\"?",
                                entry.index, entry.message
                            ),
                            Some("Your changes will be applied to the working files."),
                            &["Apply Stash", "Cancel"],
                            cx,
                        )
                    })?;
                    if !matches!(confirmation.await, Ok(0)) {
                        return anyhow::Ok(());
                    }
                    let index = match lookup_stash(&workspace, &repository, stash_oid, cx).await {
                        StashLookup::Found(index) => index,
                        StashLookup::Gone => {
                            show_stash_changed_toast(&workspace, cx);
                            return anyhow::Ok(());
                        }
                        // The failed read has already been reported.
                        StashLookup::Unreadable => return anyhow::Ok(()),
                    };
                    let apply = repository.update(cx, |repository, cx| {
                        repository.stash_apply(Some(index), cx)
                    });
                    if let Err(error) = apply.await {
                        Self::show_error_in(&this, "stash apply", error, cx);
                    }
                }
                StashAction::Pop => {
                    let confirmation = this.update_in(cx, |_this, window, cx| {
                        window.prompt(
                            PromptLevel::Warning,
                            &format!(
                                "Pop stash #{} \"{}\" in \"{repository_name}\"?",
                                entry.index, entry.message
                            ),
                            Some("Your changes will be applied to the working files and the stash entry removed."),
                            &["Pop Stash", "Cancel"],
                            cx,
                        )
                    })?;
                    if !matches!(confirmation.await, Ok(0)) {
                        return anyhow::Ok(());
                    }
                    let index = match lookup_stash(&workspace, &repository, stash_oid, cx).await {
                        StashLookup::Found(index) => index,
                        StashLookup::Gone => {
                            show_stash_changed_toast(&workspace, cx);
                            return anyhow::Ok(());
                        }
                        // The failed read has already been reported.
                        StashLookup::Unreadable => return anyhow::Ok(()),
                    };
                    let pop = repository.update(cx, |repository, cx| {
                        repository.stash_pop(Some(index), cx)
                    });
                    if let Err(error) = pop.await {
                        Self::show_error_in(&this, "stash pop", error, cx);
                    }
                }
                StashAction::Drop => {
                    let confirmation = this.update_in(cx, |_this, window, cx| {
                        window.prompt(
                            PromptLevel::Warning,
                            &format!(
                                "Drop stash #{} \"{}\" in \"{repository_name}\"?",
                                entry.index, entry.message
                            ),
                            Some("Its changes will be lost."),
                            &["Drop Stash", "Cancel"],
                            cx,
                        )
                    })?;
                    if !matches!(confirmation.await, Ok(0)) {
                        return anyhow::Ok(());
                    }
                    let index = match lookup_stash(&workspace, &repository, stash_oid, cx).await {
                        StashLookup::Found(index) => index,
                        StashLookup::Gone => {
                            show_stash_changed_toast(&workspace, cx);
                            return anyhow::Ok(());
                        }
                        // The failed read has already been reported.
                        StashLookup::Unreadable => return anyhow::Ok(()),
                    };
                    let drop = repository.update(cx, |repository, cx| {
                        repository.stash_drop(Some(index), cx)
                    });
                    match drop.await {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) => {
                            Self::show_error_in(&this, "stash drop", error, cx);
                        }
                        Err(_) => {
                            let error =
                                anyhow!("The repository stopped responding while dropping the stash.");
                            Self::show_error_in(&this, "stash drop", error, cx);
                        }
                    }
                }
                StashAction::View => {
                    let stash_sha = entry.oid.to_string();
                    let stash_index = entry.index;
                    this.update_in(cx, |_this, window, cx| {
                        CommitView::open(
                            stash_sha,
                            repository.downgrade(),
                            workspace.clone(),
                            CommitViewOptions {
                                stash: Some(stash_index),
                                ..Default::default()
                            },
                            window,
                            cx,
                        );
                    })?;
                }
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    pub(super) fn drop_all_stashes(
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
        let entries = repository.read(cx).cached_stash().entries;
        let count = entries.len();
        if count == 0 {
            let error = anyhow!("This repository has no stashes.");
            self.show_error("drop stashes", error, cx);
            return;
        }
        let stash_oids = entries.iter().map(|entry| entry.oid).collect::<Vec<_>>();
        let repository_name = repository.read(cx).display_name();
        let prompt = window.prompt(
            PromptLevel::Warning,
            &format!("Drop all {count} stashes in \"{repository_name}\"?"),
            Some("Their changes will be lost."),
            &["Drop All Stashes", "Cancel"],
            cx,
        );
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |this, cx| {
            if !matches!(prompt.await, Ok(0)) {
                return;
            }
            for stash_oid in stash_oids {
                let index = match lookup_stash(&workspace, &repository, stash_oid, cx).await {
                    StashLookup::Found(index) => index,
                    StashLookup::Gone => continue,
                    StashLookup::Unreadable => return,
                };
                let drop =
                    repository.update(cx, |repository, cx| repository.stash_drop(Some(index), cx));
                match drop.await {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => {
                        Self::show_error_in(&this, "drop stashes", error, cx);
                        return;
                    }
                    Err(_) => {
                        let error = anyhow!(
                            "The repository stopped responding while dropping the stashes."
                        );
                        Self::show_error_in(&this, "drop stashes", error, cx);
                        return;
                    }
                }
            }
        })
        .detach();
    }
}

/// Mirrors the path selection the Repository API did before a question was
/// asked, so the answer applies to the files the question named.
fn paths_to_stash(
    entries: impl Iterator<Item = StatusEntry>,
    include_untracked: bool,
) -> Vec<RepoPath> {
    entries
        .filter(|entry| include_untracked || !entry.status.is_created())
        .map(|entry| entry.repo_path)
        .collect()
}

enum StashLookup {
    Found(usize),
    Gone,
    Unreadable,
}

/// Finds the stash picked before the question by its commit again, because
/// its position in the list shifts when anyone else creates or drops a stash.
async fn lookup_stash(
    workspace: &WeakEntity<Workspace>,
    repository: &Entity<Repository>,
    oid: Oid,
    cx: &mut AsyncWindowContext,
) -> StashLookup {
    let output = cx.update(|_, cx| {
        super::git_command::capture_git(
            workspace.clone(),
            repository.clone(),
            "list stashes",
            vec![
                "stash".to_owned(),
                "list".to_owned(),
                "--pretty=format:%gd%x00%H%x00%ct%x00%gs".to_owned(),
            ],
            cx,
        )
    });
    let Ok(output) = output else {
        return StashLookup::Unreadable;
    };
    let Some(output) = output.await else {
        return StashLookup::Unreadable;
    };
    let Some(stashes) = GitStash::from_str(&output).log_err() else {
        return StashLookup::Unreadable;
    };
    match stash_index(&stashes, oid) {
        Some(index) => StashLookup::Found(index),
        None => StashLookup::Gone,
    }
}

fn stash_index(stashes: &GitStash, oid: Oid) -> Option<usize> {
    stashes
        .entries
        .iter()
        .find(|entry| entry.oid == oid)
        .map(|entry| entry.index)
}

fn show_stash_changed_toast(workspace: &WeakEntity<Workspace>, cx: &mut AsyncWindowContext) {
    let Some(workspace) = workspace.upgrade() else {
        return;
    };
    workspace.update(cx, |workspace, cx| {
        struct StashChangedWhileDeciding;
        workspace.show_toast(
            Toast::new(
                NotificationId::unique::<StashChangedWhileDeciding>(),
                STASH_CHANGED_MESSAGE,
            )
            .autohide(),
            cx,
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use git::stash::StashEntry;
    use git::status::{FileStatus, StatusCode, TrackedStatus};

    fn stash_entry(index: usize, byte: u8) -> StashEntry {
        StashEntry {
            index,
            oid: Oid::from_bytes(&[byte; 20]).expect("the stash oid should be valid"),
            message: format!("stash {index}"),
            branch: Some("main".to_owned()),
            timestamp: 1,
        }
    }

    fn status_entry(path: &str, status: FileStatus) -> StatusEntry {
        StatusEntry {
            repo_path: git::repository::repo_path(path),
            status,
            diff_stat: None,
            staged_diff_stat: None,
            unstaged_diff_stat: None,
        }
    }

    #[test]
    fn test_stash_is_found_by_oid_after_the_list_moves() {
        let picked = stash_entry(0, 2);
        let others = stash_entry(1, 3);
        let stashes = GitStash {
            entries: vec![stash_entry(0, 5), stash_entry(1, 3), stash_entry(2, 2)].into(),
        };

        assert_eq!(
            stash_index(&stashes, picked.oid),
            Some(2),
            "the stash should be found at its new position"
        );
        assert_eq!(
            stash_index(&stashes, others.oid),
            Some(1),
            "each stash should be found by its own commit"
        );
        let dropped = Oid::from_bytes(&[9; 20]).expect("the stash oid should be valid");
        assert_eq!(
            stash_index(&stashes, dropped),
            None,
            "a stash that is gone should not be found"
        );
    }

    #[test]
    fn test_paths_to_stash_leave_created_files_out_unless_asked() {
        let entries = vec![
            status_entry(
                "tracked.txt",
                FileStatus::Tracked(TrackedStatus {
                    index_status: StatusCode::Unmodified,
                    worktree_status: StatusCode::Modified,
                }),
            ),
            status_entry("created.txt", FileStatus::Untracked),
        ];

        let tracked_only = paths_to_stash(entries.clone().into_iter(), false);
        assert_eq!(
            tracked_only,
            vec![git::repository::repo_path("tracked.txt")],
            "created files should be left out"
        );
        let all = paths_to_stash(entries.into_iter(), true);
        assert_eq!(all.len(), 2, "created files should be included when asked");
    }
}

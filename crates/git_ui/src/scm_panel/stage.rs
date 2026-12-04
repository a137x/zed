use super::changes::{ChangeGroup, ChangesSection};
use git::repository::RepoPath;
use gpui::App;
use gpui::Context;
use gpui::Entity;
use gpui::PromptLevel;
use gpui::WeakEntity;
use gpui::Window;
use project::git_store::Repository;
use project::git_store::RepositoryId;
use util::ResultExt as _;

impl ChangesSection {
    pub(super) fn set_staged(
        &mut self,
        repository: Entity<Repository>,
        paths: Vec<RepoPath>,
        stage: bool,
        cx: &mut Context<Self>,
    ) {
        let task = repository.update(cx, |repository, cx| {
            if stage {
                repository.stage_entries(paths, cx)
            } else {
                repository.unstage_entries(paths, cx)
            }
        });
        cx.spawn(async move |this, cx| {
            if let Err(error) = task.await {
                Self::show_error_in(&this, if stage { "add" } else { "reset" }, error, cx);
            }
        })
        .detach();
    }

    pub(super) fn set_all_staged_for(
        &mut self,
        id: RepositoryId,
        stage: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.repository(id, cx) else {
            return;
        };
        self.set_all_staged(repository, stage, cx);
    }

    pub(super) fn set_all_staged(
        &mut self,
        repository: Entity<Repository>,
        stage: bool,
        cx: &mut Context<Self>,
    ) {
        let task = if stage {
            // Conflicted files are left out so that staging everything does
            // not mark them resolved.
            let paths = repository.read_with(cx, |repository, _| {
                repository
                    .cached_status()
                    .filter(|entry| {
                        !entry.status.is_ignored()
                            && !entry.status.is_conflicted()
                            && entry.status.staging().has_unstaged()
                    })
                    .map(|entry| entry.repo_path)
                    .collect::<Vec<_>>()
            });
            repository.update(cx, |repository, cx| repository.stage_entries(paths, cx))
        } else {
            repository.update(cx, |repository, cx| repository.unstage_all(cx))
        };
        cx.spawn(async move |this, cx| {
            if let Err(error) = task.await {
                Self::show_error_in(&this, if stage { "add" } else { "reset" }, error, cx);
            }
        })
        .detach();
    }

    pub(super) fn set_folder_staged(
        &mut self,
        repository: Entity<Repository>,
        group: ChangeGroup,
        folder: RepoPath,
        cx: &mut Context<Self>,
    ) {
        let stage = group == ChangeGroup::Changes;
        let paths = self
            .folder_entries(&repository, group, &folder, cx)
            .into_iter()
            .filter(|(_, status)| !stage || !status.is_conflicted())
            .map(|(path, _)| path)
            .collect::<Vec<_>>();
        if paths.is_empty() {
            return;
        }
        self.set_staged(repository, paths, stage, cx);
    }
}

/// Stages one file, asking first when it still has unresolved conflicts.
pub(super) fn stage_file_or_ask(
    changes: WeakEntity<ChangesSection>,
    repository: Entity<Repository>,
    path: RepoPath,
    stage: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let conflicted = stage
        && repository.read_with(cx, |repository, _| {
            repository
                .cached_status()
                .any(|entry| entry.repo_path == path && entry.status.is_conflicted())
        });
    if !conflicted {
        // The click listener calls this while it is updating the section, so a
        // direct update here would ask gpui to update the same entity twice.
        cx.defer(move |cx| {
            changes
                .update(cx, |changes, cx| {
                    changes.set_staged(repository, vec![path], stage, cx)
                })
                .log_err();
        });
        return;
    }
    let display_path = path.to_string();
    let prompt = window.prompt(
        PromptLevel::Warning,
        &format!("Stage the conflicted file \"{display_path}\" anyway?"),
        Some("The file may still contain conflict markers."),
        &["Stage Changes", "Cancel"],
        cx,
    );
    cx.spawn(async move |cx| {
        if matches!(prompt.await, Ok(0)) {
            changes
                .update(cx, |changes, cx| {
                    changes.set_staged(repository, vec![path], true, cx)
                })
                .log_err();
        }
    })
    .detach();
}

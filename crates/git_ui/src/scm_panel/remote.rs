use super::RemoteOperation;
use super::changes::ChangesSection;
use super::head_check::HeadCheck;
use crate::picker_prompt;
use anyhow::anyhow;
use git::repository::Branch;
use git::repository::FetchOptions;
use git::repository::PushOptions;
use git::repository::UpstreamTracking;
use gpui::Context;
use gpui::Entity;
use gpui::PromptLevel;
use gpui::SharedString;
use gpui::TaskExt;
use gpui::Window;
use project::git_store::Repository;
use project::git_store::RepositoryId;

const SYNC_HEAD_CHANGED_MESSAGE: &str =
    "The branch or last commit changed while you were deciding. Nothing was synced.";
const PULL_HEAD_CHANGED_MESSAGE: &str =
    "The branch or last commit changed while you were deciding. Nothing was pulled.";

/// How Sync would move commits, worked out before anything runs.
struct SyncPlan {
    /// Only a branch whose upstream still exists has something to pull.
    pull_remote: Option<SharedString>,
    push_remote: SharedString,
    remote_branch: SharedString,
    push_options: Option<PushOptions>,
    /// The question to show when the push would not simply update the pulled branch.
    confirmation: Option<(String, Option<String>)>,
}

fn plan_sync(branch: &Branch, branch_name: SharedString, push_remote: SharedString) -> SyncPlan {
    let upstream = branch
        .upstream
        .as_ref()
        .filter(|upstream| matches!(upstream.tracking, UpstreamTracking::Tracked(_)));
    let pull_remote = upstream
        .and_then(|upstream| upstream.remote_name())
        .map(|name| SharedString::from(name.to_owned()));
    let remote_branch = upstream
        .and_then(|upstream| upstream.branch_name())
        .map(|name| SharedString::from(name.to_owned()))
        .unwrap_or_else(|| branch_name.clone());
    let publishes_branch = upstream.is_none();
    let confirmation = if publishes_branch {
        Some((
            format!("Publish \"{branch_name}\" to \"{push_remote}\"?"),
            Some(format!(
                "The branch has no upstream on \"{push_remote}\", so Sync will push it and set the upstream."
            )),
        ))
    } else {
        match pull_remote.as_ref() {
            Some(pull_remote) if pull_remote != &push_remote => Some((
                format!("Push \"{branch_name}\" to \"{push_remote}\"?"),
                Some(format!(
                    "Sync pulls from \"{pull_remote}\" but would push to \"{push_remote}\"."
                )),
            )),
            _ => None,
        }
    };
    SyncPlan {
        pull_remote,
        push_remote,
        remote_branch,
        push_options: publishes_branch.then_some(PushOptions::SetUpstream),
        confirmation,
    }
}

/// A pull from a picked remote must name the branch: that remote may not be
/// the one the branch tracks.
fn pull_branch_argument(branch: Option<&Branch>) -> Option<SharedString> {
    branch.map(|branch| SharedString::from(branch.name().to_owned()))
}

impl ChangesSection {
    pub(super) fn fetch_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut repositories = self
            .git_store
            .read(cx)
            .repositories()
            .values()
            .cloned()
            .collect::<Vec<_>>();
        repositories.sort_by(|left, right| {
            left.read(cx)
                .display_name()
                .as_ref()
                .cmp(right.read(cx).display_name().as_ref())
        });
        if repositories.is_empty() {
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            for repository in repositories {
                let askpass = this.update_in(cx, |this, window, cx| {
                    this.askpass_delegate("git fetch", window, cx)
                })?;
                let fetch = repository.update(cx, |repository, cx| {
                    repository.fetch(FetchOptions::All, Some(askpass), cx)
                });
                match fetch.await {
                    Ok(Ok(_)) => {}
                    Ok(Err(error)) => {
                        Self::show_error_in(&this, "fetch", error, cx);
                    }
                    Err(_) => {
                        let error = anyhow!("The repository stopped responding during fetch.");
                        Self::show_error_in(&this, "fetch", error, cx);
                    }
                }
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    pub(super) fn sync_repository(
        &mut self,
        id: RepositoryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.repository(id, cx) else {
            return;
        };
        if let Some(project) = &self.project
            && project.read(cx).is_via_collab()
        {
            let error = anyhow!("Syncing is not available in a shared project.");
            self.show_error("sync", error, cx);
            return;
        }
        let Some(branch) = repository.read(cx).branch.clone() else {
            let error = anyhow!("This repository has no branch to sync.");
            self.show_error("sync", error, cx);
            return;
        };
        let branch_name = SharedString::from(branch.name().to_owned());
        let head_check = HeadCheck::capture(repository.read(cx));
        let remotes = repository.update(cx, |repository, _| {
            repository.get_remotes(Some(branch_name.to_string()), true)
        });
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |this, cx| {
            let remotes = match remotes.await {
                Ok(Ok(remotes)) => remotes,
                Ok(Err(error)) => {
                    Self::show_error_in(&this, "sync", error, cx);
                    return anyhow::Ok(());
                }
                Err(_) => {
                    let error =
                        anyhow!("The repository stopped responding while looking for a remote.");
                    Self::show_error_in(&this, "sync", error, cx);
                    return anyhow::Ok(());
                }
            };
            let push_remote = match remotes.len() {
                0 => {
                    let error = anyhow!("No remote is configured for this repository.");
                    Self::show_error_in(&this, "sync", error, cx);
                    return anyhow::Ok(());
                }
                1 => match remotes.first() {
                    Some(remote) => remote.name.clone(),
                    None => return anyhow::Ok(()),
                },
                _ => {
                    let names = remotes
                        .iter()
                        .map(|remote| remote.name.clone())
                        .collect::<Vec<_>>();
                    let selection = cx.update(|window, cx| {
                        picker_prompt::prompt(
                            "Pick which remote to sync with",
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
                    remote.name.clone()
                }
            };

            let plan = plan_sync(&branch, branch_name.clone(), push_remote);
            if let Some((title, detail)) = &plan.confirmation {
                let answer = cx.update(|window, cx| {
                    window.prompt(
                        PromptLevel::Warning,
                        title,
                        detail.as_deref(),
                        &["Sync", "Cancel"],
                        cx,
                    )
                })?;
                if !matches!(answer.await, Ok(0)) {
                    return anyhow::Ok(());
                }
            }
            if !repository.read_with(cx, |repository, _| head_check.is_unchanged(repository)) {
                super::branch::show_head_changed_toast(&workspace, SYNC_HEAD_CHANGED_MESSAGE, cx);
                return anyhow::Ok(());
            }

            if let Some(pull_remote) = plan.pull_remote {
                let pull_askpass = this.update_in(cx, |this, window, cx| {
                    this.askpass_delegate(format!("git pull {pull_remote}"), window, cx)
                })?;
                let pull = repository.update(cx, |repository, cx| {
                    repository.pull(None, pull_remote, false, pull_askpass, cx)
                });
                match pull.await {
                    Ok(Ok(_)) => {}
                    Ok(Err(error)) => {
                        Self::show_error_in(&this, "pull", error, cx);
                        return anyhow::Ok(());
                    }
                    Err(_) => {
                        let error = anyhow!("The repository stopped responding during pull.");
                        Self::show_error_in(&this, "pull", error, cx);
                        return anyhow::Ok(());
                    }
                }
            }

            let push_askpass = this.update_in(cx, |this, window, cx| {
                this.askpass_delegate(format!("git push {}", plan.push_remote), window, cx)
            })?;
            let push = repository.update(cx, |repository, cx| {
                repository.push(
                    branch_name,
                    plan.remote_branch,
                    plan.push_remote,
                    plan.push_options,
                    push_askpass,
                    cx,
                )
            });
            match push.await {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => {
                    Self::show_error_in(&this, "push", error, cx);
                }
                Err(_) => {
                    let error = anyhow!("The repository stopped responding during push.");
                    Self::show_error_in(&this, "push", error, cx);
                }
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    pub(super) fn run_remote_operation(
        &mut self,
        repository: Entity<Repository>,
        operation: RemoteOperation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(scm_panel) = self.scm_panel.upgrade() else {
            return;
        };
        scm_panel.update(cx, |scm_panel, cx| {
            scm_panel.run_remote_operation(repository, operation, window, cx)
        });
    }

    pub(super) fn run_remote_operation_for(
        &mut self,
        id: RepositoryId,
        operation: RemoteOperation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.repository(id, cx) else {
            return;
        };
        self.run_remote_operation(repository, operation, window, cx);
    }

    pub(super) fn fetch_prune(&mut self, id: RepositoryId, cx: &mut Context<Self>) {
        let Some(repository) = self.repository(id, cx) else {
            return;
        };
        if !self.commands_available(cx) {
            return;
        }
        let fetch = repository.update(cx, |repository, _| {
            repository.run_git_command("fetch", vec!["fetch".to_owned(), "--prune".to_owned()])
        });
        cx.spawn(async move |this, cx| match fetch.await {
            Ok(Ok(_)) => {}
            Ok(Err(error)) => {
                Self::show_error_in(&this, "fetch", error, cx);
            }
            Err(_) => {
                let error = anyhow!("The repository stopped responding during fetch.");
                Self::show_error_in(&this, "fetch", error, cx);
            }
        })
        .detach();
    }

    pub(super) fn fetch_all_remotes(
        &mut self,
        id: RepositoryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.repository(id, cx) else {
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            let askpass = this.update_in(cx, |this, window, cx| {
                this.askpass_delegate("git fetch", window, cx)
            })?;
            let fetch = repository.update(cx, |repository, cx| {
                repository.fetch(FetchOptions::All, Some(askpass), cx)
            });
            match fetch.await {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => {
                    Self::show_error_in(&this, "fetch", error, cx);
                }
                Err(_) => {
                    let error = anyhow!("The repository stopped responding during fetch.");
                    Self::show_error_in(&this, "fetch", error, cx);
                }
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    pub(super) fn pull_from(
        &mut self,
        id: RepositoryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.repository(id, cx) else {
            return;
        };
        let Some(branch) = repository.read(cx).branch.clone() else {
            self.show_notice("This repository has no branch to pull.", cx);
            return;
        };
        let head_check = HeadCheck::capture(repository.read(cx));
        let remotes = repository.update(cx, |repository, _| repository.get_remotes(None, false));
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |this, cx| {
            let remotes = match remotes.await {
                Ok(Ok(remotes)) => remotes,
                Ok(Err(error)) => {
                    Self::show_error_in(&this, "pull", error, cx);
                    return anyhow::Ok(());
                }
                Err(_) => {
                    let error =
                        anyhow!("The repository stopped responding while looking for a remote.");
                    Self::show_error_in(&this, "pull", error, cx);
                    return anyhow::Ok(());
                }
            };
            if remotes.is_empty() {
                let error = anyhow!("No remote is configured for this repository.");
                Self::show_error_in(&this, "pull", error, cx);
                return anyhow::Ok(());
            }
            let names = remotes
                .iter()
                .map(|remote| remote.name.clone())
                .collect::<Vec<_>>();
            let selection = cx.update(|window, cx| {
                picker_prompt::prompt(
                    "Pick a remote to pull from",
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
            if !repository.read_with(cx, |repository, _| head_check.is_unchanged(repository)) {
                super::branch::show_head_changed_toast(&workspace, PULL_HEAD_CHANGED_MESSAGE, cx);
                return anyhow::Ok(());
            }
            let askpass = this.update_in(cx, |this, window, cx| {
                this.askpass_delegate(format!("git pull {}", remote.name), window, cx)
            })?;
            let pull_branch = pull_branch_argument(Some(&branch));
            let pull = repository.update(cx, |repository, cx| {
                repository.pull(pull_branch, remote.name.clone(), false, askpass, cx)
            });
            match pull.await {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => {
                    Self::show_error_in(&this, "pull", error, cx);
                }
                Err(_) => {
                    let error = anyhow!("The repository stopped responding during pull.");
                    Self::show_error_in(&this, "pull", error, cx);
                }
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    pub(super) fn push_to(
        &mut self,
        id: RepositoryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.repository(id, cx) else {
            return;
        };
        let Some(branch) = repository.read(cx).branch.clone() else {
            let error = anyhow!("This repository has no branch to push.");
            self.show_error("push", error, cx);
            return;
        };
        let branch_name = SharedString::from(branch.name().to_owned());
        let remotes = repository.update(cx, |repository, _| repository.get_remotes(None, true));
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |this, cx| {
            let remotes = match remotes.await {
                Ok(Ok(remotes)) => remotes,
                Ok(Err(error)) => {
                    Self::show_error_in(&this, "push", error, cx);
                    return anyhow::Ok(());
                }
                Err(_) => {
                    let error =
                        anyhow!("The repository stopped responding while looking for a remote.");
                    Self::show_error_in(&this, "push", error, cx);
                    return anyhow::Ok(());
                }
            };
            if remotes.is_empty() {
                let error = anyhow!("No remote is configured for this repository.");
                Self::show_error_in(&this, "push", error, cx);
                return anyhow::Ok(());
            }
            let names = remotes
                .iter()
                .map(|remote| remote.name.clone())
                .collect::<Vec<_>>();
            let selection = cx.update(|window, cx| {
                picker_prompt::prompt("Pick a remote to push to", names, workspace, window, cx)
            })?;
            let Some(selection) = selection.await else {
                return anyhow::Ok(());
            };
            let Some(remote) = remotes.get(selection) else {
                return anyhow::Ok(());
            };
            let askpass = this.update_in(cx, |this, window, cx| {
                this.askpass_delegate(format!("git push {}", remote.name), window, cx)
            })?;
            let upstream = branch.upstream.clone();
            let options = match &upstream {
                Some(upstream) if matches!(&upstream.tracking, UpstreamTracking::Gone) => {
                    Some(PushOptions::SetUpstream)
                }
                None => Some(PushOptions::SetUpstream),
                Some(_) => None,
            };
            // Pushing to a chosen remote uses the local branch name so a branch
            // tracking a differently named upstream cannot update that branch.
            let push = repository.update(cx, |repository, cx| {
                repository.push(
                    branch_name.clone(),
                    branch_name.clone(),
                    remote.name.clone(),
                    options,
                    askpass,
                    cx,
                )
            });
            match push.await {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => {
                    Self::show_error_in(&this, "push", error, cx);
                }
                Err(_) => {
                    let error = anyhow!("The repository stopped responding during push.");
                    Self::show_error_in(&this, "push", error, cx);
                }
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    pub(super) fn add_remote(
        &mut self,
        id: RepositoryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.repository(id, cx) else {
            return;
        };
        let name_prompt = super::text_prompt::prompt(
            "Add Remote",
            "Remote name",
            self.workspace.clone(),
            window,
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let Some(name) = name_prompt.await else {
                return anyhow::Ok(());
            };
            let name = name.trim().to_owned();
            if name.is_empty() {
                return anyhow::Ok(());
            }
            let url_prompt = this.update_in(cx, |this, window, cx| {
                super::text_prompt::prompt(
                    format!("Add Remote \"{name}\""),
                    "Remote URL",
                    this.workspace.clone(),
                    window,
                    cx,
                )
            })?;
            let Some(url) = url_prompt.await else {
                return anyhow::Ok(());
            };
            let url = url.trim().to_owned();
            if url.is_empty() {
                return anyhow::Ok(());
            }
            let creation =
                repository.update(cx, |repository, _| repository.create_remote(name, url));
            match creation.await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    Self::show_error_in(&this, "add remote", error, cx);
                }
                Err(_) => {
                    let error =
                        anyhow!("The repository stopped responding while adding the remote.");
                    Self::show_error_in(&this, "add remote", error, cx);
                }
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    pub(super) fn remove_remote(
        &mut self,
        id: RepositoryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.repository(id, cx) else {
            return;
        };
        let repository_name = repository.read(cx).display_name();
        let remotes = repository.update(cx, |repository, _| repository.get_remotes(None, false));
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |this, cx| {
            let remotes = match remotes.await {
                Ok(Ok(remotes)) => remotes,
                Ok(Err(error)) => {
                    Self::show_error_in(&this, "remove remote", error, cx);
                    return anyhow::Ok(());
                }
                Err(_) => {
                    let error =
                        anyhow!("The repository stopped responding while looking for a remote.");
                    Self::show_error_in(&this, "remove remote", error, cx);
                    return anyhow::Ok(());
                }
            };
            if remotes.is_empty() {
                let error = anyhow!("No remote is configured for this repository.");
                Self::show_error_in(&this, "remove remote", error, cx);
                return anyhow::Ok(());
            }
            let names = remotes
                .iter()
                .map(|remote| remote.name.clone())
                .collect::<Vec<SharedString>>();
            let selection = cx.update(|window, cx| {
                picker_prompt::prompt(
                    "Pick a remote to remove",
                    names.clone(),
                    workspace.clone(),
                    window,
                    cx,
                )
            })?;
            let Some(selection) = selection.await else {
                return anyhow::Ok(());
            };
            let Some(remote_name) = names.get(selection) else {
                return anyhow::Ok(());
            };
            let remote_name = remote_name.to_string();
            let prompt = this.update_in(cx, |_this, window, cx| {
                window.prompt(
                    PromptLevel::Warning,
                    &format!("Remove remote \"{remote_name}\" from \"{repository_name}\"?"),
                    Some("Only the remote configuration is removed; branches on the server stay."),
                    &["Remove Remote", "Cancel"],
                    cx,
                )
            })?;
            if !matches!(prompt.await, Ok(0)) {
                return anyhow::Ok(());
            }
            let removal =
                repository.update(cx, |repository, _| repository.remove_remote(remote_name));
            match removal.await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    Self::show_error_in(&this, "remove remote", error, cx);
                }
                Err(_) => {
                    let error =
                        anyhow!("The repository stopped responding while removing the remote.");
                    Self::show_error_in(&this, "remove remote", error, cx);
                }
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    pub(super) fn publish_branch(
        &mut self,
        id: RepositoryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.repository(id, cx) else {
            return;
        };
        let branches = repository.update(cx, |repository, _| repository.branches());
        let remotes = repository.update(cx, |repository, _| repository.get_remotes(None, true));
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |this, cx| {
            let branches = match branches.await {
                Ok(Ok(branches)) => branches,
                Ok(Err(error)) => {
                    Self::show_error_in(&this, "publish", error, cx);
                    return anyhow::Ok(());
                }
                Err(_) => {
                    let error =
                        anyhow!("The repository stopped responding while listing branches.");
                    Self::show_error_in(&this, "publish", error, cx);
                    return anyhow::Ok(());
                }
            };
            let branch_names = branches
                .branches
                .into_iter()
                .filter(|branch| !branch.is_remote() && branch.upstream.is_none())
                .map(|branch| SharedString::from(branch.name().to_owned()))
                .collect::<Vec<SharedString>>();
            if branch_names.is_empty() {
                let error = anyhow!("Every local branch is already published.");
                Self::show_error_in(&this, "publish", error, cx);
                return anyhow::Ok(());
            }
            let selection = cx.update(|window, cx| {
                picker_prompt::prompt(
                    "Pick a branch to publish",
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

            let remotes = match remotes.await {
                Ok(Ok(remotes)) => remotes,
                Ok(Err(error)) => {
                    Self::show_error_in(&this, "publish", error, cx);
                    return anyhow::Ok(());
                }
                Err(_) => {
                    let error =
                        anyhow!("The repository stopped responding while looking for a remote.");
                    Self::show_error_in(&this, "publish", error, cx);
                    return anyhow::Ok(());
                }
            };
            let remote_name = match remotes.len() {
                0 => {
                    let error = anyhow!("No remote is configured for this repository.");
                    Self::show_error_in(&this, "publish", error, cx);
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
                            "Pick a remote to publish to",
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

            let askpass = this.update_in(cx, |this, window, cx| {
                this.askpass_delegate(format!("git push {remote_name}"), window, cx)
            })?;
            let push = repository.update(cx, |repository, cx| {
                repository.push(
                    SharedString::from(branch_name.clone()),
                    SharedString::from(branch_name.clone()),
                    SharedString::from(remote_name.clone()),
                    Some(PushOptions::SetUpstream),
                    askpass,
                    cx,
                )
            });
            match push.await {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => {
                    Self::show_error_in(&this, "publish", error, cx);
                }
                Err(_) => {
                    let error = anyhow!("The repository stopped responding during push.");
                    Self::show_error_in(&this, "publish", error, cx);
                }
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use git::repository::Upstream;
    use git::repository::UpstreamTrackingStatus;

    fn tracked() -> UpstreamTracking {
        UpstreamTracking::Tracked(UpstreamTrackingStatus {
            ahead: 0,
            behind: 0,
        })
    }

    fn upstream(remote_branch: &str, tracking: UpstreamTracking) -> Upstream {
        Upstream {
            ref_name: format!("refs/remotes/{remote_branch}").into(),
            tracking,
        }
    }

    fn branch(upstream: Option<Upstream>) -> Branch {
        Branch {
            is_head: true,
            ref_name: "refs/heads/feature".into(),
            upstream,
            most_recent_commit: None,
        }
    }

    #[test]
    fn test_sync_skips_the_pull_without_a_live_upstream() {
        for upstream in [
            None,
            Some(upstream("origin/feature", UpstreamTracking::Gone)),
        ] {
            let plan = plan_sync(&branch(upstream), "feature".into(), "origin".into());
            assert_eq!(
                plan.pull_remote, None,
                "a branch without a live upstream must not be pulled"
            );
            assert_eq!(
                plan.push_options,
                Some(PushOptions::SetUpstream),
                "a new branch should be published upstream"
            );
            let (title, detail) = plan
                .confirmation
                .expect("publishing a branch should be confirmed");
            assert!(
                title.contains("feature") && title.contains("origin"),
                "the question should name the branch and the remote: {title}"
            );
            assert!(
                detail
                    .expect("the question should explain the missing upstream")
                    .contains("origin"),
                "the detail should name the remote the branch is published to"
            );
        }
    }

    #[test]
    fn test_sync_pulls_from_a_live_upstream_without_asking() {
        let plan = plan_sync(
            &branch(Some(upstream("origin/feature", tracked()))),
            "feature".into(),
            "origin".into(),
        );
        assert_eq!(plan.pull_remote, Some(SharedString::from("origin")));
        assert_eq!(plan.remote_branch.as_str(), "feature");
        assert_eq!(plan.push_options, None);
        assert!(
            plan.confirmation.is_none(),
            "sync should not ask when it pushes where it pulls from"
        );
    }

    #[test]
    fn test_sync_asks_when_the_push_remote_differs_from_the_pull_remote() {
        let plan = plan_sync(
            &branch(Some(upstream("origin/feature", tracked()))),
            "feature".into(),
            "fork".into(),
        );
        assert_eq!(plan.pull_remote, Some(SharedString::from("origin")));
        assert_eq!(plan.remote_branch.as_str(), "feature");
        assert_eq!(plan.push_options, None);
        assert_ne!(
            plan.push_options,
            Some(PushOptions::Force),
            "sync must never force a push"
        );
        let (title, detail) = plan
            .confirmation
            .expect("a different push remote should be confirmed");
        assert!(
            title.contains("feature") && title.contains("fork"),
            "the question should name the branch and the push remote: {title}"
        );
        assert!(
            detail
                .expect("the question should explain the different remotes")
                .contains("origin"),
            "the detail should name the pull remote"
        );
    }

    #[test]
    fn test_pull_from_names_the_branch_for_the_chosen_remote() {
        let tracked_branch = branch(Some(upstream("origin/feature", tracked())));
        assert_eq!(
            pull_branch_argument(Some(&tracked_branch)),
            Some(SharedString::from("feature")),
            "a remote other than the tracked one still needs the branch named"
        );
        let unpublished = branch(None);
        assert_eq!(
            pull_branch_argument(Some(&unpublished)),
            Some(SharedString::from("feature")),
            "pulling a branch without an upstream should still name the branch"
        );
        assert_eq!(pull_branch_argument(None), None);
    }
}

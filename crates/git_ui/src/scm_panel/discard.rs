use super::changes::{ChangeGroup, ChangesSection, trash_path};
use super::head_check::HeadCheck;
use anyhow::anyhow;
use futures::channel::oneshot;
use git::repository::DiffType;
use git::repository::RepoPath;
use git::status::FileStatus;
use git::status::StatusCode;
use gpui::AsyncWindowContext;
use gpui::ClipboardItem;
use gpui::Context;
use gpui::Entity;
use gpui::PromptLevel;
use gpui::SharedString;
use gpui::WeakEntity;
use gpui::Window;
use project::git_store::Repository;
use project::git_store::RepositoryId;
use project::{Fs, MTime, Metadata};
use std::sync::Arc;
use workspace::Toast;
use workspace::Workspace;
use workspace::notifications::NotificationId;

const FILES_CHANGED_MESSAGE: &str =
    "The files changed while you were deciding. Nothing was discarded.";
const CHECKOUT_BATCH_SIZE: usize = 200;

/// What a discard was asked to cover, so the same files can be looked up again
/// after the question.
#[derive(Clone)]
enum DiscardScope {
    Path(RepoPath),
    Folder { group: ChangeGroup, path: RepoPath },
    Group(ChangeGroup),
    AllChanges,
}

impl DiscardScope {
    fn entries(&self, repository: &Repository) -> Vec<(RepoPath, FileStatus)> {
        match self {
            Self::Path(path) => repository
                .status_for_path(path)
                .map(|entry| vec![(entry.repo_path.clone(), entry.status)])
                .unwrap_or_default(),
            Self::Folder { group, path } => repository
                .cached_status()
                .filter(|entry| {
                    !entry.status.is_ignored()
                        && group.includes(entry.status)
                        && entry.repo_path.starts_with(path)
                })
                .map(|entry| (entry.repo_path.clone(), entry.status))
                .collect(),
            Self::Group(group) => repository
                .cached_status()
                .filter(|entry| !entry.status.is_ignored() && group.includes(entry.status))
                .map(|entry| (entry.repo_path.clone(), entry.status))
                .collect(),
            Self::AllChanges => repository
                .cached_status()
                .filter(|entry| {
                    !entry.status.is_ignored() && ChangeGroup::Changes.includes(entry.status)
                })
                .map(|entry| (entry.repo_path.clone(), entry.status))
                .collect(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileMetadata {
    len: u64,
    mtime: MTime,
    is_symlink: bool,
    is_dir: bool,
}

impl From<Metadata> for FileMetadata {
    fn from(metadata: Metadata) -> Self {
        Self {
            len: metadata.len,
            mtime: metadata.mtime,
            is_symlink: metadata.is_symlink,
            is_dir: metadata.is_dir,
        }
    }
}

struct DiscardFile {
    path: RepoPath,
    status: FileStatus,
    metadata: Option<FileMetadata>,
}

struct DiscardSnapshot {
    head: HeadCheck,
    files: Vec<DiscardFile>,
}

impl ChangesSection {
    pub(super) fn discard(
        &mut self,
        repository: Entity<Repository>,
        path: RepoPath,
        group: ChangeGroup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if group != ChangeGroup::Changes {
            return;
        }
        let Some(status) = repository
            .read(cx)
            .cached_status()
            .find(|entry| entry.repo_path == path)
            .map(|entry| entry.status)
        else {
            return;
        };
        let file_name = path
            .file_name()
            .map(|name| name.to_owned())
            .unwrap_or_else(|| path.display(self.path_style).to_string());
        let (message, confirm) = if status.is_untracked() {
            (format!("Trash \"{file_name}\"?"), "Trash")
        } else {
            (format!("Discard changes to \"{file_name}\"?"), "Discard")
        };
        let prompt = window.prompt(
            PromptLevel::Warning,
            &message,
            None,
            &[confirm, "Cancel"],
            cx,
        );
        let scope = DiscardScope::Path(path.clone());
        self.ask_then_discard(repository, scope, vec![(path, status)], prompt, window, cx);
    }

    pub(super) fn discard_folder(
        &mut self,
        repository: Entity<Repository>,
        group: ChangeGroup,
        folder: RepoPath,
        name: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if group != ChangeGroup::Changes {
            return;
        }
        let entries = self.folder_entries(&repository, group, &folder, cx);
        if entries.is_empty() {
            return;
        }
        let count = entries.len();
        let message = format!("Discard changes to \"{name}\" ({count} files)?");
        let prompt = window.prompt(
            PromptLevel::Warning,
            &message,
            None,
            &["Discard", "Cancel"],
            cx,
        );
        let scope = DiscardScope::Folder {
            group,
            path: folder,
        };
        self.ask_then_discard(repository, scope, entries, prompt, window, cx);
    }

    pub(super) fn discard_all(
        &mut self,
        repository: Entity<Repository>,
        group: ChangeGroup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if group != ChangeGroup::Changes {
            return;
        }
        let scope = DiscardScope::Group(group);
        let entries = scope.entries(repository.read(cx));
        if entries.is_empty() {
            return;
        }
        let count = entries.len();
        let message = format!("Discard changes to {count} files?");
        let prompt = window.prompt(
            PromptLevel::Warning,
            &message,
            None,
            &["Discard", "Cancel"],
            cx,
        );
        self.ask_then_discard(repository, scope, entries, prompt, window, cx);
    }

    pub(super) fn discard_all_changes(
        &mut self,
        id: RepositoryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.repository(id, cx) else {
            return;
        };
        let scope = DiscardScope::AllChanges;
        let entries = scope.entries(repository.read(cx));
        if entries.is_empty() {
            return;
        }
        let count = entries.len();
        let name = repository.read(cx).display_name();
        let prompt = window.prompt(
            PromptLevel::Warning,
            &format!("Discard all changes in \"{name}\" ({count} files)?"),
            None,
            &["Discard All", "Cancel"],
            cx,
        );
        self.ask_then_discard(repository, scope, entries, prompt, window, cx);
    }

    fn ask_then_discard(
        &mut self,
        repository: Entity<Repository>,
        scope: DiscardScope,
        entries: Vec<(RepoPath, FileStatus)>,
        prompt: oneshot::Receiver<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = self.workspace.clone();
        let fs = self
            .project
            .as_ref()
            .map(|project| project.read(cx).fs().clone());
        cx.spawn_in(window, async move |this, cx| {
            let snapshot = match fs.clone() {
                Some(fs) => capture_snapshot(&fs, &repository, entries, cx).await,
                None => Err(anyhow!("Could not check the files before discarding them.")),
            };
            if !matches!(prompt.await, Ok(0)) {
                return;
            }
            let snapshot = match snapshot {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    Self::show_error_in(&this, "discard", error, cx);
                    return;
                }
            };
            let unchanged = match fs {
                Some(fs) => snapshot_is_current(&fs, &repository, &scope, &snapshot, cx).await,
                None => Ok(false),
            };
            match unchanged {
                Ok(true) => {}
                Ok(false) => {
                    show_files_changed_toast(&workspace, cx);
                    return;
                }
                Err(error) => {
                    Self::show_error_in(&this, "discard", error, cx);
                    return;
                }
            }
            if let Err(error) = discard_files(&workspace, &repository, snapshot, cx).await {
                Self::show_error_in(&this, "discard", error, cx);
            }
        })
        .detach();
    }

    pub(super) fn copy_changes_patch(&mut self, id: RepositoryId, cx: &mut Context<Self>) {
        let Some(repository) = self.repository(id, cx) else {
            return;
        };
        let diff = repository.update(cx, |repository, cx| {
            repository.diff(DiffType::HeadToWorktree, cx)
        });
        cx.spawn(async move |this, cx| match diff.await {
            Ok(Ok(patch)) => {
                cx.update(|cx| cx.write_to_clipboard(ClipboardItem::new_string(patch)));
            }
            Ok(Err(error)) => {
                Self::show_error_in(&this, "copy changes", error, cx);
            }
            Err(_) => {
                let error = anyhow!("The repository stopped responding while computing the diff.");
                Self::show_error_in(&this, "copy changes", error, cx);
            }
        })
        .detach();
    }
}

async fn capture_snapshot(
    fs: &Arc<dyn Fs>,
    repository: &Entity<Repository>,
    entries: Vec<(RepoPath, FileStatus)>,
    cx: &mut AsyncWindowContext,
) -> anyhow::Result<DiscardSnapshot> {
    let head = repository.read_with(cx, |repository, _| HeadCheck::capture(repository));
    let mut files = Vec::with_capacity(entries.len());
    for (path, status) in entries {
        let absolute_path =
            repository.read_with(cx, |repository, _| repository.repo_path_to_abs_path(&path));
        let metadata = fs.metadata(&absolute_path).await?.map(FileMetadata::from);
        files.push(DiscardFile {
            path,
            status,
            metadata,
        });
    }
    Ok(DiscardSnapshot { head, files })
}

async fn snapshot_is_current(
    fs: &Arc<dyn Fs>,
    repository: &Entity<Repository>,
    scope: &DiscardScope,
    snapshot: &DiscardSnapshot,
    cx: &mut AsyncWindowContext,
) -> anyhow::Result<bool> {
    let entries_unchanged = repository.read_with(cx, |repository, _| {
        if !snapshot.head.is_unchanged(repository) {
            return false;
        }
        let mut current = scope.entries(repository);
        current.sort_by(|left, right| left.0.cmp(&right.0));
        let mut expected = snapshot
            .files
            .iter()
            .map(|file| (file.path.clone(), file.status))
            .collect::<Vec<_>>();
        expected.sort_by(|left, right| left.0.cmp(&right.0));
        current == expected
    });
    if !entries_unchanged {
        return Ok(false);
    }
    for file in &snapshot.files {
        let absolute_path = repository.read_with(cx, |repository, _| {
            repository.repo_path_to_abs_path(&file.path)
        });
        let metadata = fs.metadata(&absolute_path).await?.map(FileMetadata::from);
        if metadata != file.metadata {
            return Ok(false);
        }
    }
    Ok(true)
}

fn needs_unstage(status: FileStatus) -> bool {
    status.is_conflicted()
        || matches!(
            status,
            FileStatus::Tracked(tracked) if tracked.index_status == StatusCode::Deleted
        )
}

async fn discard_files(
    workspace: &WeakEntity<Workspace>,
    repository: &Entity<Repository>,
    snapshot: DiscardSnapshot,
    cx: &mut AsyncWindowContext,
) -> anyhow::Result<()> {
    let mut untracked = Vec::new();
    let mut to_unstage = Vec::new();
    let mut to_restore = Vec::new();
    for file in snapshot.files {
        if file.status.is_untracked() {
            untracked.push(file.path);
        } else {
            if needs_unstage(file.status) {
                to_unstage.push(file.path.clone());
            }
            to_restore.push(file.path);
        }
    }
    for chunk in to_unstage.chunks(CHECKOUT_BATCH_SIZE) {
        let unstage = repository.update(cx, |repository, cx| {
            repository.unstage_entries(chunk.to_vec(), cx)
        });
        unstage.await?;
    }
    for chunk in to_restore.chunks(CHECKOUT_BATCH_SIZE) {
        let checkout = repository.update(cx, |repository, cx| {
            repository.checkout_files(None, chunk.to_vec(), cx)
        });
        checkout.await?;
    }
    // Untracked files go last: a failed restore must not leave them gone.
    for path in untracked {
        trash_path(workspace, repository, &path, cx).await?;
    }
    Ok(())
}

fn show_files_changed_toast(workspace: &WeakEntity<Workspace>, cx: &mut AsyncWindowContext) {
    let Some(workspace) = workspace.upgrade() else {
        return;
    };
    workspace.update(cx, |workspace, cx| {
        struct FilesChangedWhileDeciding;
        workspace.show_toast(
            Toast::new(
                NotificationId::unique::<FilesChangedWhileDeciding>(),
                FILES_CHANGED_MESSAGE,
            )
            .autohide(),
            cx,
        );
    });
}

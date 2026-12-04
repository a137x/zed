//! The "Changes" section of the Source Control panel: one block per repository
//! with its uncommitted changes.

use super::ScmPanel;
use super::SerializedCollapsedDirectory;
use super::settings::CodeGitPanelSettings;
use super::stage::stage_file_or_ask;
use super::tree;
use super::tree::TreeRow;
use crate::branch_picker;
use crate::git_panel::GitStatusEntry;
use crate::git_panel::git_commit_editor_style;
use crate::git_panel::show_error_toast;
use crate::git_status_icon;
use crate::staged_diff::StagedDiff;
use crate::unstaged_diff::UnstagedDiff;
use askpass::AskPassDelegate;
use editor::Editor;
use editor::EditorElement;
use editor::EditorMode;
use editor::MultiBuffer;
use file_icons::FileIcons;
use git::repository::LogSource;
use git::repository::RepoPath;
use git::status::FileStatus;
use git::status::StatusCode;
use git_ui_core::askpass_modal::AskPassModal;
use gpui::Anchor;
use gpui::AnyElement;
use gpui::App;
use gpui::AsyncWindowContext;
use gpui::ClipboardItem;
use gpui::Context;
use gpui::DismissEvent;
use gpui::Empty;
use gpui::Entity;
use gpui::Focusable;
use gpui::FontWeight;
use gpui::ListAlignment;
use gpui::ListOffset;
use gpui::ListState;
use gpui::MouseButton;
use gpui::MouseDownEvent;
use gpui::Pixels;
use gpui::Point;
use gpui::Render;
use gpui::SharedString;
use gpui::Subscription;
use gpui::Task;
use gpui::TaskExt;
use gpui::WeakEntity;
use gpui::Window;
use gpui::anchored;
use gpui::deferred;
use gpui::list;
use gpui::px;
use language::BufferEvent;
use project::Project;
use project::git_store::CommitDataState;
use project::git_store::GitStore;
use project::git_store::GitStoreEvent;
use project::git_store::Repository;
use project::git_store::RepositoryEvent;
use project::git_store::RepositoryId;
use project::git_store::StatusEntry;
use serde::{Deserialize, Serialize};
use settings::CodeGitPanelSortBy;
use settings::Settings as _;
use settings::SettingsStore;
use settings::StatusStyle;
use std::collections::HashMap;
use std::collections::HashSet;
use std::rc::Rc;
use std::str::FromStr as _;
use std::time::Duration;
use theme_settings::ThemeSettings;
use ui::Button;
use ui::ContextMenu;
use ui::IconButton;
use ui::PopoverMenu;
use ui::SplitButton;
use ui::Tooltip;
use ui::prelude::*;
use util::ResultExt as _;
use util::paths::PathStyle;
use workspace::Toast;
use workspace::Workspace;
use workspace::notifications::NotificationId;

const ROW_HEIGHT: Pixels = px(22.);
const MESSAGE_MIN_LINES: usize = 2;
const MESSAGE_MAX_LINES: usize = 6;
const ROWS_REBUILD_DELAY: Duration = Duration::from_millis(50);

pub(super) struct ChangesSection {
    pub(super) git_store: Entity<GitStore>,
    pub(super) project: Option<Entity<Project>>,
    pub(super) workspace: WeakEntity<Workspace>,
    pub(super) scm_panel: WeakEntity<ScmPanel>,
    pub(super) path_style: PathStyle,
    list_state: ListState,
    /// Cached rows per repository, kept in display order. An event for one
    /// repository replaces only its block instead of rebuilding every row.
    row_blocks: Vec<(RepositoryId, Rc<Vec<ChangeRow>>)>,
    dirty_repositories: HashSet<RepositoryId>,
    all_rows_dirty: bool,
    rebuild_task: Option<Task<()>>,
    panel_visible: bool,
    pub(super) expanded_repositories: HashSet<RepositoryId>,
    hidden_repositories: HashSet<RepositoryId>,
    pub(super) collapsed_directories: HashSet<(RepositoryId, ChangeGroup, RepoPath)>,
    /// Saved filters, keyed by work directory, waiting for their repository.
    restored_expanded_repositories: HashSet<String>,
    restored_collapsed_directories: HashSet<SerializedCollapsedDirectory>,
    pub(super) commit_editors: HashMap<RepositoryId, Entity<Editor>>,
    loading_commit_editors: HashSet<RepositoryId>,
    pub(super) failed_commit_editors: HashSet<RepositoryId>,
    pub(super) focus_commit_editors: HashSet<RepositoryId>,
    pub(super) committing_repositories: HashSet<RepositoryId>,
    placeholders: HashMap<RepositoryId, SharedString>,
    message_subscriptions: HashMap<RepositoryId, Subscription>,
    context_menu: Option<DeployedContextMenu>,
    _subscription: Subscription,
    _settings_subscription: Subscription,
    #[cfg(test)]
    row_rebuild_counts: HashMap<RepositoryId, usize>,
    #[cfg(test)]
    commit_editor_load_attempts: HashMap<RepositoryId, usize>,
}

struct DeployedContextMenu {
    menu: Entity<ContextMenu>,
    position: Point<Pixels>,
    _subscription: Subscription,
}

#[derive(Clone)]
enum ChangeRow {
    Repository {
        id: RepositoryId,
        name: SharedString,
        branch: Option<SharedString>,
        expanded: bool,
    },
    Message {
        id: RepositoryId,
    },
    CommitButton {
        id: RepositoryId,
    },
    GroupHeader {
        id: RepositoryId,
        group: ChangeGroup,
        count: usize,
    },
    Folder {
        id: RepositoryId,
        group: ChangeGroup,
        path: RepoPath,
        name: SharedString,
        depth: usize,
        expanded: bool,
    },
    File {
        id: RepositoryId,
        group: ChangeGroup,
        path: RepoPath,
        status: FileStatus,
        /// Indentation depth in tree view; `None` renders the flat row.
        depth: Option<usize>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(super) enum ChangeGroup {
    Staged,
    Changes,
}

impl ChangeGroup {
    fn label(self) -> &'static str {
        match self {
            ChangeGroup::Staged => "Staged Changes",
            ChangeGroup::Changes => "Changes",
        }
    }

    pub(super) fn includes(self, status: FileStatus) -> bool {
        match self {
            ChangeGroup::Staged => status.staging().has_staged(),
            ChangeGroup::Changes => status.staging().has_unstaged(),
        }
    }

    fn stage_label(self) -> &'static str {
        match self {
            ChangeGroup::Staged => "Unstage Changes",
            ChangeGroup::Changes => "Stage Changes",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CommitMode {
    /// The Commit button: commit what is staged, or stage everything first
    /// when nothing is staged.
    Default,
    /// Commit only the staged files; do nothing when none are staged.
    StagedOnly,
    /// Stage every change first, then commit.
    All,
}

#[derive(Clone, Copy)]
pub(super) struct CommitKind {
    pub(super) mode: CommitMode,
    pub(super) amend: bool,
    pub(super) signoff: bool,
    pub(super) push_after_commit: bool,
}

impl CommitKind {
    const fn new(mode: CommitMode, amend: bool, signoff: bool) -> Self {
        Self {
            mode,
            amend,
            signoff,
            push_after_commit: false,
        }
    }

    pub(super) const COMMIT: Self = Self::new(CommitMode::Default, false, false);
    pub(super) const STAGED: Self = Self::new(CommitMode::StagedOnly, false, false);
    pub(super) const ALL: Self = Self::new(CommitMode::All, false, false);
    pub(super) const COMMIT_AMEND: Self = Self::new(CommitMode::Default, true, false);
    pub(super) const STAGED_AMEND: Self = Self::new(CommitMode::StagedOnly, true, false);
    pub(super) const ALL_AMEND: Self = Self::new(CommitMode::All, true, false);
    pub(super) const COMMIT_SIGNED_OFF: Self = Self::new(CommitMode::Default, false, true);
    pub(super) const STAGED_SIGNED_OFF: Self = Self::new(CommitMode::StagedOnly, false, true);
    pub(super) const ALL_SIGNED_OFF: Self = Self::new(CommitMode::All, false, true);
    pub(super) const COMMIT_AND_PUSH: Self = Self {
        push_after_commit: true,
        ..Self::COMMIT
    };
}

#[derive(Clone, Copy)]
pub(super) enum StashAction {
    Apply,
    Pop,
    Drop,
    View,
}

pub(super) fn local_tag_names(output: &str) -> Vec<SharedString> {
    output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(SharedString::from)
        .collect()
}

pub(super) fn remote_tag_names(output: &str) -> Vec<SharedString> {
    output
        .lines()
        .filter_map(|line| {
            let (_, ref_name) = line.split_once('\t')?;
            let name = ref_name.strip_prefix("refs/tags/")?;
            (!name.ends_with("^{}")).then(|| SharedString::from(name.to_owned()))
        })
        .collect()
}

impl ChangesSection {
    pub(super) fn new(
        git_store: Entity<GitStore>,
        project: Option<Entity<Project>>,
        path_style: PathStyle,
        workspace: WeakEntity<Workspace>,
        scm_panel: WeakEntity<ScmPanel>,
        restored_filters: Option<(HashSet<String>, HashSet<SerializedCollapsedDirectory>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut expanded_repositories = HashSet::default();
        let (restored_expanded_repositories, restored_collapsed_directories) =
            match restored_filters {
                Some(restored_filters) => restored_filters,
                None => {
                    if let Some(repository) = git_store.read(cx).active_repository() {
                        expanded_repositories.insert(repository.read(cx).id);
                    }
                    (HashSet::default(), HashSet::default())
                }
            };
        let subscription = cx.subscribe_in(&git_store, window, |this, _, event, window, cx| {
            if matches!(event, GitStoreEvent::RepositoryUpdated(_, _, _)) {
                this.rebuild_stale_commit_editors(window, cx);
            }
            match event {
                GitStoreEvent::RepositoryUpdated(
                    id,
                    RepositoryEvent::StatusesChanged
                    | RepositoryEvent::HeadChanged
                    | RepositoryEvent::BranchListChanged,
                    _,
                ) => this.mark_rows_dirty(Some(*id), window, cx),
                GitStoreEvent::RepositoryAdded
                | GitStoreEvent::RepositoryRemoved(_)
                | GitStoreEvent::ConflictsUpdated => this.mark_rows_dirty(None, window, cx),
                _ => {}
            }
        });
        let settings_subscription =
            cx.observe_global_in::<SettingsStore>(window, |this, window, cx| {
                this.mark_rows_dirty(None, window, cx);
            });
        let mut this = Self {
            git_store,
            project,
            workspace,
            scm_panel,
            path_style,
            list_state: ListState::new(0, ListAlignment::Top, px(1000.)),
            row_blocks: Vec::new(),
            dirty_repositories: HashSet::default(),
            all_rows_dirty: false,
            rebuild_task: None,
            panel_visible: false,
            expanded_repositories,
            hidden_repositories: HashSet::default(),
            collapsed_directories: HashSet::default(),
            restored_expanded_repositories,
            restored_collapsed_directories,
            commit_editors: HashMap::default(),
            loading_commit_editors: HashSet::default(),
            failed_commit_editors: HashSet::default(),
            focus_commit_editors: HashSet::default(),
            committing_repositories: HashSet::default(),
            placeholders: HashMap::default(),
            message_subscriptions: HashMap::default(),
            context_menu: None,
            _subscription: subscription,
            _settings_subscription: settings_subscription,
            #[cfg(test)]
            row_rebuild_counts: HashMap::default(),
            #[cfg(test)]
            commit_editor_load_attempts: HashMap::default(),
        };
        this.rebuild_rows(cx);
        this
    }

    pub(super) fn repository(&self, id: RepositoryId, cx: &App) -> Option<Entity<Repository>> {
        self.git_store.read(cx).repositories().get(&id).cloned()
    }

    /// Rebuilds every repository's rows. Events use [`Self::mark_rows_dirty`]
    /// instead so that one repository's changes do not rebuild all rows.
    pub(super) fn rebuild_rows(&mut self, cx: &mut Context<Self>) {
        self.dirty_repositories.clear();
        self.all_rows_dirty = false;
        self.rebuild_all_rows(cx);
    }

    fn rebuild_all_rows(&mut self, cx: &mut App) {
        self.dirty_repositories.clear();
        self.all_rows_dirty = false;
        let settings = CodeGitPanelSettings::get_global(cx);
        let (sort_by, tree_view) = (settings.sort_by, settings.tree_view);
        let mut repositories: Vec<(RepositoryId, Entity<Repository>)> = self
            .git_store
            .read(cx)
            .repositories()
            .iter()
            .map(|(id, repository)| (*id, repository.clone()))
            .collect();
        repositories.sort_by(|(left_id, left), (right_id, right)| {
            let left_name = left.read(cx).display_name();
            let right_name = right.read(cx).display_name();
            left_name
                .as_ref()
                .cmp(right_name.as_ref())
                .then_with(|| left_id.0.cmp(&right_id.0))
        });
        let repository_ids = repositories
            .iter()
            .map(|(id, _)| *id)
            .collect::<HashSet<RepositoryId>>();

        self.commit_editors
            .retain(|id, _| repository_ids.contains(id));
        self.loading_commit_editors
            .retain(|id| repository_ids.contains(id));
        self.failed_commit_editors
            .retain(|id| repository_ids.contains(id));
        self.focus_commit_editors
            .retain(|id| repository_ids.contains(id));
        self.committing_repositories
            .retain(|id| repository_ids.contains(id));
        self.placeholders
            .retain(|id, _| repository_ids.contains(id));
        self.message_subscriptions
            .retain(|id, _| repository_ids.contains(id));
        self.expanded_repositories
            .retain(|id| repository_ids.contains(id));
        self.hidden_repositories
            .retain(|id| repository_ids.contains(id));
        self.collapsed_directories
            .retain(|(id, _, _)| repository_ids.contains(id));

        repositories.retain(|(id, _)| !self.hidden_repositories.contains(id));
        let mut blocks = Vec::with_capacity(repositories.len());
        for (id, entity) in repositories {
            self.restore_repository_filters(id, cx);
            let rows = self.build_repository_rows(id, &entity, sort_by, tree_view, cx);
            self.record_repository_rebuild(id);
            blocks.push((id, Rc::new(rows)));
        }
        self.row_blocks = blocks;
        self.sync_list_state();
    }

    fn build_repository_rows(
        &self,
        id: RepositoryId,
        repository: &Entity<Repository>,
        sort_by: CodeGitPanelSortBy,
        tree_view: bool,
        cx: &App,
    ) -> Vec<ChangeRow> {
        let repository = repository.read(cx);
        let expanded = self.expanded_repositories.contains(&id);
        let statuses = if expanded {
            repository
                .cached_status()
                .filter(|entry| !entry.status.is_ignored())
                .collect::<Vec<StatusEntry>>()
        } else {
            // A collapsed repository only needs to know whether it has changes.
            Vec::new()
        };
        let has_changes = if expanded {
            !statuses.is_empty()
        } else {
            repository
                .cached_status()
                .any(|entry| !entry.status.is_ignored())
        };
        let branch = repository
            .branch
            .as_ref()
            .map(|branch| branch.name().to_owned())
            .or_else(|| {
                repository
                    .head_commit
                    .as_ref()
                    .map(|commit| commit.sha.chars().take(7).collect::<String>())
            })
            .map(|mut name| {
                if has_changes {
                    name.push('*');
                }
                SharedString::from(name)
            });
        let mut rows = vec![ChangeRow::Repository {
            id,
            name: repository.display_name(),
            branch,
            expanded,
        }];
        if !expanded {
            return rows;
        }
        rows.push(ChangeRow::Message { id });
        rows.push(ChangeRow::CommitButton { id });
        let collapsed_directories = &self.collapsed_directories;
        for group in [ChangeGroup::Staged, ChangeGroup::Changes] {
            let entries = statuses
                .iter()
                .filter(|entry| group.includes(entry.status))
                .cloned()
                .collect::<Vec<StatusEntry>>();
            if entries.is_empty() {
                continue;
            }
            rows.push(ChangeRow::GroupHeader {
                id,
                group,
                count: entries.len(),
            });
            if tree_view {
                rows.extend(
                    tree::build_rows(
                        entries,
                        |entry| &entry.repo_path,
                        |path| collapsed_directories.contains(&(id, group, path.clone())),
                    )
                    .into_iter()
                    .map(|row| match row {
                        TreeRow::Directory {
                            path,
                            name,
                            depth,
                            expanded,
                        } => ChangeRow::Folder {
                            id,
                            group,
                            path,
                            name,
                            depth,
                            expanded,
                        },
                        TreeRow::File { item, depth } => ChangeRow::File {
                            id,
                            group,
                            path: item.repo_path,
                            status: item.status,
                            depth: Some(depth),
                        },
                    }),
                );
            } else {
                let mut entries = entries;
                sort_entries(&mut entries, sort_by);
                rows.extend(entries.into_iter().map(|entry| ChangeRow::File {
                    id,
                    group,
                    path: entry.repo_path,
                    status: entry.status,
                    depth: None,
                }));
            }
        }
        rows
    }

    /// Rebuilds one repository's block in place. Returns false when the
    /// repository has no block (hidden, removed, or newly added).
    fn rebuild_repository_rows(&mut self, id: RepositoryId, cx: &mut App) -> bool {
        let Some(repository) = self.repository(id, cx) else {
            return false;
        };
        if !self.row_blocks.iter().any(|(block_id, _)| *block_id == id) {
            return false;
        }
        self.restore_repository_filters(id, cx);
        let settings = CodeGitPanelSettings::get_global(cx);
        let rows =
            self.build_repository_rows(id, &repository, settings.sort_by, settings.tree_view, cx);
        self.record_repository_rebuild(id);
        if let Some((_, block)) = self
            .row_blocks
            .iter_mut()
            .find(|(block_id, _)| *block_id == id)
        {
            *block = Rc::new(rows);
            true
        } else {
            false
        }
    }

    fn rebuild_dirty_rows(&mut self, cx: &mut Context<Self>) {
        if self.all_rows_dirty {
            self.rebuild_all_rows(cx);
            return;
        }
        if self.dirty_repositories.is_empty() {
            return;
        }
        let dirty = std::mem::take(&mut self.dirty_repositories);
        for id in dirty {
            if self.hidden_repositories.contains(&id) {
                continue;
            }
            if !self.rebuild_repository_rows(id, cx) {
                self.rebuild_all_rows(cx);
                return;
            }
        }
        self.sync_list_state();
    }

    fn mark_rows_dirty(
        &mut self,
        id: Option<RepositoryId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match id {
            Some(id) if !self.all_rows_dirty => {
                self.dirty_repositories.insert(id);
            }
            Some(_) => {}
            None => self.all_rows_dirty = true,
        }
        if self.rebuild_task.is_some() || !self.panel_visible {
            return;
        }
        self.rebuild_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(ROWS_REBUILD_DELAY).await;
            this.update_in(cx, |this, window, cx| {
                this.rebuild_task = None;
                if !this.panel_visible {
                    return;
                }
                this.rebuild_dirty_rows(cx);
                this.refresh_placeholders(window, cx);
                cx.notify();
            })
            .log_err();
        }));
    }

    pub(super) fn set_panel_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        self.panel_visible = visible;
        if visible && (self.all_rows_dirty || !self.dirty_repositories.is_empty()) {
            cx.notify();
        }
    }

    fn flush_pending_rows(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.all_rows_dirty && self.dirty_repositories.is_empty() {
            return;
        }
        self.rebuild_dirty_rows(cx);
        self.refresh_placeholders(window, cx);
    }

    fn sync_list_state(&mut self) {
        let row_count = self.row_count();
        let old_count = self.list_state.item_count();
        let scroll_top = self.list_state.logical_scroll_top();
        if old_count == 0 {
            self.list_state
                .reset_with_uniform_height(row_count, ROW_HEIGHT);
        } else {
            self.list_state.splice(0..old_count, row_count);
            // splice replaces the whole range and drops the anchor, so put it back.
            self.list_state.scroll_to(ListOffset {
                item_ix: scroll_top.item_ix.min(row_count),
                offset_in_item: scroll_top.offset_in_item,
            });
        }
    }

    fn row_count(&self) -> usize {
        self.row_blocks.iter().map(|(_, rows)| rows.len()).sum()
    }

    fn row_at(&self, index: usize) -> Option<&ChangeRow> {
        let mut remaining = index;
        for (_, rows) in &self.row_blocks {
            if remaining < rows.len() {
                return rows.get(remaining);
            }
            remaining -= rows.len();
        }
        None
    }

    fn message_row_index(&self, id: RepositoryId) -> Option<usize> {
        let mut offset = 0;
        for (block_id, rows) in &self.row_blocks {
            if *block_id == id {
                return rows
                    .iter()
                    .position(
                        |row| matches!(row, ChangeRow::Message { id: row_id } if *row_id == id),
                    )
                    .map(|index| offset + index);
            }
            offset += rows.len();
        }
        None
    }

    fn record_repository_rebuild(&mut self, _id: RepositoryId) {
        #[cfg(test)]
        {
            *self.row_rebuild_counts.entry(_id).or_default() += 1;
        }
    }

    #[cfg(test)]
    pub(super) fn row_rebuild_count(&self, id: RepositoryId) -> usize {
        self.row_rebuild_counts
            .get(&id)
            .copied()
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub(super) fn row_count_for_test(&self) -> usize {
        self.row_count()
    }

    #[cfg(test)]
    pub(super) fn file_rows_for_test(
        &self,
        id: RepositoryId,
    ) -> Vec<(ChangeGroup, String, &'static str)> {
        let Some((_, rows)) = self.row_blocks.iter().find(|(block_id, _)| *block_id == id) else {
            return Vec::new();
        };
        let mut group = None;
        let mut files = Vec::new();
        for row in rows.iter() {
            match row {
                ChangeRow::GroupHeader {
                    group: row_group, ..
                } => group = Some(*row_group),
                ChangeRow::File { path, status, .. } => {
                    if let Some(group) = group {
                        files.push((group, path.to_string(), file_status_label(*status).0));
                    }
                }
                _ => {}
            }
        }
        files
    }

    fn restore_repository_filters(&mut self, id: RepositoryId, cx: &App) {
        if self.restored_expanded_repositories.is_empty()
            && self.restored_collapsed_directories.is_empty()
        {
            return;
        }
        let Some(repository) = self.git_store.read(cx).repositories().get(&id).cloned() else {
            return;
        };
        let work_directory = repository
            .read(cx)
            .work_directory_abs_path
            .to_string_lossy()
            .into_owned();
        if self.restored_expanded_repositories.remove(&work_directory) {
            self.expanded_repositories.insert(id);
        }
        let restored = std::mem::take(&mut self.restored_collapsed_directories);
        for directory in restored {
            if directory.work_directory != work_directory {
                self.restored_collapsed_directories.insert(directory);
                continue;
            }
            match RepoPath::new(directory.path.as_str()) {
                Ok(path) => {
                    self.collapsed_directories
                        .insert((id, directory.group, path));
                }
                Err(error) => log::warn!(
                    "ignoring saved collapsed directory {:?}: {error}",
                    directory.path
                ),
            }
        }
    }

    fn schedule_serialization(&self, cx: &mut App) {
        let Some(scm_panel) = self.scm_panel.upgrade() else {
            return;
        };
        cx.defer(move |cx| {
            scm_panel.update(cx, |panel, cx| panel.serialize(cx));
        });
    }

    pub(super) fn toggle_repository(&mut self, id: RepositoryId, cx: &mut Context<Self>) {
        if !self.expanded_repositories.remove(&id) {
            self.expanded_repositories.insert(id);
            self.failed_commit_editors.remove(&id);
        }
        if !self.rebuild_repository_rows(id, cx) {
            self.rebuild_rows(cx);
        } else {
            self.sync_list_state();
        }
        self.schedule_serialization(cx);
        cx.notify();
    }

    pub(super) fn collapse_all(&mut self, cx: &mut Context<Self>) {
        if self.expanded_repositories.is_empty() {
            return;
        }
        self.expanded_repositories.clear();
        self.rebuild_rows(cx);
        self.schedule_serialization(cx);
        cx.notify();
    }

    /// Every repository with its name and whether CHANGES shows it, sorted by name.
    pub(super) fn repositories_for_menu(
        &self,
        cx: &App,
    ) -> Vec<(RepositoryId, SharedString, bool)> {
        let mut repositories = self
            .git_store
            .read(cx)
            .repositories()
            .iter()
            .map(|(id, repository)| {
                (
                    *id,
                    repository.read(cx).display_name(),
                    !self.hidden_repositories.contains(id),
                )
            })
            .collect::<Vec<_>>();
        repositories.sort_by(|(left_id, left, _), (right_id, right, _)| {
            left.as_ref()
                .cmp(right.as_ref())
                .then_with(|| left_id.0.cmp(&right_id.0))
        });
        repositories
    }

    pub(super) fn set_repository_visible(
        &mut self,
        id: RepositoryId,
        visible: bool,
        cx: &mut Context<Self>,
    ) {
        if visible {
            self.hidden_repositories.remove(&id);
        } else {
            let visible_count = self
                .git_store
                .read(cx)
                .repositories()
                .keys()
                .filter(|id| !self.hidden_repositories.contains(id))
                .count();
            if visible_count <= 1 {
                return;
            }
            self.hidden_repositories.insert(id);
        }
        self.rebuild_rows(cx);
        cx.notify();
    }

    pub(super) fn toggle_directory(
        &mut self,
        id: RepositoryId,
        group: ChangeGroup,
        path: RepoPath,
        cx: &mut Context<Self>,
    ) {
        let key = (id, group, path);
        if !self.collapsed_directories.remove(&key) {
            self.collapsed_directories.insert(key);
        }
        if !self.rebuild_repository_rows(id, cx) {
            self.rebuild_rows(cx);
        } else {
            self.sync_list_state();
        }
        self.schedule_serialization(cx);
        cx.notify();
    }

    pub(super) fn refresh_all(&mut self, cx: &mut Context<Self>) {
        GitStore::rescan_after_global_config_write(cx);
        cx.notify();
    }

    pub(super) fn refresh_repository(&mut self, id: RepositoryId, cx: &mut Context<Self>) {
        if self.repository(id, cx).is_none() {
            return;
        }
        self.git_store
            .update(cx, |git_store, cx| git_store.rescan_repository(id, cx));
        cx.notify();
    }

    pub(super) fn askpass_delegate(
        &self,
        operation: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AskPassDelegate {
        let workspace = self.workspace.clone();
        let operation = operation.into();
        let window = window.window_handle();
        AskPassDelegate::new_with_cancellation(
            &mut cx.to_async(),
            move |prompt, tx, cancellation, cx| {
                window
                    .update(cx, |_, window, cx| {
                        workspace
                            .update(cx, |workspace, cx| {
                                workspace.toggle_modal(window, cx, |window, cx| {
                                    AskPassModal::new(
                                        operation.clone(),
                                        prompt.into(),
                                        tx,
                                        cancellation,
                                        window,
                                        cx,
                                    )
                                });
                            })
                            .log_err();
                    })
                    .log_err();
            },
        )
    }

    fn show_in_graph(&mut self, id: RepositoryId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(scm_panel) = self.scm_panel.upgrade() else {
            return;
        };
        scm_panel.update(cx, |scm_panel, cx| {
            scm_panel.show_repository_in_graph(id, window, cx)
        });
    }

    pub(super) fn show_commit_graph(
        &mut self,
        id: RepositoryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.repository(id, cx).is_none() {
            return;
        }
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let git_store = self.git_store.clone();
        workspace.update(cx, |workspace, cx| {
            crate::git_graph::open_or_reuse_graph(
                workspace,
                id,
                git_store,
                LogSource::All,
                None,
                window,
                cx,
            );
        });
    }

    pub(super) fn repository_menu_state(
        &self,
        id: RepositoryId,
        cx: &mut Context<Self>,
    ) -> Option<super::repository_menu::RepositoryMenuState> {
        let repository = self.repository(id, cx)?;
        Some(super::repository_menu::RepositoryMenuState {
            commands_available: self.commands_available(cx),
            rebase_in_progress: self.rebase_in_progress(&repository, cx),
            undo_disabled: self.undo_last_commit_disabled(&repository, cx),
        })
    }

    pub(super) fn commands_available(&self, cx: &App) -> bool {
        self.project
            .as_ref()
            .is_some_and(|project| project.read(cx).is_local())
    }

    fn rebase_in_progress(&self, repository: &Entity<Repository>, cx: &App) -> bool {
        if !self.commands_available(cx) {
            return false;
        }
        let repository_dir = repository.read(cx).repository_dir_abs_path.clone();
        repository_dir.join("rebase-merge").exists() || repository_dir.join("rebase-apply").exists()
    }

    fn undo_last_commit_disabled(
        &self,
        repository: &Entity<Repository>,
        cx: &mut Context<Self>,
    ) -> bool {
        let sha = match repository.read(cx).head_commit.as_ref() {
            Some(head) => head.sha.clone(),
            None => return true,
        };
        let Ok(oid) = git::Oid::from_str(&sha) else {
            return true;
        };
        match repository.update(cx, |repository, cx| {
            repository.fetch_commit_data(oid, false, cx).clone()
        }) {
            CommitDataState::Loaded(data) => data.parents.len() != 1,
            CommitDataState::Loading(_) => false,
        }
    }

    fn placeholder_for(&self, id: RepositoryId, cx: &App) -> SharedString {
        let branch = self
            .git_store
            .read(cx)
            .repositories()
            .get(&id)
            .and_then(|repository| {
                let repository = repository.read(cx);
                repository
                    .branch
                    .as_ref()
                    .map(|branch| branch.name().to_owned())
                    .or_else(|| {
                        repository
                            .head_commit
                            .as_ref()
                            .map(|commit| commit.sha.chars().take(7).collect::<String>())
                    })
            });
        match branch {
            Some(branch) => format!("Message (⌘Enter to commit on \"{branch}\")").into(),
            None => "Message (⌘Enter to commit)".into(),
        }
    }

    fn refresh_placeholders(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let editors = self
            .commit_editors
            .iter()
            .map(|(id, editor)| (*id, editor.clone()))
            .collect::<Vec<(RepositoryId, Entity<Editor>)>>();
        for (id, editor) in editors {
            let placeholder = self.placeholder_for(id, cx);
            if self.placeholders.get(&id) == Some(&placeholder) {
                continue;
            }
            editor.update(cx, |editor, cx| {
                editor.set_placeholder_text(&placeholder, window, cx)
            });
            self.placeholders.insert(id, placeholder);
        }
    }

    /// Two requests can create a commit buffer at startup; the repository keeps
    /// the last one, so an editor built from an earlier buffer would edit a
    /// buffer that Commit never reads.
    fn rebuild_stale_commit_editors(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A failed load is retried on a repository event, not on every redraw.
        let failed = std::mem::take(&mut self.failed_commit_editors);
        for id in failed {
            if self.expanded_repositories.contains(&id) && self.repository(id, cx).is_some() {
                self.ensure_commit_editor(id, window, cx);
            }
        }
        let stale = self
            .commit_editors
            .iter()
            .filter_map(|(id, editor)| {
                let Some(repository) = self.repository(*id, cx) else {
                    return Some(*id);
                };
                let repository_buffer = repository
                    .read(cx)
                    .commit_message_buffer()
                    .map(|buffer| buffer.entity_id());
                let editor_buffer = editor
                    .read(cx)
                    .buffer()
                    .read(cx)
                    .as_singleton()
                    .map(|buffer| buffer.entity_id());
                (repository_buffer != editor_buffer).then_some(*id)
            })
            .collect::<Vec<_>>();
        for id in stale {
            let was_focused = self
                .commit_editors
                .get(&id)
                .is_some_and(|editor| editor.read(cx).focus_handle(cx).is_focused(window));
            self.commit_editors.remove(&id);
            self.placeholders.remove(&id);
            self.message_subscriptions.remove(&id);
            if was_focused {
                self.focus_commit_editors.insert(id);
            }
            self.ensure_commit_editor(id, window, cx);
        }
    }

    pub(super) fn show_notice(&self, message: &'static str, cx: &mut App) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        workspace.update(cx, |workspace, cx| {
            workspace.show_toast(
                Toast::new(NotificationId::unique::<super::ScmPanelNotice>(), message).autohide(),
                cx,
            );
        });
    }

    pub(super) fn ensure_commit_editor(
        &mut self,
        id: RepositoryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.commit_editors.contains_key(&id)
            || self.failed_commit_editors.contains(&id)
            || !self.loading_commit_editors.insert(id)
        {
            return;
        }
        let Some(repository) = self.repository(id, cx) else {
            self.loading_commit_editors.remove(&id);
            return;
        };
        let Some(project) = self.project.clone() else {
            self.loading_commit_editors.remove(&id);
            return;
        };
        #[cfg(test)]
        {
            *self.commit_editor_load_attempts.entry(id).or_default() += 1;
        }
        let load = repository.update(cx, |repository, cx| {
            let project = project.read(cx);
            repository.open_commit_buffer(
                Some(project.languages().clone()),
                project.buffer_store().clone(),
                cx,
            )
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = load.await;
            this.update_in(cx, |this, window, cx| {
                this.loading_commit_editors.remove(&id);
                match result {
                    Ok(Some(buffer)) => {
                        if this.commit_editors.contains_key(&id) {
                            return;
                        }
                        this.failed_commit_editors.remove(&id);
                        let placeholder = this.placeholder_for(id, cx);
                        let subscribed_buffer = buffer.clone();
                        let editor = cx.new(|cx| {
                            let buffer = cx.new(|cx| MultiBuffer::singleton(buffer, cx));
                            let mut editor = Editor::new(
                                EditorMode::AutoHeight {
                                    min_lines: MESSAGE_MIN_LINES,
                                    max_lines: Some(MESSAGE_MAX_LINES),
                                },
                                buffer,
                                None,
                                window,
                                cx,
                            );
                            editor.set_use_autoclose(false);
                            editor.set_show_gutter(false, cx);
                            editor.set_use_modal_editing(true);
                            editor.set_show_wrap_guides(false, cx);
                            editor.set_show_indent_guides(false, cx);
                            editor.set_placeholder_text(&placeholder, window, cx);
                            editor
                        });
                        this.commit_editors.insert(id, editor);
                        this.placeholders.insert(id, placeholder);
                        let subscription =
                            cx.subscribe(&subscribed_buffer, move |this, _, event, cx| {
                                if matches!(event, BufferEvent::Edited { .. }) {
                                    this.remeasure_message_row(id, cx);
                                }
                            });
                        this.message_subscriptions.insert(id, subscription);
                        if this.focus_commit_editors.remove(&id)
                            && let Some(focus_handle) = this
                                .commit_editors
                                .get(&id)
                                .map(|editor| editor.read(cx).focus_handle(cx))
                        {
                            window.focus(&focus_handle, cx);
                        }
                        cx.notify();
                    }
                    Ok(None) => {}
                    Err(error) => {
                        this.failed_commit_editors.insert(id);
                        this.show_error("open commit message", error, cx)
                    }
                }
            })
            .log_err();
        })
        .detach();
    }

    #[cfg(test)]
    pub(super) fn commit_editor_load_count(&self, id: RepositoryId) -> usize {
        self.commit_editor_load_attempts
            .get(&id)
            .copied()
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub(super) fn retained_filter_counts(&self) -> (usize, usize) {
        (
            self.hidden_repositories.len(),
            self.collapsed_directories.len(),
        )
    }

    fn remeasure_message_row(&mut self, id: RepositoryId, cx: &mut Context<Self>) {
        if let Some(ix) = self.message_row_index(id) {
            self.list_state.remeasure_items(ix..ix + 1);
        }
        cx.notify();
    }

    pub(super) fn show_error(&self, action: &'static str, error: anyhow::Error, cx: &mut App) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        show_error_toast(workspace, action, error, cx);
    }

    pub(super) fn show_error_in<C: gpui::AppContext>(
        this: &WeakEntity<Self>,
        action: &'static str,
        error: anyhow::Error,
        cx: &mut C,
    ) {
        this.update(cx, |this, cx| this.show_error(action, error, cx))
            .log_err();
    }

    fn open_file(
        &mut self,
        repository: Entity<Repository>,
        path: RepoPath,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let Some(project_path) = repository.read(cx).repo_path_to_project_path(&path, cx) else {
            return;
        };
        let task = workspace.update(cx, |workspace, cx| {
            workspace.open_path_preview(project_path, None, false, false, true, window, cx)
        });
        task.detach_and_log_err(cx);
    }

    fn open_diff(
        &mut self,
        repository: Entity<Repository>,
        path: RepoPath,
        group: ChangeGroup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = repository
            .read(cx)
            .cached_status()
            .find(|entry| entry.repo_path == path)
        else {
            return;
        };
        let git_entry = GitStatusEntry {
            repo_path: entry.repo_path,
            status: entry.status,
            staging: entry.status.staging(),
            diff_stat: entry.diff_stat,
        };
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        repository.update(cx, |repository, cx| repository.set_as_active_repository(cx));
        workspace.update(cx, |workspace, cx| match group {
            ChangeGroup::Staged => StagedDiff::deploy_at(workspace, Some(git_entry), window, cx),
            ChangeGroup::Changes => UnstagedDiff::deploy_at(workspace, Some(git_entry), window, cx),
        });
    }

    fn copy_path(
        &mut self,
        repository: &Entity<Repository>,
        path: &RepoPath,
        cx: &mut Context<Self>,
    ) {
        let absolute_path = repository
            .read(cx)
            .repo_path_to_abs_path(path)
            .to_string_lossy()
            .into_owned();
        cx.write_to_clipboard(ClipboardItem::new_string(absolute_path));
    }

    pub(super) fn folder_entries(
        &self,
        repository: &Entity<Repository>,
        group: ChangeGroup,
        folder: &RepoPath,
        cx: &App,
    ) -> Vec<(RepoPath, FileStatus)> {
        repository
            .read(cx)
            .cached_status()
            .filter(|entry| {
                !entry.status.is_ignored()
                    && group.includes(entry.status)
                    && entry.repo_path.starts_with(folder)
            })
            .map(|entry| (entry.repo_path.clone(), entry.status))
            .collect()
    }

    fn deploy_file_context_menu(
        &mut self,
        repository: Entity<Repository>,
        path: RepoPath,
        group: ChangeGroup,
        _status: FileStatus,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let this = cx.weak_entity();
        let stage_label = group.stage_label();
        let menu = ContextMenu::build(window, cx, move |menu, _, _| {
            let open_file = {
                let this = this.clone();
                let repository = repository.clone();
                let path = path.clone();
                move |window: &mut Window, cx: &mut App| {
                    this.update(cx, |this, cx| {
                        this.open_file(repository.clone(), path.clone(), window, cx)
                    })
                    .log_err();
                }
            };
            let open_diff = {
                let this = this.clone();
                let repository = repository.clone();
                let path = path.clone();
                move |window: &mut Window, cx: &mut App| {
                    this.update(cx, |this, cx| {
                        this.open_diff(repository.clone(), path.clone(), group, window, cx)
                    })
                    .log_err();
                }
            };
            let stage = {
                let this = this.clone();
                let repository = repository.clone();
                let path = path.clone();
                let stage_changes = group == ChangeGroup::Changes;
                move |window: &mut Window, cx: &mut App| {
                    stage_file_or_ask(
                        this.clone(),
                        repository.clone(),
                        path.clone(),
                        stage_changes,
                        window,
                        cx,
                    );
                }
            };
            let copy_path = {
                let this = this.clone();
                let repository = repository.clone();
                let path = path.clone();
                move |_window: &mut Window, cx: &mut App| {
                    this.update(cx, |this, cx| this.copy_path(&repository, &path, cx))
                        .log_err();
                }
            };
            let mut menu = menu
                .entry("Open File", None, open_file)
                .entry("Open Diff", None, open_diff)
                .separator()
                .entry(stage_label, None, stage);
            if group == ChangeGroup::Changes {
                let this = this.clone();
                let repository = repository.clone();
                let path = path.clone();
                let discard = move |window: &mut Window, cx: &mut App| {
                    this.update(cx, |this, cx| {
                        this.discard(repository.clone(), path.clone(), group, window, cx)
                    })
                    .log_err();
                };
                menu = menu.entry("Discard Changes", None, discard);
            }
            menu.separator().entry("Copy Path", None, copy_path)
        });
        window.focus(&menu.focus_handle(cx), cx);
        let subscription = cx.subscribe(&menu, |this, _, _: &DismissEvent, cx| {
            this.context_menu = None;
            cx.notify();
        });
        self.context_menu = Some(DeployedContextMenu {
            menu,
            position,
            _subscription: subscription,
        });
        cx.notify();
    }

    fn render_row(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(row) = self.row_at(ix).cloned() else {
            return Empty.into_any();
        };
        match row {
            ChangeRow::Repository {
                id,
                name,
                branch,
                expanded,
            } => self.render_repository_row(id, name, branch, expanded, cx),
            ChangeRow::Message { id } => self.render_message_row(id, window, cx),
            ChangeRow::CommitButton { id } => self.render_commit_button_row(id, cx),
            ChangeRow::GroupHeader { id, group, count } => {
                self.render_group_header(id, group, count, ix, cx)
            }
            ChangeRow::Folder {
                id,
                group,
                path,
                name,
                depth,
                expanded,
            } => self.render_folder_row(id, group, path, name, depth, expanded, ix, cx),
            ChangeRow::File {
                id,
                group,
                path,
                status,
                depth,
            } => self.render_file_row(id, group, path, status, depth, ix, cx),
        }
    }

    fn render_repository_row(
        &mut self,
        id: RepositoryId,
        name: SharedString,
        branch: Option<SharedString>,
        expanded: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let repository = self.repository(id, cx);
        let mut controls = h_flex().flex_none().gap_0p5();
        if let Some(repository) = &repository {
            controls = controls
                .child(
                    div()
                        .debug_selector(|| "scm-branch-button".into())
                        .child(self.render_branch_picker(repository, branch, cx)),
                )
                .child(self.render_repository_controls(repository, cx));
        }
        h_flex()
            .id(ElementId::Name(
                format!("scm-changes-repository-{}", id.0).into(),
            ))
            .w_full()
            .h(ROW_HEIGHT)
            .px_2()
            .gap_1()
            .overflow_hidden()
            .hover(|style| style.bg(cx.theme().colors().ghost_element_hover))
            .child(
                h_flex()
                    .id(ElementId::Name(
                        format!("scm-repository-toggle-{}", id.0).into(),
                    ))
                    .debug_selector(|| "scm-repository-toggle".into())
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .overflow_hidden()
                    .cursor_pointer()
                    .child(
                        Icon::new(if expanded {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .size(IconSize::XSmall)
                        .color(Color::Muted),
                    )
                    .child(
                        Label::new(name)
                            .size(LabelSize::Small)
                            .weight(FontWeight::SEMIBOLD)
                            .truncate(),
                    )
                    .child(Label::new("Git").size(LabelSize::Small).color(Color::Muted))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle_repository(id, cx);
                    })),
            )
            .child(controls)
            .into_any_element()
    }

    fn render_branch_picker(
        &self,
        repository: &Entity<Repository>,
        branch: Option<SharedString>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let id = repository.read(cx).id;
        let workspace = self.workspace.clone();
        let repository = repository.clone();
        let label = branch.unwrap_or_else(|| SharedString::from("No Branch"));
        PopoverMenu::new(ElementId::Name(
            format!("scm-branch-picker-{}", id.0).into(),
        ))
        .trigger_with_tooltip(
            Button::new(
                ElementId::Name(format!("scm-branch-button-{}", id.0).into()),
                label,
            )
            .size(ButtonSize::None)
            .label_size(LabelSize::Small)
            .color(Color::Muted)
            .truncate(true)
            .start_icon(
                Icon::new(IconName::GitBranch)
                    .size(IconSize::XSmall)
                    .color(Color::Muted),
            ),
            Tooltip::text("Switch Branch"),
        )
        .menu(move |window, cx| {
            Some(branch_picker::popover(
                workspace.clone(),
                false,
                Some(repository.clone()),
                window,
                cx,
            ))
        })
        .anchor(Anchor::BottomLeft)
    }

    fn render_repository_controls(
        &self,
        repository: &Entity<Repository>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let id = repository.read(cx).id;
        h_flex()
            .flex_none()
            .gap_0p5()
            .child(
                div().debug_selector(|| "scm-sync".into()).child(
                    IconButton::new(
                        ElementId::Name(format!("scm-sync-{}", id.0).into()),
                        IconName::ArrowCircle,
                    )
                    .icon_size(IconSize::XSmall)
                    .tooltip(Tooltip::text("Sync (Pull then Push)"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.sync_repository(id, window, cx);
                    })),
                ),
            )
            .child(
                div().debug_selector(|| "scm-stash".into()).child(
                    IconButton::new(
                        ElementId::Name(format!("scm-stash-{}", id.0).into()),
                        IconName::Download,
                    )
                    .icon_size(IconSize::XSmall)
                    .tooltip(Tooltip::text("Stash All Changes"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.stash_all_changes(id, window, cx);
                    })),
                ),
            )
            .child(
                div().debug_selector(|| "scm-show-in-graph".into()).child(
                    IconButton::new(
                        ElementId::Name(format!("scm-show-in-graph-{}", id.0).into()),
                        IconName::GitGraph,
                    )
                    .icon_size(IconSize::XSmall)
                    .tooltip(Tooltip::text("Show in Graph"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.show_in_graph(id, window, cx);
                    })),
                ),
            )
            .child(
                div().debug_selector(|| "scm-commit-check".into()).child(
                    IconButton::new(
                        ElementId::Name(format!("scm-commit-check-{}", id.0).into()),
                        IconName::Check,
                    )
                    .icon_size(IconSize::XSmall)
                    .tooltip(Tooltip::text("Commit"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.commit_from_repository_row(id, window, cx);
                    })),
                ),
            )
            .child(
                div().debug_selector(|| "scm-refresh".into()).child(
                    IconButton::new(
                        ElementId::Name(format!("scm-refresh-{}", id.0).into()),
                        IconName::RotateCw,
                    )
                    .icon_size(IconSize::XSmall)
                    .tooltip(Tooltip::text("Refresh"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.refresh_repository(id, cx);
                    })),
                ),
            )
            .child(
                div()
                    .debug_selector(|| "scm-repository-menu-trigger".into())
                    .child(self.render_repository_menu(repository.clone(), cx)),
            )
    }

    fn render_repository_menu(
        &self,
        repository: Entity<Repository>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        // Loading HEAD's parents early lets the Undo entry report merge commits
        // as disabled by the time the menu opens.
        if let Some(head) = repository.read(cx).head_commit.as_ref()
            && let Ok(oid) = git::Oid::from_str(&head.sha)
        {
            repository.update(cx, |repository, cx| {
                repository.fetch_commit_data(oid, false, cx);
            });
        }
        super::repository_menu::render(repository.read(cx).id, cx.weak_entity())
    }

    fn render_message_row(
        &mut self,
        id: RepositoryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let editor = self.commit_editors.get(&id).cloned();
        let Some(editor) = editor else {
            self.ensure_commit_editor(id, window, cx);
            let placeholder = self.placeholder_for(id, cx);
            return v_flex()
                .w_full()
                .px_2()
                .pt_1()
                .child(
                    div()
                        .w_full()
                        .h(px(44.))
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .border_1()
                        .border_color(cx.theme().colors().border)
                        .bg(cx.theme().colors().editor_background)
                        .child(
                            Label::new(placeholder)
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        ),
                )
                .into_any_element();
        };
        let style = git_commit_editor_style(
            ThemeSettings::get_global(cx).git_commit_buffer_font_size(cx),
            cx,
        );
        let focus_handle = editor.read(cx).focus_handle(cx);
        v_flex()
            .w_full()
            .px_2()
            .pt_1()
            .child(
                div()
                    .id(ElementId::Name(
                        format!("scm-commit-message-{}", id.0).into(),
                    ))
                    .debug_selector(|| "scm-commit-message".into())
                    .key_context("GitCommit")
                    .on_action(cx.listener(move |this, _: &git::Commit, window, cx| {
                        this.commit(id, CommitKind::COMMIT, window, cx);
                    }))
                    .w_full()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(cx.theme().colors().border)
                    .bg(cx.theme().colors().editor_background)
                    .cursor_text()
                    .on_click(cx.listener(move |_, _, window, cx| {
                        window.focus(&focus_handle, cx);
                    }))
                    .child(EditorElement::new(&editor, style)),
            )
            .into_any_element()
    }

    fn render_commit_button_row(&mut self, id: RepositoryId, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.weak_entity();
        let button = Button::new(
            ElementId::Name(format!("scm-commit-{}", id.0).into()),
            "Commit",
        )
        .full_width()
        .label_size(LabelSize::Small)
        .disabled(self.committing_repositories.contains(&id))
        .on_click(cx.listener(move |this, _, window, cx| {
            this.commit(id, CommitKind::COMMIT, window, cx);
        }));
        let menu_this = this;
        let popover = PopoverMenu::new(ElementId::Name(format!("scm-commit-menu-{}", id.0).into()))
            .trigger(crate::render_split_button_chevron_trigger(
                ElementId::Name(format!("scm-commit-chevron-{}", id.0).into()),
                false,
            ))
            .menu(move |window, cx| {
                let this = menu_this.clone();
                Some(ContextMenu::build(window, cx, move |menu, _, _| {
                    menu.entry("Commit", None, {
                        let this = this.clone();
                        move |window: &mut Window, cx: &mut App| {
                            this.update(cx, |this, cx| {
                                this.commit(id, CommitKind::COMMIT, window, cx)
                            })
                            .log_err();
                        }
                    })
                    .entry("Commit (Amend)", None, {
                        let this = this.clone();
                        move |window: &mut Window, cx: &mut App| {
                            this.update(cx, |this, cx| {
                                this.commit(id, CommitKind::COMMIT_AMEND, window, cx)
                            })
                            .log_err();
                        }
                    })
                    .entry("Commit & Push", None, {
                        let this = this.clone();
                        move |window: &mut Window, cx: &mut App| {
                            this.update(cx, |this, cx| {
                                this.commit(id, CommitKind::COMMIT_AND_PUSH, window, cx)
                            })
                            .log_err();
                        }
                    })
                }))
            });
        let chevron = div()
            .debug_selector(|| "scm-commit-chevron".into())
            .child(popover);
        v_flex()
            .w_full()
            .px_2()
            .pb_1()
            .child(
                div()
                    .debug_selector(|| "scm-commit-button".into())
                    .w_full()
                    .child(SplitButton::new(button, chevron.into_any_element())),
            )
            .into_any_element()
    }

    fn render_group_header(
        &mut self,
        id: RepositoryId,
        group: ChangeGroup,
        count: usize,
        ix: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let repository = self.repository(id, cx);
        let mut header = h_flex()
            .w_full()
            .h(ROW_HEIGHT)
            .pl(px(26.))
            .pr_2()
            .gap_1()
            .child(Label::new(group.label()).size(LabelSize::Small))
            .child(
                h_flex()
                    .h_3p5()
                    .min_w_3p5()
                    .px_1()
                    .justify_center()
                    .rounded_full()
                    .bg(cx.theme().colors().ghost_element_background)
                    .child(
                        Label::new(count.to_string())
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    ),
            )
            .child(div().flex_1());
        if let Some(repository) = repository {
            let (icon, tooltip) = match group {
                ChangeGroup::Staged => (IconName::Dash, "Unstage All Changes"),
                ChangeGroup::Changes => (IconName::Plus, "Stage All Changes"),
            };
            let stage_all = group == ChangeGroup::Changes;
            let group_suffix = match group {
                ChangeGroup::Staged => "staged",
                ChangeGroup::Changes => "changes",
            };
            header = header.child(
                div()
                    .debug_selector(move || format!("scm-stage-all-{group_suffix}"))
                    .child(
                        IconButton::new(
                            ElementId::Name(format!("scm-stage-all-{}-{}", id.0, ix).into()),
                            icon,
                        )
                        .icon_size(IconSize::XSmall)
                        .tooltip(Tooltip::text(tooltip))
                        .on_click(cx.listener({
                            let repository = repository.clone();
                            move |this, _, _, cx| {
                                this.set_all_staged(repository.clone(), stage_all, cx);
                            }
                        })),
                    ),
            );
            if group == ChangeGroup::Changes {
                header = header.child(
                    div()
                        .debug_selector(|| "scm-discard-all-changes".into())
                        .child(
                            IconButton::new(
                                ElementId::Name(format!("scm-discard-all-{}-{}", id.0, ix).into()),
                                IconName::Undo,
                            )
                            .icon_size(IconSize::XSmall)
                            .tooltip(Tooltip::text("Discard All Changes"))
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.discard_all(repository.clone(), group, window, cx);
                                },
                            )),
                        ),
                );
            }
        }
        header.into_any_element()
    }

    fn render_folder_row(
        &mut self,
        id: RepositoryId,
        group: ChangeGroup,
        path: RepoPath,
        name: SharedString,
        depth: usize,
        expanded: bool,
        ix: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let repository = self.repository(id, cx);
        let path_selector = path.as_unix_str().to_owned();
        let group_name = format!("scm-folder-row-{ix}");
        let folder_icon = FileIcons::get_folder_icon(expanded, path.as_std_path(), cx)
            .map(|icon| {
                Icon::from_path(icon)
                    .size(IconSize::Small)
                    .color(Color::Muted)
            })
            .unwrap_or_else(|| {
                Icon::new(if expanded {
                    IconName::FolderOpen
                } else {
                    IconName::Folder
                })
                .size(IconSize::Small)
                .color(Color::Muted)
            });

        // The slash between joined folder names stays dim.
        let mut name_row = h_flex().min_w_0().gap_0p5().overflow_hidden();
        for (part_ix, part) in name.split('/').enumerate() {
            if part_ix > 0 {
                name_row =
                    name_row.child(Label::new("/").size(LabelSize::Small).color(Color::Muted));
            }
            name_row = name_row.child(
                Label::new(SharedString::from(part.to_owned()))
                    .size(LabelSize::Small)
                    .truncate(),
            );
        }

        let row_selector = format!("scm-folder-row-{path_selector}");
        let mut row = h_flex()
            .id(ElementId::Name(
                format!("scm-folder-{}-{}", id.0, ix).into(),
            ))
            .debug_selector(move || row_selector)
            .group(group_name.clone())
            .w_full()
            .h(ROW_HEIGHT)
            .pl(px(26. + depth as f32 * 16.))
            .pr_2()
            .gap_1()
            .overflow_hidden()
            .cursor_pointer()
            .hover(|style| style.bg(cx.theme().colors().ghost_element_hover))
            .child(
                Icon::new(if expanded {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .size(IconSize::XSmall)
                .color(Color::Muted),
            )
            .child(folder_icon)
            .child(name_row.flex_1())
            .on_click(cx.listener({
                let path = path.clone();
                move |this, _, _, cx| {
                    this.toggle_directory(id, group, path.clone(), cx);
                }
            }));

        if let Some(repository) = repository {
            let (stage_icon, stage_tooltip) = match group {
                ChangeGroup::Staged => (IconName::Dash, "Unstage Changes"),
                ChangeGroup::Changes => (IconName::Plus, "Stage Changes"),
            };
            let stage = {
                let repository = repository.clone();
                let path = path.clone();
                move |this: &mut Self,
                      _: &gpui::ClickEvent,
                      _: &mut Window,
                      cx: &mut Context<Self>| {
                    cx.stop_propagation();
                    this.set_folder_staged(repository.clone(), group, path.clone(), cx);
                }
            };
            let mut buttons = h_flex().gap_0p5();
            if group == ChangeGroup::Changes {
                let discard = {
                    move |this: &mut Self,
                          _: &gpui::ClickEvent,
                          window: &mut Window,
                          cx: &mut Context<Self>| {
                        cx.stop_propagation();
                        this.discard_folder(
                            repository.clone(),
                            group,
                            path.clone(),
                            name.clone(),
                            window,
                            cx,
                        );
                    }
                };
                buttons = buttons.child(
                    div()
                        .debug_selector({
                            let selector = format!("scm-discard-folder-{path_selector}");
                            move || selector
                        })
                        .child(
                            IconButton::new(
                                ElementId::Name(
                                    format!("scm-discard-folder-{}-{}", id.0, ix).into(),
                                ),
                                IconName::Undo,
                            )
                            .icon_size(IconSize::XSmall)
                            .visible_on_hover(group_name.clone())
                            .tooltip(Tooltip::text("Discard Changes"))
                            .on_click(cx.listener(discard)),
                        ),
                );
            }
            row = row.child(
                buttons.child(
                    div()
                        .debug_selector({
                            let selector = format!("scm-stage-folder-{path_selector}");
                            move || selector
                        })
                        .child(
                            IconButton::new(
                                ElementId::Name(format!("scm-stage-folder-{}-{}", id.0, ix).into()),
                                stage_icon,
                            )
                            .icon_size(IconSize::XSmall)
                            .visible_on_hover(group_name)
                            .tooltip(Tooltip::text(stage_tooltip))
                            .on_click(cx.listener(stage)),
                        ),
                ),
            );
        }

        row.child(
            div().flex_none().size(px(6.)).rounded_full().bg(cx
                .theme()
                .colors()
                .version_control_modified
                .opacity(0.6)),
        )
        .into_any_element()
    }

    fn render_file_row(
        &mut self,
        id: RepositoryId,
        group: ChangeGroup,
        path: RepoPath,
        status: FileStatus,
        depth: Option<usize>,
        ix: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let repository = self.repository(id, cx);
        let path_selector = path.as_unix_str().to_owned();
        let status_style = CodeGitPanelSettings::get_global(cx).status_style;
        let (letter, color) = file_status_label(status);
        let file_name: SharedString = match path.file_name() {
            Some(name) => name.to_owned().into(),
            None => path.display(self.path_style).to_string().into(),
        };
        let parent = path
            .parent()
            .map(|parent| parent.display(self.path_style).to_string());
        let detail = if depth.is_some() {
            None
        } else {
            match (
                repository
                    .as_ref()
                    .map(|repository| repository.read(cx).display_name()),
                parent,
            ) {
                (Some(name), Some(parent)) => Some(format!("{name} • {parent}")),
                (Some(name), None) => Some(name.to_string()),
                (None, parent) => parent,
            }
        };
        let icon = FileIcons::get_icon(path.as_std_path(), cx)
            .map(Icon::from_path)
            .unwrap_or_else(|| Icon::new(IconName::File))
            .size(IconSize::Small)
            .color(Color::Muted);
        let group_name = format!("scm-file-row-{ix}");

        let row_selector = format!("scm-file-row-{path_selector}");
        let mut row = h_flex()
            .id(ElementId::Name(format!("scm-file-{}-{}", id.0, ix).into()))
            .debug_selector(move || row_selector)
            .group(group_name.clone())
            .w_full()
            .h(ROW_HEIGHT)
            .pl(match depth {
                Some(depth) => px(34. + depth as f32 * 16.),
                None => px(36.),
            })
            .pr_2()
            .gap_1()
            .overflow_hidden()
            .cursor_pointer()
            .hover(|style| style.bg(cx.theme().colors().ghost_element_hover))
            .on_click(cx.listener({
                let repository = repository.clone();
                let path = path.clone();
                move |this, _, window, cx| {
                    if let Some(repository) = repository.clone() {
                        this.open_diff(repository, path.clone(), group, window, cx);
                    }
                }
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener({
                    let repository = repository.clone();
                    let path = path.clone();
                    move |this, event: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        if let Some(repository) = repository.clone() {
                            this.deploy_file_context_menu(
                                repository,
                                path.clone(),
                                group,
                                status,
                                event.position,
                                window,
                                cx,
                            );
                        }
                    }
                }),
            )
            .child(icon)
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .overflow_hidden()
                    .child(Label::new(file_name).size(LabelSize::Small).truncate())
                    .when_some(detail, |row, detail| {
                        row.child(
                            Label::new(detail)
                                .size(LabelSize::Small)
                                .color(Color::Muted)
                                .truncate(),
                        )
                    }),
            );

        if let Some(repository) = repository {
            let open_file = {
                let repository = repository.clone();
                let path = path.clone();
                move |this: &mut Self,
                      _: &gpui::ClickEvent,
                      window: &mut Window,
                      cx: &mut Context<Self>| {
                    cx.stop_propagation();
                    this.open_file(repository.clone(), path.clone(), window, cx);
                }
            };
            let stage_changes = group == ChangeGroup::Changes;
            let stage = {
                let repository = repository.clone();
                let path = path.clone();
                move |_this: &mut Self,
                      _: &gpui::ClickEvent,
                      window: &mut Window,
                      cx: &mut Context<Self>| {
                    cx.stop_propagation();
                    stage_file_or_ask(
                        cx.weak_entity(),
                        repository.clone(),
                        path.clone(),
                        stage_changes,
                        window,
                        cx,
                    );
                }
            };
            let (stage_icon, stage_tooltip) = match group {
                ChangeGroup::Staged => (IconName::Dash, "Unstage Changes"),
                ChangeGroup::Changes => (IconName::Plus, "Stage Changes"),
            };
            let mut buttons = h_flex().gap_0p5().child(
                div()
                    .debug_selector({
                        let selector = format!("scm-open-file-{path_selector}");
                        move || selector
                    })
                    .child(
                        IconButton::new(
                            ElementId::Name(format!("scm-open-file-{}-{}", id.0, ix).into()),
                            IconName::ArrowUpRight,
                        )
                        .icon_size(IconSize::XSmall)
                        .visible_on_hover(group_name.clone())
                        .tooltip(Tooltip::text("Open File"))
                        .on_click(cx.listener(open_file)),
                    ),
            );
            if group == ChangeGroup::Changes {
                let discard = {
                    move |this: &mut Self,
                          _: &gpui::ClickEvent,
                          window: &mut Window,
                          cx: &mut Context<Self>| {
                        cx.stop_propagation();
                        this.discard(repository.clone(), path.clone(), group, window, cx);
                    }
                };
                buttons = buttons.child(
                    div()
                        .debug_selector({
                            let selector = format!("scm-discard-file-{path_selector}");
                            move || selector
                        })
                        .child(
                            IconButton::new(
                                ElementId::Name(format!("scm-discard-file-{}-{}", id.0, ix).into()),
                                IconName::Undo,
                            )
                            .icon_size(IconSize::XSmall)
                            .visible_on_hover(group_name.clone())
                            .tooltip(Tooltip::text("Discard Changes"))
                            .on_click(cx.listener(discard)),
                        ),
                );
            }
            row = row.child(
                buttons.child(
                    div()
                        .debug_selector({
                            let selector = format!("scm-stage-file-{path_selector}");
                            move || selector
                        })
                        .child(
                            IconButton::new(
                                ElementId::Name(format!("scm-stage-file-{}-{}", id.0, ix).into()),
                                stage_icon,
                            )
                            .icon_size(IconSize::XSmall)
                            .visible_on_hover(group_name)
                            .tooltip(Tooltip::text(stage_tooltip))
                            .on_click(cx.listener(stage)),
                        ),
                ),
            );
        }

        row = match status_style {
            StatusStyle::LabelColor => row.child(
                div()
                    .debug_selector({
                        let selector = format!("scm-status-label-{path_selector}");
                        move || selector
                    })
                    .child(
                        Label::new(letter)
                            .size(LabelSize::Small)
                            .weight(FontWeight::MEDIUM)
                            .color(color),
                    ),
            ),
            StatusStyle::Icon => row.child(
                div()
                    .debug_selector({
                        let selector = format!("scm-status-icon-{path_selector}");
                        move || selector
                    })
                    .child(git_status_icon(status)),
            ),
        };
        row.into_any_element()
    }
}

impl Render for ChangesSection {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.flush_pending_rows(window, cx);
        div()
            .size_full()
            .min_h_0()
            .child(
                list(
                    self.list_state.clone(),
                    cx.processor(|this, ix, window, cx| this.render_row(ix, window, cx)),
                )
                .size_full(),
            )
            .children(self.context_menu.as_ref().map(|context_menu| {
                deferred(
                    anchored()
                        .position(context_menu.position)
                        .child(context_menu.menu.clone()),
                )
            }))
    }
}

fn sort_entries(entries: &mut [StatusEntry], sort_by: CodeGitPanelSortBy) {
    match sort_by {
        CodeGitPanelSortBy::Path => {
            entries.sort_by(|left, right| left.repo_path.cmp(&right.repo_path));
        }
        CodeGitPanelSortBy::Name => entries.sort_by(|left, right| {
            left.repo_path
                .file_name()
                .cmp(&right.repo_path.file_name())
                .then_with(|| left.repo_path.cmp(&right.repo_path))
        }),
        CodeGitPanelSortBy::Status => entries.sort_by(|left, right| {
            file_status_label(left.status)
                .0
                .cmp(file_status_label(right.status).0)
                .then_with(|| left.repo_path.cmp(&right.repo_path))
        }),
    }
}

fn file_status_label(status: FileStatus) -> (&'static str, Color) {
    if status.is_conflicted() {
        ("!", Color::VersionControlConflict)
    } else if status.is_deleted() {
        ("D", Color::VersionControlDeleted)
    } else if status.is_untracked() {
        ("U", Color::VersionControlAdded)
    } else if matches!(
        status,
        FileStatus::Tracked(tracked)
            if tracked.index_status == StatusCode::Renamed
                || tracked.worktree_status == StatusCode::Renamed
    ) {
        ("R", Color::VersionControlModified)
    } else if status.is_created() {
        ("A", Color::VersionControlAdded)
    } else {
        ("M", Color::VersionControlModified)
    }
}

pub(super) async fn trash_path(
    workspace: &WeakEntity<Workspace>,
    repository: &Entity<Repository>,
    path: &RepoPath,
    cx: &mut AsyncWindowContext,
) -> anyhow::Result<()> {
    let display_path = path.to_string();
    let Some(workspace) = workspace.upgrade() else {
        anyhow::bail!("Could not move \"{display_path}\" to the trash: no workspace.");
    };
    let Some(project_path) = repository.read_with(cx, |repository, cx| {
        repository.repo_path_to_project_path(path, cx)
    }) else {
        anyhow::bail!("Could not move \"{display_path}\" to the trash: it is not in the project.");
    };
    let fs = workspace.read_with(cx, |workspace, cx| {
        workspace.project().read(cx).fs().clone()
    });
    let absolute_path =
        repository.read_with(cx, |repository, _| repository.repo_path_to_abs_path(path));
    let Some(metadata) = fs.metadata(&absolute_path).await? else {
        anyhow::bail!("Could not move \"{display_path}\" to the trash: it no longer exists.");
    };
    if !metadata.is_symlink && (metadata.is_dir || metadata.is_fifo) {
        anyhow::bail!(
            "\"{display_path}\" is not a regular file or symlink, so it was not discarded."
        );
    }
    let task = workspace.update(cx, |workspace, cx| {
        workspace
            .project()
            .update(cx, |project, cx| project.trash_file(project_path, cx))
    });
    let Some(task) = task else {
        anyhow::bail!(
            "Could not move \"{display_path}\" to the trash: the project has no entry for it."
        );
    };
    task.await?;
    Ok(())
}

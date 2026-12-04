//! VS Code's Source Control view as a dock panel.

mod branch;
mod changes;
mod commit;
mod discard;
mod git_command;
mod graph_filter;
mod head_check;
mod remote;
mod repository_menu;
mod settings;
mod stage;
mod stash;
mod text_prompt;
mod tree;

use crate::branch_diff::BranchDiff;
use crate::scm_panel::settings::CodeGitPanelSettings;
use crate::{git_graph::SidebarGraph, git_panel::GitPanel};
use ::settings::{CodeGitPanelSortBy, Settings as _, SettingsStore};
use anyhow::{Context as _, Result};
use changes::{ChangeGroup, ChangesSection};
use db::kvp::KeyValueStore;
use git::repository::LogSource;
#[cfg(test)]
use gpui::UpdateGlobal as _;
use gpui::{
    Action, Anchor, App, AsyncWindowContext, Bounds, ClickEvent, Context, DragMoveEvent, Entity,
    EventEmitter, FocusHandle, Focusable, Pixels, Render, Task, WeakEntity, Window, actions,
    relative,
};
use graph_filter::{
    GraphFilter, GraphFilterChoice, auto_ref_names, graph_filter_menu, normalize_filter,
    short_ref_name,
};
use project::{
    Fs, Project,
    git_store::{GitStore, GitStoreEvent, Repository, RepositoryEvent, RepositoryId},
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use ui::{ContextMenu, ContextMenuEntry, ContextMenuSubmenu, PopoverMenu, Tooltip, prelude::*};
use util::{ResultExt as _, TryFutureExt as _};
use workspace::{
    SERIALIZATION_THROTTLE_TIME, Toast, Workspace,
    dock::{DockPosition, Panel, PanelEvent},
    notifications::{NotificationId, NotifyTaskExt},
};

actions!(
    scm_panel,
    [
        /// Toggles focus on the Source Control panel.
        ToggleFocus
    ]
);

pub fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &ToggleFocus, window, cx| {
        workspace.toggle_panel_focus::<ScmPanel>(window, cx);
    });
}

#[derive(Clone, Copy)]
enum RemoteOperation {
    Fetch,
    FetchDefault,
    Pull,
    PullRebase,
    Push,
}

impl RemoteOperation {
    fn past_tense(self) -> &'static str {
        match self {
            Self::Fetch | Self::FetchDefault => "fetched",
            Self::Pull | Self::PullRebase => "pulled",
            Self::Push => "pushed",
        }
    }
}

/// Identifies the panel's short informational toasts.
struct ScmPanelNotice;

const SCM_PANEL_KEY: &str = "ScmPanel";
const DEFAULT_CHANGES_FRACTION: f32 = 0.4;
const MIN_SECTION_HEIGHT: Pixels = px(100.);
const DIVIDER_HEIGHT: Pixels = px(1.);
const DIVIDER_DRAG_HEIGHT: Pixels = px(8.);

#[derive(Default, Serialize, Deserialize)]
struct SerializedScmPanel {
    #[serde(default)]
    changes_collapsed: bool,
    #[serde(default)]
    graph_collapsed: bool,
    #[serde(default = "default_changes_fraction")]
    changes_fraction: f32,
    /// Work directory paths, because `RepositoryId` changes between starts.
    #[serde(default)]
    expanded_repositories: HashSet<String>,
    #[serde(default)]
    collapsed_directories: HashSet<SerializedCollapsedDirectory>,
    /// The GRAPH branch filter of each repository, keyed by work directory path.
    #[serde(default)]
    graph_filters: HashMap<String, GraphFilter>,
}

fn default_changes_fraction() -> f32 {
    DEFAULT_CHANGES_FRACTION
}

#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
struct SerializedCollapsedDirectory {
    work_directory: String,
    group: ChangeGroup,
    path: String,
}

#[derive(Clone)]
struct DraggedDivider;

/// Keeps a saved fraction finite and leaves the two sections visible.
fn saved_changes_fraction(fraction: f32) -> f32 {
    if fraction.is_finite() {
        fraction.clamp(0.1, 0.9)
    } else {
        DEFAULT_CHANGES_FRACTION
    }
}

fn changes_fraction_from_drag(position_y: Pixels, bounds: Bounds<Pixels>) -> f32 {
    let height = bounds.size.height;
    if height <= px(0.) {
        return DEFAULT_CHANGES_FRACTION;
    }
    let min_fraction = if height > MIN_SECTION_HEIGHT * 2. {
        MIN_SECTION_HEIGHT / height
    } else {
        0.5
    };
    ((position_y - bounds.top()) / height).clamp(min_fraction, 1.0 - min_fraction)
}

pub struct ScmPanel {
    focus_handle: FocusHandle,
    workspace: WeakEntity<Workspace>,
    git_store: Entity<GitStore>,
    fs: Arc<dyn Fs>,
    /// The repository picked for the graph; the project's active one until then.
    picked_repository: Option<RepositoryId>,
    graph: Option<(RepositoryId, Entity<SidebarGraph>)>,
    changes: Entity<ChangesSection>,
    changes_collapsed: bool,
    graph_collapsed: bool,
    /// Share of the area above the GRAPH header given to CHANGES while both
    /// sections are expanded.
    changes_fraction: f32,
    /// The GRAPH branch filter of each repository, keyed by work directory path.
    graph_filters: HashMap<String, GraphFilter>,
    /// Tags of the repository currently shown in the graph.
    tag_names: Vec<SharedString>,
    tags_repository: Option<RepositoryId>,
    tags_loaded: bool,
    tags_task: Option<Task<()>>,
    pending_serialization: Option<Task<()>>,
}

impl ScmPanel {
    pub async fn load(
        workspace: WeakEntity<Workspace>,
        mut cx: AsyncWindowContext,
    ) -> Result<Entity<Self>> {
        let serialized_panel = match workspace
            .read_with(&cx, |workspace, cx| {
                Self::serialization_key(workspace).map(|key| (key, KeyValueStore::global(cx)))
            })
            .ok()
            .flatten()
        {
            Some((serialization_key, kvp)) => cx
                .background_spawn(async move { kvp.read_kvp(&serialization_key) })
                .await
                .context("loading source control panel")
                .log_err()
                .flatten()
                .map(|panel| serde_json::from_str::<SerializedScmPanel>(&panel))
                .transpose()
                .log_err()
                .flatten(),
            None => None,
        };

        workspace.update_in(&mut cx, |workspace, window, cx| {
            let project = workspace.project().clone();
            let fs = workspace.app_state().fs.clone();
            let git_store = project.read(cx).git_store().clone();
            let workspace = workspace.weak_handle();
            cx.new(|cx| {
                Self::new(
                    workspace,
                    git_store,
                    project,
                    fs,
                    serialized_panel,
                    window,
                    cx,
                )
            })
        })
    }

    fn new(
        workspace: WeakEntity<Workspace>,
        git_store: Entity<GitStore>,
        project: Entity<Project>,
        fs: Arc<dyn Fs>,
        serialized_panel: Option<SerializedScmPanel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.subscribe_in(
            &git_store,
            window,
            |this, _, event, window, cx| match event {
                GitStoreEvent::RepositoryUpdated(id, repository_event, _) => {
                    let shown = this.graph_repository(cx).map(|(shown, _)| shown);
                    if shown != Some(*id) {
                        return;
                    }
                    match repository_event {
                        RepositoryEvent::HeadChanged | RepositoryEvent::BranchListChanged => {
                            this.revalidate_graph_filter(cx);
                        }
                        RepositoryEvent::TagsChanged => {
                            if let Some((_, repository)) = this.graph_repository(cx) {
                                this.reload_tags(repository, cx);
                            }
                        }
                        _ => {}
                    }
                }
                GitStoreEvent::ActiveRepositoryChanged(_)
                | GitStoreEvent::RepositoryAdded
                | GitStoreEvent::RepositoryRemoved(_) => this.update_graph(false, window, cx),
                _ => {}
            },
        )
        .detach();
        cx.observe_global_in::<SettingsStore>(window, |_, _, cx| cx.notify())
            .detach();
        let (changes_collapsed, graph_collapsed, changes_fraction, graph_filters, restored_filters) =
            match serialized_panel {
                Some(serialized) => (
                    serialized.changes_collapsed,
                    serialized.graph_collapsed,
                    saved_changes_fraction(serialized.changes_fraction),
                    serialized.graph_filters,
                    Some((
                        serialized.expanded_repositories,
                        serialized.collapsed_directories,
                    )),
                ),
                None => (
                    false,
                    false,
                    DEFAULT_CHANGES_FRACTION,
                    HashMap::default(),
                    None,
                ),
            };
        let path_style = project.read(cx).path_style(cx);
        let scm_panel = cx.entity().downgrade();
        let changes = cx.new(|cx| {
            ChangesSection::new(
                git_store.clone(),
                Some(project),
                path_style,
                workspace.clone(),
                scm_panel,
                restored_filters,
                window,
                cx,
            )
        });
        let mut this = Self {
            focus_handle: cx.focus_handle(),
            workspace,
            git_store,
            fs,
            picked_repository: None,
            graph: None,
            changes,
            changes_collapsed,
            graph_collapsed,
            changes_fraction,
            graph_filters,
            tag_names: Vec::new(),
            tags_repository: None,
            tags_loaded: false,
            tags_task: None,
            pending_serialization: None,
        };
        this.update_graph(false, window, cx);
        this
    }

    fn serialization_key(workspace: &Workspace) -> Option<String> {
        workspace
            .database_id()
            .map(|id| i64::from(id).to_string())
            .or(workspace.session_id())
            .map(|id| format!("{}-{:?}", SCM_PANEL_KEY, id))
    }

    /// Debounces saves so a drag or a burst of toggles writes once.
    fn serialize_later(cx: &mut Context<Self>) {
        let this = cx.entity();
        cx.defer(move |cx| {
            this.update(cx, |this, cx| this.serialize(cx));
        });
    }

    fn serialize(&mut self, cx: &mut Context<Self>) {
        let serialized = self.serialized_state(cx);
        let kvp = KeyValueStore::global(cx);

        self.pending_serialization = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(SERIALIZATION_THROTTLE_TIME)
                .await;
            let Some(serialization_key) = this
                .update(cx, |this, cx| {
                    this.workspace
                        .read_with(cx, |workspace, _| Self::serialization_key(workspace))
                        .ok()
                        .flatten()
                })
                .ok()
                .flatten()
            else {
                return;
            };
            cx.background_spawn(
                async move {
                    kvp.write_kvp(serialization_key, serde_json::to_string(&serialized)?)
                        .await?;
                    anyhow::Ok(())
                }
                .log_err(),
            )
            .await;
        }));
    }

    fn serialized_state(&self, cx: &App) -> SerializedScmPanel {
        let work_directories = self
            .git_store
            .read(cx)
            .repositories()
            .iter()
            .map(|(id, repository)| {
                (
                    *id,
                    repository
                        .read(cx)
                        .work_directory_abs_path
                        .to_string_lossy()
                        .into_owned(),
                )
            })
            .collect::<HashMap<_, _>>();
        let changes = self.changes.read(cx);
        let expanded_repositories = changes
            .expanded_repositories
            .iter()
            .filter_map(|id| work_directories.get(id).cloned())
            .collect();
        let collapsed_directories = changes
            .collapsed_directories
            .iter()
            .filter_map(|(id, group, path)| {
                work_directories
                    .get(id)
                    .map(|work_directory| SerializedCollapsedDirectory {
                        work_directory: work_directory.clone(),
                        group: *group,
                        path: path.as_unix_str().to_owned(),
                    })
            })
            .collect();

        let graph_filters = work_directories
            .values()
            .filter_map(|work_directory| {
                self.graph_filters
                    .get(work_directory)
                    .cloned()
                    .map(|filter| (work_directory.clone(), filter))
            })
            .collect();

        SerializedScmPanel {
            changes_collapsed: self.changes_collapsed,
            graph_collapsed: self.graph_collapsed,
            changes_fraction: self.changes_fraction,
            expanded_repositories,
            collapsed_directories,
            graph_filters,
        }
    }

    fn on_divider_drag(&mut self, event: &DragMoveEvent<DraggedDivider>) {
        self.changes_fraction = changes_fraction_from_drag(event.event.position.y, event.bounds);
    }

    fn reset_changes_fraction(&mut self) {
        self.changes_fraction = DEFAULT_CHANGES_FRACTION;
    }

    fn graph_repository(&self, cx: &App) -> Option<(RepositoryId, Entity<Repository>)> {
        let git_store = self.git_store.read(cx);
        let picked = self
            .picked_repository
            .and_then(|id| git_store.repositories().get(&id).cloned());
        let repository = picked.or_else(|| git_store.active_repository())?;
        Some((repository.read(cx).id, repository))
    }

    /// The saved GRAPH filter of the repository, All when it was never changed.
    fn graph_filter_for(&self, repository: &Entity<Repository>, cx: &App) -> GraphFilter {
        let work_directory = repository
            .read(cx)
            .work_directory_abs_path
            .to_string_lossy();
        self.graph_filters
            .get(work_directory.as_ref())
            .cloned()
            .unwrap_or_default()
    }

    fn known_refs(repository: &Repository) -> HashSet<SharedString> {
        repository
            .branch_list
            .iter()
            .map(|branch| branch.ref_name.clone())
            .collect()
    }

    fn known_tag_refs(&self) -> HashSet<SharedString> {
        self.tag_names
            .iter()
            .map(|tag| SharedString::from(format!("refs/tags/{tag}")))
            .collect()
    }

    fn tags_loaded_for(&self, repository: &Repository) -> bool {
        self.tags_loaded && self.tags_repository == Some(repository.id)
    }

    fn normalize_filter_for(&self, filter: GraphFilter, repository: &Repository) -> GraphFilter {
        normalize_filter(
            filter,
            &Self::known_refs(repository),
            &self.known_tag_refs(),
            self.tags_loaded_for(repository),
        )
    }

    fn log_source_for_filter(&self, filter: &GraphFilter, repository: &Repository) -> LogSource {
        match filter {
            GraphFilter::All => LogSource::All,
            GraphFilter::Auto => {
                let refs = auto_ref_names(
                    repository.branch.as_ref(),
                    repository.remote_default_branch.as_deref(),
                    &Self::known_refs(repository),
                );
                if refs.is_empty() {
                    LogSource::All
                } else {
                    LogSource::Refs(refs)
                }
            }
            GraphFilter::Refs(refs) => LogSource::Refs(refs.clone()),
        }
    }

    /// The source the graph should load, after dropping saved refs the repository no longer has.
    fn graph_log_source(&mut self, repository: &Entity<Repository>, cx: &App) -> LogSource {
        let repository = repository.read(cx);
        let work_directory = repository
            .work_directory_abs_path
            .to_string_lossy()
            .into_owned();
        let stored = self
            .graph_filters
            .get(&work_directory)
            .cloned()
            .unwrap_or_default();
        let normalized = self.normalize_filter_for(stored.clone(), repository);
        if normalized != stored {
            self.graph_filters
                .insert(work_directory, normalized.clone());
        }
        self.log_source_for_filter(&normalized, repository)
    }

    /// Stores the choice for the repository shown and switches the graph to it.
    fn apply_graph_filter(&mut self, filter: GraphFilter, cx: &mut Context<Self>) -> GraphFilter {
        let Some((_, repository)) = self.graph_repository(cx) else {
            return GraphFilter::All;
        };
        let work_directory = repository
            .read(cx)
            .work_directory_abs_path
            .to_string_lossy()
            .into_owned();
        let (normalized, source) = {
            let repository = repository.read(cx);
            let normalized = self.normalize_filter_for(filter, repository);
            let source = self.log_source_for_filter(&normalized, repository);
            (normalized, source)
        };
        self.graph_filters
            .insert(work_directory, normalized.clone());
        if let Some((_, graph)) = &self.graph {
            graph.update(cx, |graph, cx| graph.set_log_source(source, cx));
        }
        Self::serialize_later(cx);
        cx.notify();
        normalized
    }

    /// Drops refs that vanished and follows the current branch while the filter is Auto.
    fn revalidate_graph_filter(&mut self, cx: &mut Context<Self>) {
        let Some((_, repository)) = self.graph_repository(cx) else {
            return;
        };
        let repository = repository.read(cx);
        let work_directory = repository
            .work_directory_abs_path
            .to_string_lossy()
            .into_owned();
        let Some(stored) = self.graph_filters.get(&work_directory).cloned() else {
            return;
        };
        let normalized = self.normalize_filter_for(stored.clone(), repository);
        let source = self.log_source_for_filter(&normalized, repository);
        if normalized != stored {
            self.graph_filters.insert(work_directory, normalized);
        }
        if let Some((_, graph)) = &self.graph {
            graph.update(cx, |graph, cx| graph.set_log_source(source, cx));
        }
    }

    fn reload_tags(&mut self, repository: Entity<Repository>, cx: &mut Context<Self>) {
        let repository_id = repository.read(cx).id;
        let tags = git_command::capture_git_result(
            repository,
            vec!["tag".to_owned(), "--list".to_owned()],
            cx,
        );
        self.tags_task = Some(cx.spawn(async move |this, cx| {
            let result = tags.await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(output) => {
                        this.tag_names = changes::local_tag_names(&output);
                        this.tags_repository = Some(repository_id);
                        this.tags_loaded = true;
                        this.revalidate_graph_filter(cx);
                    }
                    Err(error) => {
                        log::warn!("listing tags for the graph filter failed: {error}");
                    }
                }
                cx.notify();
            })
            .log_err();
        }));
    }

    fn filter_choices(&self, repository: &Entity<Repository>, cx: &App) -> Vec<GraphFilterChoice> {
        let repository = repository.read(cx);
        let mut branches: Vec<_> = repository
            .branch_list
            .iter()
            .map(|branch| GraphFilterChoice::Ref {
                ref_name: branch.ref_name.clone(),
                display: SharedString::from(branch.name().to_owned()),
            })
            .collect();
        branches.sort_by(|a, b| a.display().as_ref().cmp(b.display().as_ref()));
        let mut tags: Vec<_> = self
            .tag_names
            .iter()
            .filter(|_| self.tags_loaded_for(repository))
            .map(|tag| GraphFilterChoice::Ref {
                ref_name: SharedString::from(format!("refs/tags/{tag}")),
                display: tag.clone(),
            })
            .collect();
        tags.sort_by(|a, b| a.display().as_ref().cmp(b.display().as_ref()));

        let mut choices = Vec::with_capacity(2 + branches.len() + tags.len());
        choices.push(GraphFilterChoice::All);
        choices.push(GraphFilterChoice::Auto);
        choices.extend(branches);
        choices.extend(tags);
        choices
    }

    /// The choices of the filter menu, built when it opens rather than on every redraw.
    fn graph_filter_choices(&self, cx: &App) -> Arc<[GraphFilterChoice]> {
        match self.graph_repository(cx) {
            Some((_, repository)) => self.filter_choices(&repository, cx).into(),
            None => vec![GraphFilterChoice::All, GraphFilterChoice::Auto].into(),
        }
    }

    fn filter_label(
        &self,
        filter: &GraphFilter,
        repository: &Entity<Repository>,
        cx: &App,
    ) -> SharedString {
        match filter {
            GraphFilter::All => "All".into(),
            GraphFilter::Auto => "Auto".into(),
            GraphFilter::Refs(refs) => match refs.as_slice() {
                [ref_name] => repository
                    .read(cx)
                    .branch_list
                    .iter()
                    .find(|branch| &branch.ref_name == ref_name)
                    .map(|branch| SharedString::from(branch.name().to_owned()))
                    .unwrap_or_else(|| short_ref_name(ref_name)),
                refs => format!("{} branches", refs.len()).into(),
            },
        }
    }

    fn current_commit_is_shown(
        &self,
        filter: &GraphFilter,
        repository: &Entity<Repository>,
        cx: &App,
    ) -> bool {
        let GraphFilter::Refs(refs) = filter else {
            return true;
        };
        let Some((_, graph)) = &self.graph else {
            return true;
        };
        let graph = graph.read(cx);
        let Some(head) = graph.head_oid(cx) else {
            return true;
        };
        if graph.has_loaded_log(cx) {
            return graph.shows_commit(head, cx);
        }
        let repository = repository.read(cx);
        let Some(branch) = repository.branch.as_ref() else {
            return false;
        };
        if refs.contains(&branch.ref_name) {
            return true;
        }
        // The upstream ref reaches HEAD only while HEAD is not ahead of it.
        branch.upstream.as_ref().is_some_and(|upstream| {
            upstream
                .tracking
                .status()
                .is_some_and(|status| status.ahead == 0)
                && refs.contains(&upstream.ref_name)
        })
    }

    fn reveal_current_commit(&mut self, cx: &mut Context<Self>) {
        let Some((_, repository)) = self.graph_repository(cx) else {
            return;
        };
        let filter = self.graph_filter_for(&repository, cx);
        if !self.current_commit_is_shown(&filter, &repository, cx) {
            self.apply_graph_filter(GraphFilter::Auto, cx);
        }
        if let Some((_, graph)) = &self.graph {
            graph.update(cx, |graph, cx| graph.reveal_head(cx));
        }
    }

    fn update_graph(&mut self, create: bool, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.graph_repository(cx);
        let log_source = shown
            .as_ref()
            .map(|(_, repository)| self.graph_log_source(repository, cx));
        let shown_id = shown.as_ref().map(|(id, _)| *id);
        let graph_id = self.graph.as_ref().map(|(id, _)| *id);

        if shown.is_none() {
            self.graph = None;
        } else if let Some(shown_id) = shown_id
            && graph_id != Some(shown_id)
        {
            if let Some((_, graph)) = &self.graph {
                graph.update(cx, |graph, cx| graph.set_repository(shown_id, cx));
                if let Some(log_source) = &log_source {
                    graph.update(cx, |graph, cx| graph.set_log_source(log_source.clone(), cx));
                }
                if let Some((current, _)) = self.graph.as_mut() {
                    *current = shown_id;
                }
                if let Some((_, repository)) = &shown {
                    self.reload_tags(repository.clone(), cx);
                }
            } else if create && let Some((id, repository)) = &shown {
                // A hidden panel renders neither the graph nor the log behind it, so its
                // callers pass `false` here and the build waits for the first render.
                let (git_store, workspace) = (self.git_store.clone(), self.workspace.clone());
                let log_source = log_source.unwrap_or(LogSource::All);
                let graph = cx
                    .new(|cx| SidebarGraph::new(*id, git_store, workspace, log_source, window, cx));
                self.graph = Some((*id, graph));
                self.reload_tags(repository.clone(), cx);
            }
        }
        cx.notify();
    }

    /// Switches the graph to `id`, even when another repository is active.
    fn show_repository_in_graph(
        &mut self,
        id: RepositoryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.picked_repository = Some(id);
        if self.graph_collapsed {
            self.graph_collapsed = false;
            Self::serialize_later(cx);
        }
        self.update_graph(false, window, cx);
    }

    fn review_branch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, repository)) = self.graph_repository(cx) else {
            return;
        };
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let project = workspace.read(cx).project().clone();
        let repository_name = repository.read(cx).display_name();
        let default_branch = repository.update(cx, |repository, _| repository.default_branch(true));
        let task = cx.spawn_in(window, async move |_, cx| {
            let base_ref = default_branch.await??;
            workspace.update_in(cx, |workspace, window, cx| {
                let Some(base_ref) = base_ref else {
                    workspace.show_toast(
                        Toast::new(
                            NotificationId::unique::<ScmPanelNotice>(),
                            format!("Could not find the default branch of \"{repository_name}\"."),
                        )
                        .autohide(),
                        cx,
                    );
                    return;
                };
                BranchDiff::deploy_branch_diff_with_base_ref(
                    workspace, project, repository, base_ref, None, None, window, cx,
                );
            })?;
            anyhow::Ok(())
        });
        task.detach_and_notify_err(self.workspace.clone(), window, cx);
    }

    /// Runs the Git Panel's operation, with its password prompts and messages, on `repository`.
    fn run_remote_operation(
        &mut self,
        repository: Entity<Repository>,
        operation: RemoteOperation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        repository.update(cx, |repository, cx| repository.set_as_active_repository(cx));
        let (workspace, git_store) = (self.workspace.clone(), self.git_store.clone());
        // The Git Panel follows the active repository once this update is done.
        window.defer(cx, move |window, cx| {
            if git_store.read(cx).active_repository().as_ref() != Some(&repository) {
                if let Some(workspace) = workspace.upgrade() {
                    workspace.update(cx, |workspace, cx| {
                        workspace.show_toast(
                            Toast::new(
                                NotificationId::unique::<ScmPanelNotice>(),
                                format!(
                                    "The active repository changed, so nothing was {}.",
                                    operation.past_tense()
                                ),
                            )
                            .autohide(),
                            cx,
                        );
                    });
                }
                return;
            }
            let panel = workspace
                .read_with(cx, |workspace, cx| workspace.panel::<GitPanel>(cx))
                .ok()
                .flatten();
            let Some(panel) = panel else { return };
            panel.update(cx, |panel, cx| match operation {
                RemoteOperation::Fetch => panel.fetch(true, window, cx),
                RemoteOperation::FetchDefault => panel.fetch(false, window, cx),
                RemoteOperation::Pull => panel.pull(false, window, cx),
                RemoteOperation::PullRebase => panel.pull(true, window, cx),
                RemoteOperation::Push => panel.push(false, false, window, cx),
            });
        });
    }

    fn render_repository_picker(
        &self,
        repository: &Entity<Repository>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let this = cx.weak_entity();
        let git_store = self.git_store.clone();
        PopoverMenu::new("scm-graph-repository")
            .trigger(
                Button::new(
                    "scm-graph-repository-button",
                    repository.read(cx).display_name(),
                )
                .label_size(LabelSize::Small)
                .truncate(true),
            )
            .menu(move |window, cx| {
                let mut repositories: Vec<_> = git_store
                    .read(cx)
                    .repositories()
                    .iter()
                    .map(|(id, repository)| (*id, repository.read(cx).display_name()))
                    .collect();
                repositories.sort_by(|a, b| a.1.cmp(&b.1));
                let this = this.clone();
                Some(ContextMenu::build(window, cx, move |menu, _, _| {
                    repositories.into_iter().fold(menu, |menu, (id, name)| {
                        let this = this.clone();
                        menu.entry(name, None, move |window, cx| {
                            this.update(cx, |this, cx| {
                                this.picked_repository = Some(id);
                                this.update_graph(false, window, cx);
                            })
                            .log_err();
                        })
                    })
                }))
            })
    }

    fn set_tree_view(&self, tree_view: bool, cx: &mut Context<Self>) {
        #[cfg(test)]
        {
            // Tests must not write the user's settings file.
            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |settings| {
                    settings.code_git_panel.get_or_insert_default().tree_view = Some(tree_view);
                });
            });
        }
        #[cfg(not(test))]
        ::settings::update_settings_file(self.fs.clone(), cx, move |settings, _| {
            settings.code_git_panel.get_or_insert_default().tree_view = Some(tree_view);
        });
    }

    fn set_sort_by(&self, sort_by: CodeGitPanelSortBy, cx: &mut Context<Self>) {
        #[cfg(test)]
        {
            // Tests must not write the user's settings file.
            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |settings| {
                    settings.code_git_panel.get_or_insert_default().sort_by = Some(sort_by);
                });
            });
        }
        #[cfg(not(test))]
        ::settings::update_settings_file(self.fs.clone(), cx, move |settings, _| {
            settings.code_git_panel.get_or_insert_default().sort_by = Some(sort_by);
        });
    }

    fn render_changes_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let collapsed = self.changes_collapsed;
        let tree_view = CodeGitPanelSettings::get_global(cx).tree_view;
        let repository = self.graph_repository(cx).map(|(_, repository)| repository);
        let review_tooltip = match (&repository, self.git_store.read(cx).repositories().len()) {
            (Some(repository), count) if count > 1 => format!(
                "Review Branch in \"{}\"",
                repository.read(cx).display_name()
            ),
            _ => "Review Branch".to_owned(),
        };
        h_flex()
            .flex_none()
            .h_7()
            .px_2()
            .gap_1()
            .justify_between()
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        div()
                            .id("scm-changes-collapse")
                            .debug_selector(|| "scm-changes-collapse".into())
                            .flex_none()
                            .cursor_pointer()
                            .child(
                                Icon::new(if collapsed {
                                    IconName::ChevronRight
                                } else {
                                    IconName::ChevronDown
                                })
                                .size(IconSize::Small)
                                .color(Color::Muted),
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.changes_collapsed = !this.changes_collapsed;
                                Self::serialize_later(cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        Label::new("CHANGES")
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    ),
            )
            .child(
                h_flex()
                    .gap_0p5()
                    .child(
                        div().debug_selector(|| "scm-view-toggle".into()).child(
                            IconButton::new("scm-view-toggle", IconName::ListTree)
                                .icon_size(IconSize::Small)
                                .tooltip(Tooltip::text(if tree_view {
                                    "View as List"
                                } else {
                                    "View as Tree"
                                }))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.set_tree_view(!tree_view, cx);
                                })),
                        ),
                    )
                    .child(
                        div().debug_selector(|| "scm-review-branch".into()).child(
                            IconButton::new("scm-review-branch", IconName::DiffSplit)
                                .icon_size(IconSize::Small)
                                .disabled(repository.is_none())
                                .tooltip(Tooltip::text(review_tooltip))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.review_branch(window, cx);
                                })),
                        ),
                    )
                    .child(
                        div().debug_selector(|| "scm-collapse-all".into()).child(
                            IconButton::new("scm-collapse-all", IconName::FoldVertical)
                                .icon_size(IconSize::Small)
                                .tooltip(Tooltip::text("Collapse All Repositories"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.changes
                                        .update(cx, |changes, cx| changes.collapse_all(cx));
                                })),
                        ),
                    )
                    .child(
                        div()
                            .debug_selector(|| "scm-changes-menu-trigger".into())
                            .child(self.render_changes_menu(cx)),
                    ),
            )
    }

    fn render_changes_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.weak_entity();
        PopoverMenu::new("scm-changes-menu")
            .trigger_with_tooltip(
                IconButton::new("scm-changes-menu-trigger", IconName::Ellipsis)
                    .icon_size(IconSize::Small),
                Tooltip::text("More Actions"),
            )
            .menu(move |window, cx| {
                let this = this.clone();
                Some(ContextMenu::build(window, cx, move |menu, _, _| {
                    menu.item(ContextMenuSubmenu::new("View & Sort", {
                        let this = this.clone();
                        move |menu, window, cx| view_and_sort_menu(menu, this.clone(), window, cx)
                    }))
                    .separator()
                    .entry("Refresh All", None, {
                        let this = this.clone();
                        move |_window: &mut Window, cx: &mut App| {
                            this.update(cx, |this, cx| {
                                this.changes
                                    .update(cx, |changes, cx| changes.refresh_all(cx));
                            })
                            .log_err();
                        }
                    })
                    .entry(
                        "Fetch All",
                        None,
                        move |window: &mut Window, cx: &mut App| {
                            this.update(cx, |this, cx| {
                                this.changes
                                    .update(cx, |changes, cx| changes.fetch_all(window, cx));
                            })
                            .log_err();
                        },
                    )
                }))
            })
            .anchor(Anchor::BottomRight)
    }

    fn render_graph_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let repository = self.graph_repository(cx).map(|(_, repository)| repository);
        let wrap = |selector: &'static str, button: IconButton| {
            div()
                .debug_selector(move || selector.to_owned())
                .child(button)
        };
        let collapsed = self.graph_collapsed;
        h_flex()
            .flex_none()
            .h_7()
            .px_2()
            .gap_1()
            .justify_between()
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        div()
                            .id("scm-graph-collapse")
                            .debug_selector(|| "scm-graph-collapse".into())
                            .flex_none()
                            .cursor_pointer()
                            .child(
                                Icon::new(if collapsed {
                                    IconName::ChevronRight
                                } else {
                                    IconName::ChevronDown
                                })
                                .size(IconSize::Small)
                                .color(Color::Muted),
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.graph_collapsed = !this.graph_collapsed;
                                Self::serialize_later(cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        Label::new("GRAPH")
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    ),
            )
            .children(repository.map(|repository| {
                let operation = |operation: RemoteOperation| {
                    let repository = repository.clone();
                    cx.listener(move |this, _: &gpui::ClickEvent, window, cx| {
                        this.run_remote_operation(repository.clone(), operation, window, cx)
                    })
                };
                let (fetch, pull, push) = (
                    operation(RemoteOperation::Fetch),
                    operation(RemoteOperation::Pull),
                    operation(RemoteOperation::Push),
                );
                let filter = self.graph_filter_for(&repository, cx);
                let filter_label = self.filter_label(&filter, &repository, cx);
                h_flex()
                    .min_w_0()
                    .child(
                        div()
                            .debug_selector(|| "scm-graph-repository-button".into())
                            .child(self.render_repository_picker(&repository, cx)),
                    )
                    .child(
                        div()
                            .debug_selector(|| "scm-graph-filter-button".into())
                            .child(graph_filter_menu(filter_label, cx.weak_entity(), filter)),
                    )
                    .child(wrap(
                        "scm-graph-head",
                        IconButton::new("scm-graph-head", IconName::Crosshair)
                            .icon_size(IconSize::Small)
                            .tooltip(Tooltip::text("Go to Current Commit"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.reveal_current_commit(cx);
                            })),
                    ))
                    .child(wrap(
                        "scm-graph-fetch",
                        IconButton::new("scm-graph-fetch", IconName::CloudDownload)
                            .icon_size(IconSize::Small)
                            .tooltip(Tooltip::text("Fetch"))
                            .on_click(fetch),
                    ))
                    .child(wrap(
                        "scm-graph-pull",
                        IconButton::new("scm-graph-pull", IconName::ArrowDown)
                            .icon_size(IconSize::Small)
                            .tooltip(Tooltip::text("Pull"))
                            .on_click(pull),
                    ))
                    .child(wrap(
                        "scm-graph-push",
                        IconButton::new("scm-graph-push", IconName::ArrowUp)
                            .icon_size(IconSize::Small)
                            .tooltip(Tooltip::text("Push"))
                            .on_click(push),
                    ))
                    .child(wrap(
                        "scm-graph-refresh",
                        IconButton::new("scm-graph-refresh", IconName::RotateCw)
                            .icon_size(IconSize::Small)
                            .tooltip(Tooltip::text("Refresh"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some((_, graph)) = &this.graph {
                                    graph.update(cx, |graph, cx| graph.refresh(cx));
                                }
                            })),
                    ))
            }))
    }
}

impl ScmPanel {
    fn render_divider(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id("scm-divider")
            .relative()
            .flex_none()
            .w_full()
            .h(DIVIDER_HEIGHT)
            .bg(cx.theme().colors().border_variant)
            .child(
                div()
                    .id("scm-divider-handle")
                    .debug_selector(|| "scm-divider-handle".into())
                    .absolute()
                    .top(DIVIDER_DRAG_HEIGHT * -0.5)
                    .h(DIVIDER_DRAG_HEIGHT)
                    .w_full()
                    .cursor_row_resize()
                    .block_mouse_except_scroll()
                    .on_click(cx.listener(|this, event: &ClickEvent, _, cx| {
                        if event.click_count() >= 2 {
                            this.reset_changes_fraction();
                            Self::serialize_later(cx);
                        }
                        cx.stop_propagation();
                    }))
                    .on_drag(DraggedDivider, |_, _, _, cx| cx.new(|_| gpui::Empty)),
            )
            .into_any_element()
    }

    fn render_graph_body(&self) -> AnyElement {
        div()
            .flex_1()
            .min_h_0()
            .map(|body| match &self.graph {
                Some((_, graph)) => body.child(graph.clone()),
                None => body
                    .p_2()
                    .child(Label::new("No Git repository in this project").color(Color::Muted)),
            })
            .into_any_element()
    }
}

impl Render for ScmPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.graph.is_none() {
            self.update_graph(true, window, cx);
        }
        let changes_collapsed = self.changes_collapsed;
        let graph_collapsed = self.graph_collapsed;
        let mut panel = v_flex()
            .key_context("ScmPanel")
            .debug_selector(|| "scm-panel".into())
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().colors().panel_background)
            .child(self.render_changes_header(cx));

        if !changes_collapsed && !graph_collapsed {
            panel = panel.child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .on_drag_move::<DraggedDivider>(cx.listener(
                        |this, event: &DragMoveEvent<DraggedDivider>, _, cx| {
                            this.on_divider_drag(event);
                            Self::serialize_later(cx);
                            cx.notify();
                        },
                    ))
                    // Registering a drop target ends the drag here; the share was
                    // already applied while dragging.
                    .on_drop::<DraggedDivider>(|_, _, _| {})
                    .child(
                        div()
                            .min_h(MIN_SECTION_HEIGHT)
                            .flex_shrink_1()
                            .flex_basis(relative(self.changes_fraction))
                            .child(self.changes.clone()),
                    )
                    .child(self.render_divider(cx))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_h(MIN_SECTION_HEIGHT)
                            .child(self.render_graph_header(cx))
                            .child(self.render_graph_body()),
                    ),
            );
        } else {
            if !changes_collapsed {
                panel = panel.child(div().flex_1().min_h_0().child(self.changes.clone()));
            }
            panel = panel.child(self.render_graph_header(cx));
            if !graph_collapsed {
                panel = panel.child(self.render_graph_body());
            }
        }
        panel
    }
}

impl Focusable for ScmPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<PanelEvent> for ScmPanel {}

impl Panel for ScmPanel {
    fn persistent_name() -> &'static str {
        "ScmPanel"
    }

    fn panel_key() -> &'static str {
        "ScmPanel"
    }

    fn position(&self, _: &Window, cx: &App) -> DockPosition {
        CodeGitPanelSettings::get_global(cx).dock
    }

    fn position_is_valid(&self, position: DockPosition) -> bool {
        matches!(position, DockPosition::Left | DockPosition::Right)
    }

    fn set_position(&mut self, position: DockPosition, _: &mut Window, cx: &mut Context<Self>) {
        ::settings::update_settings_file(self.fs.clone(), cx, move |settings, _| {
            settings.code_git_panel.get_or_insert_default().dock = Some(position.into());
        });
    }

    fn default_size(&self, _: &Window, cx: &App) -> Pixels {
        CodeGitPanelSettings::get_global(cx).default_width
    }

    fn icon(&self, _: &Window, cx: &App) -> Option<IconName> {
        CodeGitPanelSettings::get_global(cx)
            .button
            .then_some(IconName::GitGraph)
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("Source Control")
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn starts_open(&self, _: &Window, cx: &App) -> bool {
        CodeGitPanelSettings::get_global(cx).starts_open
    }

    fn hide_button_setting(&self, _: &App) -> Option<workspace::HideStatusItem> {
        Some(workspace::HideStatusItem::new(|settings| {
            settings.code_git_panel.get_or_insert_default().button = Some(false);
        }))
    }

    fn activation_priority(&self) -> u32 {
        8
    }

    fn set_active(&mut self, active: bool, _: &mut Window, cx: &mut Context<Self>) {
        self.changes
            .update(cx, |changes, cx| changes.set_panel_visible(active, cx));
    }
}

fn view_and_sort_menu(
    menu: ContextMenu,
    panel: WeakEntity<ScmPanel>,
    _window: &mut Window,
    cx: &mut Context<ContextMenu>,
) -> ContextMenu {
    let settings = CodeGitPanelSettings::get_global(cx);
    let tree_view = settings.tree_view;
    let sort_by = settings.sort_by;
    let repositories = panel
        .read_with(cx, |panel, cx| {
            panel.changes.read(cx).repositories_for_menu(cx)
        })
        .unwrap_or_default();
    let visible_count = repositories
        .iter()
        .filter(|(_, _, visible)| *visible)
        .count();

    let repositories_panel = panel.clone();
    let repositories_item = ContextMenuSubmenu::new("Repositories", move |menu, _window, _cx| {
        repositories.iter().fold(menu, |menu, (id, name, visible)| {
            let id = *id;
            let visible = *visible;
            let panel = repositories_panel.clone();
            menu.item(
                ContextMenuEntry::new(name.clone())
                    .toggle(IconPosition::End, visible)
                    .disabled(visible && visible_count == 1)
                    .handler(move |_window, cx| {
                        panel
                            .update(cx, |panel, cx| {
                                panel.changes.update(cx, |changes, cx| {
                                    changes.set_repository_visible(id, !visible, cx);
                                });
                            })
                            .log_err();
                    }),
            )
        })
    });

    let view_entry = |label: &'static str, checked: bool, value: bool| {
        let panel = panel.clone();
        ContextMenuEntry::new(label)
            .toggle(IconPosition::End, checked)
            .handler(move |_window, cx| {
                panel
                    .update(cx, |panel, cx| panel.set_tree_view(value, cx))
                    .log_err();
            })
    };
    let sort_entry = |label: &'static str, checked: bool, value: CodeGitPanelSortBy| {
        let panel = panel.clone();
        ContextMenuEntry::new(label)
            .toggle(IconPosition::End, checked)
            .disabled(tree_view)
            .handler(move |_window, cx| {
                panel
                    .update(cx, |panel, cx| panel.set_sort_by(value, cx))
                    .log_err();
            })
    };

    menu.item(repositories_item)
        .separator()
        .item(view_entry("View as List", !tree_view, false))
        .item(view_entry("View as Tree", tree_view, true))
        .separator()
        .item(sort_entry(
            "Sort Changes by Name",
            sort_by == CodeGitPanelSortBy::Name,
            CodeGitPanelSortBy::Name,
        ))
        .item(sort_entry(
            "Sort Changes by Path",
            sort_by == CodeGitPanelSortBy::Path,
            CodeGitPanelSortBy::Path,
        ))
        .item(sort_entry(
            "Sort Changes by Status",
            sort_by == CodeGitPanelSortBy::Status,
            CodeGitPanelSortBy::Status,
        ))
}

#[cfg(test)]
mod tests {
    use ::settings::SettingsStore;
    use collections::HashMap;
    use git::Oid;
    use git::repository::{
        CommitData, InitialGraphCommitData, LogOrder, LogSource, RepoPath, Upstream,
        UpstreamTracking, UpstreamTrackingStatus, repo_path,
    };
    use git::stash::{GitStash, StashEntry};
    use git::status::{FileStatus, StatusCode, TrackedStatus, UnmergedStatus, UnmergedStatusCode};
    use gpui::{EntityId, TestAppContext, VisualTestContext};
    use project::git_store::{
        GitStore, Repository, RepositoryEvent, RepositoryId, diff_buffer_list::DiffBase,
    };
    use project::{FakeFs, Project};
    use serde_json::json;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::Duration;
    use theme::LoadThemes;
    use util::path;
    use workspace::MultiWorkspace;

    use super::changes::{ChangeGroup, ChangesSection, CommitKind, StashAction};
    use super::head_check::HeadCheck;
    use super::stage::stage_file_or_ask;
    use super::*;

    fn init_test(cx: &mut TestAppContext) {
        zlog::init_test();

        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(LoadThemes::JustBase, cx);
            language_model::init(cx);
            editor::init(cx);
            crate::init(cx);
        });
    }

    #[gpui::test]
    async fn test_load_builds_panel_from_a_workspace_update(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.background_executor.clone());
        fs.insert_tree(
            path!("/project"),
            json!({
                ".git": {},
                "changed.txt": "changed\n",
                "src": { "lib.rs": "lib\n" },
            }),
        )
        .await;
        fs.set_status_for_repo(
            path!("/project/.git").as_ref(),
            &[
                ("changed.txt", StatusCode::Modified.worktree()),
                ("src/lib.rs", StatusCode::Modified.worktree()),
            ],
        );

        let project = Project::test(fs.clone(), [Path::new(path!("/project"))], cx).await;
        let window_handle =
            cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace = window_handle
            .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
            .expect("test workspace should exist");
        let mut cx = VisualTestContext::from_window(window_handle.into(), cx);
        cx.read(|cx| {
            project
                .read(cx)
                .worktrees(cx)
                .next()
                .expect("project should have a worktree")
                .read(cx)
                .as_local()
                .expect("worktree should be local")
                .scan_complete()
        })
        .await;
        cx.executor().run_until_parked();

        let async_cx = cx.update(|window, cx| window.to_async(cx));
        let panel = ScmPanel::load(workspace.downgrade(), async_cx)
            .await
            .expect("the panel should load while the workspace is being updated");
        cx.run_until_parked();

        workspace.update_in(&mut cx, |workspace, window, cx| {
            workspace.add_panel(panel.clone(), window, cx);
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();

        let (changes, repository_id) = cx.read(|cx| {
            let changes = panel.read(cx).changes.clone();
            let git_store = project.read(cx).git_store().clone();
            let repository_id = git_store
                .read(cx)
                .repositories()
                .values()
                .next()
                .map(|repository| repository.read(cx).id)
                .expect("the test project should have a repository");
            (changes, repository_id)
        });
        let state = repository_menu::RepositoryMenuState {
            commands_available: false,
            rebase_in_progress: false,
            undo_disabled: true,
        };
        let draw_menu = |cx: &mut VisualTestContext, menu: Entity<ContextMenu>| {
            cx.draw(
                gpui::point(px(0.), px(0.)),
                gpui::size(px(360.), px(600.)),
                |_, _| menu.into_any_element(),
            );
            cx.run_until_parked();
        };

        let menu = cx.update(|window, cx| {
            let changes = changes.downgrade();
            ContextMenu::build(window, cx, move |menu, window, cx| {
                repository_menu::build(menu, repository_id, changes.clone(), state, window, cx)
            })
        });
        draw_menu(&mut cx, menu);

        let menu = cx.update(|window, cx| {
            let changes = changes.downgrade();
            ContextMenu::build(window, cx, move |menu, window, cx| {
                repository_menu::build_commit_menu(
                    menu,
                    repository_id,
                    changes.clone(),
                    state,
                    window,
                    cx,
                )
            })
        });
        draw_menu(&mut cx, menu);

        let menu = cx.update(|window, cx| {
            let changes = changes.downgrade();
            ContextMenu::build(window, cx, move |menu, window, cx| {
                repository_menu::build_changes_menu(menu, repository_id, changes, window, cx)
            })
        });
        draw_menu(&mut cx, menu);

        let menu = cx.update(|window, cx| {
            let changes = changes.downgrade();
            ContextMenu::build(window, cx, move |menu, window, cx| {
                repository_menu::build_pull_push_menu(
                    menu,
                    repository_id,
                    changes.clone(),
                    state,
                    window,
                    cx,
                )
            })
        });
        draw_menu(&mut cx, menu);

        let menu = cx.update(|window, cx| {
            let changes = changes.downgrade();
            ContextMenu::build(window, cx, move |menu, window, cx| {
                repository_menu::build_branch_menu(
                    menu,
                    repository_id,
                    changes.clone(),
                    state,
                    window,
                    cx,
                )
            })
        });
        draw_menu(&mut cx, menu);

        let menu = cx.update(|window, cx| {
            let changes = changes.downgrade();
            ContextMenu::build(window, cx, move |menu, window, cx| {
                repository_menu::build_remote_menu(
                    menu,
                    repository_id,
                    changes.clone(),
                    state,
                    window,
                    cx,
                )
            })
        });
        draw_menu(&mut cx, menu);

        let menu = cx.update(|window, cx| {
            let changes = changes.downgrade();
            ContextMenu::build(window, cx, move |menu, window, cx| {
                repository_menu::build_stash_menu(
                    menu,
                    repository_id,
                    changes.clone(),
                    state,
                    window,
                    cx,
                )
            })
        });
        draw_menu(&mut cx, menu);

        let menu = cx.update(|window, cx| {
            let changes = changes.downgrade();
            ContextMenu::build(window, cx, move |menu, window, cx| {
                repository_menu::build_tags_menu(
                    menu,
                    repository_id,
                    changes.clone(),
                    state,
                    window,
                    cx,
                )
            })
        });
        draw_menu(&mut cx, menu);

        let menu = cx.update(|window, cx| {
            let changes = changes.downgrade();
            ContextMenu::build(window, cx, move |menu, window, cx| {
                repository_menu::build_worktrees_menu(
                    menu,
                    repository_id,
                    changes.clone(),
                    state,
                    window,
                    cx,
                )
            })
        });
        draw_menu(&mut cx, menu);

        let set_view = |cx: &mut VisualTestContext, tree_view: bool| {
            cx.update_global(|store: &mut SettingsStore, cx| {
                store.update_user_settings(cx, |settings| {
                    settings.code_git_panel.get_or_insert_default().tree_view = Some(tree_view);
                });
            });
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.run_until_parked();
        };
        set_view(&mut cx, true);
        cx.update_global(|store: &mut SettingsStore, cx| {
            store.update_user_settings(cx, |settings| {
                settings.code_git_panel.get_or_insert_default().sort_by =
                    Some(::settings::CodeGitPanelSortBy::Status);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        set_view(&mut cx, false);

        panel.update(&mut cx, |panel, cx| {
            panel
                .changes
                .update(cx, |changes, cx| changes.collapse_all(cx));
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();

        assert_eq!(
            cx.update(|window, cx| panel.read(cx).position(window, cx)),
            DockPosition::Left,
            "the panel should start in the configured default dock"
        );
        cx.update_global(|store: &mut SettingsStore, cx| {
            store.update_user_settings(cx, |settings| {
                settings.code_git_panel.get_or_insert_default().dock =
                    Some(::settings::DockPosition::Right);
            });
        });
        cx.run_until_parked();
        assert_eq!(
            cx.update(|window, cx| panel.read(cx).position(window, cx)),
            DockPosition::Right,
            "changing the dock setting should move the panel"
        );
        assert!(
            cx.update(|_, cx| {
                let right_dock = workspace.read(cx).right_dock().clone();
                right_dock.read(cx).panel::<ScmPanel>().is_some()
            }),
            "the panel should be in the right dock after the setting change"
        );

        assert!(
            cx.update(|window, cx| panel.read(cx).icon(window, cx))
                .is_some(),
            "the panel button should be visible by default"
        );
        cx.update_global(|store: &mut SettingsStore, cx| {
            store.update_user_settings(cx, |settings| {
                settings.code_git_panel.get_or_insert_default().button = Some(false);
            });
        });
        cx.run_until_parked();
        assert!(
            cx.update(|window, cx| panel.read(cx).icon(window, cx))
                .is_none(),
            "turning the button setting off should hide the panel button"
        );
    }

    struct PanelFixture {
        fs: Arc<FakeFs>,
        project: Entity<Project>,
        workspace: Entity<Workspace>,
        panel: Entity<ScmPanel>,
        repository_b: Entity<Repository>,
        cx: VisualTestContext,
    }

    impl PanelFixture {
        fn changes(&self) -> Entity<ChangesSection> {
            self.cx.read(|cx| self.panel.read(cx).changes.clone())
        }

        fn repository_id(&self, repository: &Entity<Repository>) -> RepositoryId {
            self.cx.read(|cx| repository.read(cx).id)
        }
    }

    async fn setup_two_repositories(cx: &mut TestAppContext) -> PanelFixture {
        setup_two_repositories_with_commit_language(cx, true).await
    }

    async fn setup_two_repositories_without_commit_language(
        cx: &mut TestAppContext,
    ) -> PanelFixture {
        setup_two_repositories_with_commit_language(cx, false).await
    }

    async fn setup_two_repositories_with_commit_language(
        cx: &mut TestAppContext,
        add_commit_language: bool,
    ) -> PanelFixture {
        init_test(cx);

        let fs = FakeFs::new(cx.background_executor.clone());
        fs.insert_tree(
            path!("/root"),
            json!({
                "a": { ".git": {}, "a.txt": "a base\n" },
                "b": { ".git": {}, "b.txt": "b base\n" },
            }),
        )
        .await;
        fs.set_status_for_repo(
            Path::new(path!("/root/a/.git")),
            &[("a.txt", StatusCode::Modified.worktree())],
        );
        fs.set_status_for_repo(
            Path::new(path!("/root/b/.git")),
            &[("b.txt", StatusCode::Modified.worktree())],
        );

        let project = Project::test(
            fs.clone(),
            [Path::new(path!("/root/a")), Path::new(path!("/root/b"))],
            cx,
        )
        .await;
        let repository_a = repository_for(&project, path!("/root/a"), cx);
        let repository_b = repository_for(&project, path!("/root/b"), cx);
        repository_a.update(cx, |repository, cx| repository.set_as_active_repository(cx));

        let window_handle =
            cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace = window_handle
            .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
            .expect("test workspace should exist");
        let mut cx = VisualTestContext::from_window(window_handle.into(), cx);
        cx.read(|cx| {
            project
                .read(cx)
                .worktrees(cx)
                .next()
                .expect("project should have a worktree")
                .read(cx)
                .as_local()
                .expect("worktree should be local")
                .scan_complete()
        })
        .await;
        cx.executor().run_until_parked();

        if add_commit_language {
            project.read_with(&cx, |project, _| {
                project.languages().add(Arc::new(language::Language::new(
                    language::LanguageConfig {
                        name: "Git Commit".into(),
                        ..Default::default()
                    },
                    None,
                )));
            });
        }

        let git_panel = workspace.update_in(&mut cx, GitPanel::new_test);
        workspace.update_in(&mut cx, |workspace, window, cx| {
            workspace.add_panel(git_panel, window, cx);
        });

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

        wait_for_status(&repository_a, "a.txt", &mut cx);
        wait_for_status(&repository_b, "b.txt", &mut cx);

        PanelFixture {
            fs,
            project,
            workspace,
            panel,
            repository_b,
            cx,
        }
    }

    fn repository_for(
        project: &Entity<Project>,
        directory: &str,
        cx: &mut TestAppContext,
    ) -> Entity<Repository> {
        project.read_with(cx, |project, cx| {
            project
                .git_store()
                .read(cx)
                .repositories()
                .values()
                .find(|repository| {
                    repository.read(cx).work_directory_abs_path.as_ref() == Path::new(directory)
                })
                .cloned()
                .expect("the project should contain the repository")
        })
    }

    fn wait_for_status(repository: &Entity<Repository>, path: &str, cx: &mut VisualTestContext) {
        for _ in 0..200 {
            let found = cx.read(|cx| {
                repository
                    .read(cx)
                    .cached_status()
                    .any(|entry| entry.repo_path.as_unix_str() == path)
            });
            if found {
                return;
            }
            cx.executor().advance_clock(Duration::from_millis(10));
            cx.run_until_parked();
        }
        panic!("the repository should report a status for {path}");
    }

    fn head_contents(fs: &FakeFs, dot_git: &Path) -> HashMap<RepoPath, Vec<u8>> {
        fs.with_git_state(dot_git, false, |state| state.head_contents.clone())
            .expect("the fake repository should exist")
    }

    fn index_contents(fs: &FakeFs, dot_git: &Path) -> HashMap<RepoPath, Vec<u8>> {
        fs.with_git_state(dot_git, false, |state| state.index_contents.clone())
            .expect("the fake repository should exist")
    }

    fn commit_count(fs: &FakeFs, dot_git: &Path) -> usize {
        fs.with_git_state(dot_git, false, |state| state.commit_history.len())
            .expect("the fake repository should exist")
    }

    fn worktree_contents(fs: &FakeFs, path: &str) -> Vec<u8> {
        fs.read_file_sync(path).expect("the test file should exist")
    }

    async fn set_commit_message(
        fixture: &mut PanelFixture,
        repository: &Entity<Repository>,
        message: &str,
    ) {
        let project = fixture.project.clone();
        let buffer = repository
            .update(&mut fixture.cx, |repository, cx| {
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
        buffer.update(&mut fixture.cx, |buffer, cx| {
            buffer.set_text(message.to_owned(), cx);
        });
    }

    fn commit_in_repository(fixture: &mut PanelFixture, id: RepositoryId, kind: CommitKind) {
        let changes = fixture.changes();
        changes.update_in(&mut fixture.cx, |changes, window, cx| {
            changes.commit(id, kind, window, cx);
        });
    }

    fn commit_message(fixture: &PanelFixture, repository: &Entity<Repository>) -> Option<String> {
        fixture.cx.read(|cx| {
            repository
                .read(cx)
                .commit_message_buffer()
                .map(|buffer| buffer.read(cx).text())
        })
    }

    fn has_notice(fixture: &PanelFixture) -> bool {
        let workspace = fixture.cx.read(|cx| {
            fixture
                .panel
                .read(cx)
                .workspace
                .upgrade()
                .expect("the workspace should exist")
        });
        workspace.read_with(&fixture.cx, |workspace, _| {
            workspace.has_notification(&NotificationId::unique::<ScmPanelNotice>())
        })
    }

    fn active_repository(fixture: &PanelFixture) -> Entity<Repository> {
        fixture.project.read_with(&fixture.cx, |project, cx| {
            project
                .active_repository(cx)
                .expect("the test project should have an active repository")
        })
    }

    fn is_expanded(fixture: &PanelFixture, id: RepositoryId) -> bool {
        fixture.changes().read_with(&fixture.cx, |changes, _| {
            changes.expanded_repositories.contains(&id)
        })
    }

    fn has_commit_editor(fixture: &PanelFixture, id: RepositoryId) -> bool {
        fixture.changes().read_with(&fixture.cx, |changes, _| {
            changes.commit_editors.contains_key(&id)
        })
    }

    fn editor_message_buffer(fixture: &PanelFixture, id: RepositoryId) -> Option<EntityId> {
        fixture.changes().read_with(&fixture.cx, |changes, cx| {
            changes.commit_editors.get(&id).and_then(|editor| {
                editor
                    .read(cx)
                    .buffer()
                    .read(cx)
                    .as_singleton()
                    .map(|buffer| buffer.entity_id())
            })
        })
    }

    fn repository_message_buffer(
        fixture: &PanelFixture,
        repository: &Entity<Repository>,
    ) -> Option<EntityId> {
        fixture.cx.read(|cx| {
            repository
                .read(cx)
                .commit_message_buffer()
                .map(|buffer| buffer.entity_id())
        })
    }

    fn discard_in_repository(
        fixture: &mut PanelFixture,
        repository: Entity<Repository>,
        path: &str,
        group: ChangeGroup,
    ) {
        let changes = fixture.changes();
        changes.update_in(&mut fixture.cx, |changes, window, cx| {
            changes.discard(repository, repo_path(path), group, window, cx);
        });
    }

    fn discard_all_in_repository(
        fixture: &mut PanelFixture,
        repository: Entity<Repository>,
        group: ChangeGroup,
    ) {
        let changes = fixture.changes();
        changes.update_in(&mut fixture.cx, |changes, window, cx| {
            changes.discard_all(repository, group, window, cx);
        });
    }

    fn discard_all_changes_in_repository(
        fixture: &mut PanelFixture,
        repository: Entity<Repository>,
    ) {
        let changes = fixture.changes();
        let id = fixture.repository_id(&repository);
        changes.update_in(&mut fixture.cx, |changes, window, cx| {
            changes.discard_all_changes(id, window, cx);
        });
    }

    fn rescan(fixture: &mut PanelFixture) {
        fixture
            .cx
            .update(|_, cx| GitStore::rescan_after_global_config_write(cx));
        fixture.cx.run_until_parked();
    }

    fn wait_for_branch(
        repository: &Entity<Repository>,
        ref_name: &str,
        cx: &mut VisualTestContext,
    ) {
        for _ in 0..200 {
            let found = cx.read(|cx| {
                repository
                    .read(cx)
                    .branch
                    .as_ref()
                    .is_some_and(|branch| branch.ref_name.as_str() == ref_name)
            });
            if found {
                return;
            }
            cx.executor().advance_clock(Duration::from_millis(10));
            cx.run_until_parked();
        }
        panic!("the repository should report branch {ref_name}");
    }

    fn wait_for_head(repository: &Entity<Repository>, sha: &str, cx: &mut VisualTestContext) {
        for _ in 0..200 {
            let found = cx.read(|cx| {
                repository
                    .read(cx)
                    .head_commit
                    .as_ref()
                    .is_some_and(|commit| commit.sha.as_str() == sha)
            });
            if found {
                return;
            }
            cx.executor().advance_clock(Duration::from_millis(10));
            cx.run_until_parked();
        }
        panic!("the repository should report head commit {sha}");
    }

    fn stash_all_in_repository(fixture: &mut PanelFixture, id: RepositoryId) {
        let changes = fixture.changes();
        changes.update_in(&mut fixture.cx, |changes, window, cx| {
            changes.stash_all_changes(id, window, cx);
        });
    }

    fn stash_in_repository(fixture: &mut PanelFixture, id: RepositoryId, include_untracked: bool) {
        let changes = fixture.changes();
        changes.update_in(&mut fixture.cx, |changes, window, cx| {
            changes.stash_changes(id, include_untracked, window, cx);
        });
    }

    fn stash_staged_in_repository(fixture: &mut PanelFixture, id: RepositoryId) {
        let changes = fixture.changes();
        changes.update_in(&mut fixture.cx, |changes, window, cx| {
            changes.stash_staged_changes(id, window, cx);
        });
    }

    fn apply_latest_stash_in_repository(fixture: &mut PanelFixture, id: RepositoryId) {
        let changes = fixture.changes();
        changes.update_in(&mut fixture.cx, |changes, window, cx| {
            changes.apply_latest_stash(id, window, cx);
        });
    }

    fn pop_latest_stash_in_repository(fixture: &mut PanelFixture, id: RepositoryId) {
        let changes = fixture.changes();
        changes.update_in(&mut fixture.cx, |changes, window, cx| {
            changes.pop_latest_stash(id, window, cx);
        });
    }

    fn choose_stash_in_repository(
        fixture: &mut PanelFixture,
        id: RepositoryId,
        action: StashAction,
    ) {
        let changes = fixture.changes();
        changes.update_in(&mut fixture.cx, |changes, window, cx| {
            changes.choose_stash(id, action, window, cx);
        });
    }

    fn drop_all_stashes_in_repository(fixture: &mut PanelFixture, id: RepositoryId) {
        let changes = fixture.changes();
        changes.update_in(&mut fixture.cx, |changes, window, cx| {
            changes.drop_all_stashes(id, window, cx);
        });
    }

    /// Puts a single stash entry in the fake repository and rescans so that the
    /// repository reports it through `cached_stash`.
    fn seed_stash(fixture: &mut PanelFixture, repository: &Entity<Repository>, message: &str) {
        let dot_git = fixture
            .cx
            .read(|cx| repository.read(cx).work_directory_abs_path.join(".git"));
        let oid = Oid::from_bytes(&[7; 20]).expect("the stash oid should be valid");
        fixture
            .fs
            .with_git_state(&dot_git, true, |state| {
                state.stash_entries = GitStash {
                    entries: vec![StashEntry {
                        index: 0,
                        oid,
                        message: message.to_string(),
                        branch: Some("main".to_string()),
                        timestamp: 1,
                    }]
                    .into(),
                };
            })
            .expect("the fake repository should exist");
        fixture
            .cx
            .update(|_, cx| GitStore::rescan_after_global_config_write(cx));
        wait_for_stash(repository, 1, &mut fixture.cx);
    }

    fn wait_for_stash(repository: &Entity<Repository>, count: usize, cx: &mut VisualTestContext) {
        for _ in 0..200 {
            let found = cx.read(|cx| repository.read(cx).cached_stash().entries.len() == count);
            if found {
                return;
            }
            cx.executor().advance_clock(Duration::from_millis(10));
            cx.run_until_parked();
        }
        panic!("the repository should report {count} stashes");
    }

    fn stash_count(fixture: &PanelFixture, dot_git: &Path) -> usize {
        fixture
            .fs
            .with_git_state(dot_git, false, |state| state.stash_entries.entries.len())
            .expect("the fake repository should exist")
    }

    /// Advances the test clock over the panels' debounced refreshes until the
    /// spawned commit work has run.
    fn settle(fixture: &mut PanelFixture) {
        for _ in 0..40 {
            fixture
                .cx
                .executor()
                .advance_clock(Duration::from_millis(50));
            fixture.cx.run_until_parked();
        }
    }

    #[gpui::test]
    async fn test_commit_with_nothing_staged_commits_only_that_repository(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        fixture
            .fs
            .insert_file(path!("/root/b/b-new.txt"), b"b new\n".to_vec())
            .await;
        fixture.fs.set_status_for_repo(
            Path::new(path!("/root/b/.git")),
            &[
                ("b.txt", StatusCode::Modified.worktree()),
                ("b-new.txt", FileStatus::Untracked),
            ],
        );
        wait_for_status(&fixture.repository_b, "b-new.txt", &mut fixture.cx);

        let a_dot_git = Path::new(path!("/root/a/.git"));
        let b_dot_git = Path::new(path!("/root/b/.git"));
        let a_head_before = head_contents(&fixture.fs, a_dot_git);
        let a_index_before = index_contents(&fixture.fs, a_dot_git);

        let repository_b = fixture.repository_b.clone();
        let b_id = fixture.repository_id(&repository_b);
        set_commit_message(&mut fixture, &repository_b, "Commit B only").await;
        commit_in_repository(&mut fixture, b_id, CommitKind::COMMIT);
        let (question, _) = fixture
            .cx
            .pending_prompt()
            .expect("committing with nothing staged should ask first");
        assert_eq!(
            question, "There are no staged changes. Stage all 2 files and commit them?",
            "the question should say how many files would be staged"
        );
        fixture.cx.simulate_prompt_answer("Stage All and Commit");
        settle(&mut fixture);

        assert_eq!(
            commit_count(&fixture.fs, b_dot_git),
            1,
            "B should get one commit"
        );
        assert_eq!(
            commit_count(&fixture.fs, a_dot_git),
            0,
            "A should not be committed"
        );
        assert_eq!(
            head_contents(&fixture.fs, a_dot_git),
            a_head_before,
            "A's head should not change"
        );
        assert_eq!(
            index_contents(&fixture.fs, a_dot_git),
            a_index_before,
            "A's index should not change"
        );

        let b_head = head_contents(&fixture.fs, b_dot_git);
        assert_eq!(
            b_head.get(&repo_path("b.txt")).map(Vec::as_slice),
            Some(&b"b base\n"[..]),
            "B's modified file should be committed"
        );
        assert_eq!(
            b_head.get(&repo_path("b-new.txt")).map(Vec::as_slice),
            Some(&b"b new\n"[..]),
            "B's untracked file should be committed"
        );
        assert_eq!(
            index_contents(&fixture.fs, b_dot_git),
            b_head,
            "all of B's changes should be committed"
        );
        assert_eq!(
            fixture.project.read_with(&fixture.cx, |project, cx| {
                project
                    .active_repository(cx)
                    .map(|repository| repository.read(cx).id)
            }),
            Some(b_id),
            "committing B should make B the active repository"
        );
        assert_eq!(
            commit_message(&fixture, &repository_b).as_deref(),
            Some(""),
            "the commit message should be cleared after committing"
        );
    }

    #[gpui::test]
    async fn test_commit_cancel_stage_all_changes_nothing(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let b_dot_git = Path::new(path!("/root/b/.git"));
        let b_index_before = index_contents(&fixture.fs, b_dot_git);
        let b_worktree_before = worktree_contents(&fixture.fs, path!("/root/b/b.txt"));

        let repository_b = fixture.repository_b.clone();
        let b_id = fixture.repository_id(&repository_b);
        set_commit_message(&mut fixture, &repository_b, "Do not commit").await;
        commit_in_repository(&mut fixture, b_id, CommitKind::COMMIT);
        assert!(
            fixture.cx.has_pending_prompt(),
            "committing with nothing staged should ask first"
        );
        fixture.cx.simulate_prompt_answer("Cancel");
        settle(&mut fixture);

        assert_eq!(commit_count(&fixture.fs, b_dot_git), 0);
        assert_eq!(
            index_contents(&fixture.fs, b_dot_git),
            b_index_before,
            "cancelling should not stage anything"
        );
        assert_eq!(
            worktree_contents(&fixture.fs, path!("/root/b/b.txt")),
            b_worktree_before
        );
    }

    #[gpui::test]
    async fn test_commit_commits_only_staged_files(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        fixture
            .fs
            .insert_file(path!("/root/b/staged.txt"), b"staged base\n".to_vec())
            .await;
        fixture
            .fs
            .insert_file(path!("/root/b/unstaged.txt"), b"unstaged base\n".to_vec())
            .await;
        fixture.fs.set_status_for_repo(
            Path::new(path!("/root/b/.git")),
            &[
                ("staged.txt", StatusCode::Modified.index()),
                ("unstaged.txt", StatusCode::Modified.worktree()),
            ],
        );
        wait_for_status(&fixture.repository_b, "staged.txt", &mut fixture.cx);
        wait_for_status(&fixture.repository_b, "unstaged.txt", &mut fixture.cx);

        let b_dot_git = Path::new(path!("/root/b/.git"));
        let head_before = head_contents(&fixture.fs, b_dot_git);
        let index_before = index_contents(&fixture.fs, b_dot_git);
        let unstaged_before = head_before
            .get(&repo_path("unstaged.txt"))
            .cloned()
            .expect("the unstaged file should be in B's head");

        let repository_b = fixture.repository_b.clone();
        let b_id = fixture.repository_id(&repository_b);
        set_commit_message(&mut fixture, &repository_b, "Commit staged only").await;
        commit_in_repository(&mut fixture, b_id, CommitKind::COMMIT);
        settle(&mut fixture);

        assert_eq!(
            commit_count(&fixture.fs, b_dot_git),
            1,
            "the staged change should be committed"
        );
        let head_after = head_contents(&fixture.fs, b_dot_git);
        assert_eq!(
            head_after.get(&repo_path("staged.txt")).map(Vec::as_slice),
            Some(&b"staged base\n"[..]),
            "the staged file should be committed"
        );
        assert_eq!(
            head_after.get(&repo_path("unstaged.txt")),
            Some(&unstaged_before),
            "the unstaged file should stay out of the commit"
        );
        assert_eq!(
            index_contents(&fixture.fs, b_dot_git),
            index_before,
            "committing should not touch the index"
        );
    }

    #[gpui::test]
    async fn test_commit_with_empty_message_commits_nothing(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let a_dot_git = Path::new(path!("/root/a/.git"));
        let b_dot_git = Path::new(path!("/root/b/.git"));
        let a_head_before = head_contents(&fixture.fs, a_dot_git);
        let b_head_before = head_contents(&fixture.fs, b_dot_git);

        let repository_b = fixture.repository_b.clone();
        let b_id = fixture.repository_id(&repository_b);
        set_commit_message(&mut fixture, &repository_b, "").await;
        commit_in_repository(&mut fixture, b_id, CommitKind::COMMIT);
        settle(&mut fixture);

        assert!(
            !fixture.cx.has_pending_prompt(),
            "an empty message should not ask anything"
        );
        assert_eq!(commit_count(&fixture.fs, b_dot_git), 0);
        assert_eq!(commit_count(&fixture.fs, a_dot_git), 0);
        assert_eq!(head_contents(&fixture.fs, b_dot_git), b_head_before);
        assert_eq!(head_contents(&fixture.fs, a_dot_git), a_head_before);
    }

    #[gpui::test]
    async fn test_commit_amend_asks_with_the_commit_and_clears_the_message(
        cx: &mut TestAppContext,
    ) {
        let mut fixture = setup_two_repositories(cx).await;
        let b_dot_git = Path::new(path!("/root/b/.git"));
        let b_head_before = head_contents(&fixture.fs, b_dot_git);
        let b_index_before = index_contents(&fixture.fs, b_dot_git);

        let repository_b = fixture.repository_b.clone();
        let b_id = fixture.repository_id(&repository_b);
        set_commit_message(&mut fixture, &repository_b, "Amended message").await;
        commit_in_repository(&mut fixture, b_id, CommitKind::COMMIT_AMEND);
        settle(&mut fixture);

        let (title, detail) = fixture
            .cx
            .pending_prompt()
            .expect("amending should ask first");
        assert!(
            title.contains("Amend the last commit in \"b\""),
            "the question should say which repository is amended: {title}"
        );
        assert!(
            detail.contains("initial commit"),
            "the question should show the commit subject: {detail}"
        );
        fixture.cx.simulate_prompt_answer("Amend Commit");
        settle(&mut fixture);

        assert_eq!(
            commit_count(&fixture.fs, b_dot_git),
            1,
            "the message-only amend should commit"
        );
        assert_eq!(
            index_contents(&fixture.fs, b_dot_git),
            b_index_before,
            "amending with nothing staged should not stage files"
        );
        assert_eq!(
            head_contents(&fixture.fs, b_dot_git),
            b_head_before,
            "amending only the message should keep the files"
        );
        assert_eq!(
            commit_message(&fixture, &repository_b).as_deref(),
            Some(""),
            "the message box should be cleared after amending"
        );
    }

    #[gpui::test]
    async fn test_commit_amend_aborts_when_head_moved(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let b_dot_git = Path::new(path!("/root/b/.git"));

        let repository_b = fixture.repository_b.clone();
        let b_id = fixture.repository_id(&repository_b);
        set_commit_message(&mut fixture, &repository_b, "Keep this message").await;
        commit_in_repository(&mut fixture, b_id, CommitKind::COMMIT_AMEND);
        settle(&mut fixture);
        assert!(
            fixture.cx.has_pending_prompt(),
            "amending should ask before touching the commit"
        );

        fixture
            .fs
            .with_git_state(b_dot_git, true, |state| {
                state.refs.insert("HEAD".into(), "moved-head".into());
            })
            .expect("the fake repository should exist");
        rescan(&mut fixture);
        wait_for_head(&repository_b, "moved-head", &mut fixture.cx);

        fixture.cx.simulate_prompt_answer("Amend Commit");
        settle(&mut fixture);

        assert_eq!(
            commit_count(&fixture.fs, b_dot_git),
            0,
            "a moved HEAD should cancel the amend"
        );
        assert_eq!(
            commit_message(&fixture, &repository_b).as_deref(),
            Some("Keep this message"),
            "the message should stay when the amend is cancelled"
        );
    }

    #[gpui::test]
    async fn test_commit_ignores_a_second_click_while_running(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let b_dot_git = Path::new(path!("/root/b/.git"));

        let repository_b = fixture.repository_b.clone();
        let b_id = fixture.repository_id(&repository_b);
        set_commit_message(&mut fixture, &repository_b, "Only once").await;
        commit_in_repository(&mut fixture, b_id, CommitKind::COMMIT);
        commit_in_repository(&mut fixture, b_id, CommitKind::COMMIT);
        assert!(
            fixture.cx.has_pending_prompt(),
            "the first click should ask before staging everything"
        );
        fixture.cx.simulate_prompt_answer("Cancel");
        settle(&mut fixture);

        assert!(
            !fixture.cx.has_pending_prompt(),
            "a second click should not queue another question"
        );
        assert_eq!(commit_count(&fixture.fs, b_dot_git), 0);
    }

    #[gpui::test]
    async fn test_commit_clears_the_committed_repository_message(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let repository_a = active_repository(&fixture);
        let repository_b = fixture.repository_b.clone();
        let a_dot_git = Path::new(path!("/root/a/.git"));

        set_commit_message(&mut fixture, &repository_a, "A message").await;
        set_commit_message(&mut fixture, &repository_b, "B draft").await;
        repository_b.update(&mut fixture.cx, |repository, cx| {
            repository.set_as_active_repository(cx)
        });
        let stage = repository_a.update(&mut fixture.cx, |repository, cx| {
            repository.stage_entries(vec![repo_path("a.txt")], cx)
        });
        stage.await.expect("staging A should succeed");
        settle(&mut fixture);

        let a_id = fixture.repository_id(&repository_a);
        commit_in_repository(&mut fixture, a_id, CommitKind::COMMIT);
        settle(&mut fixture);

        assert_eq!(commit_count(&fixture.fs, a_dot_git), 1);
        assert_eq!(
            commit_message(&fixture, &repository_a).as_deref(),
            Some(""),
            "the committed repository's message should be cleared"
        );
        assert_eq!(
            commit_message(&fixture, &repository_b).as_deref(),
            Some("B draft"),
            "the other repository's message should survive"
        );
    }

    #[gpui::test]
    async fn test_commit_editor_follows_the_repository_message_buffer(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let repository_b = fixture.repository_b.clone();
        let b_id = fixture.repository_id(&repository_b);
        let project = fixture.project.clone();
        let changes = fixture.changes();

        // Two requests see no message buffer and each creates one; the panel's
        // editor keeps the first, the repository the last.
        changes.update_in(&mut fixture.cx, |changes, window, cx| {
            changes.ensure_commit_editor(b_id, window, cx);
            repository_b
                .update(cx, |repository, cx| {
                    let project = project.read(cx);
                    repository.open_commit_buffer(
                        Some(project.languages().clone()),
                        project.buffer_store().clone(),
                        cx,
                    )
                })
                .detach();
        });
        settle(&mut fixture);

        assert!(
            editor_message_buffer(&fixture, b_id).is_some(),
            "the panel should have built an editor"
        );
        assert_ne!(
            editor_message_buffer(&fixture, b_id),
            repository_message_buffer(&fixture, &repository_b),
            "the two requests should have created different buffers"
        );

        repository_b.update(&mut fixture.cx, |_, cx| {
            cx.emit(RepositoryEvent::StatusesChanged)
        });
        settle(&mut fixture);

        assert_eq!(
            editor_message_buffer(&fixture, b_id),
            repository_message_buffer(&fixture, &repository_b),
            "the editor should follow the buffer Commit reads"
        );
    }

    #[gpui::test]
    async fn test_commit_staged_with_nothing_staged_says_so(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let repository_b = fixture.repository_b.clone();
        let b_id = fixture.repository_id(&repository_b);
        let b_dot_git = Path::new(path!("/root/b/.git"));

        set_commit_message(&mut fixture, &repository_b, "Nothing staged").await;
        commit_in_repository(&mut fixture, b_id, CommitKind::STAGED);

        assert!(
            has_notice(&fixture),
            "the panel should say that there is nothing staged"
        );
        assert_eq!(commit_count(&fixture.fs, b_dot_git), 0);
    }

    #[gpui::test]
    async fn test_commit_opens_a_repository_without_a_message_box(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let repository_b = fixture.repository_b.clone();
        let b_id = fixture.repository_id(&repository_b);

        set_commit_message(&mut fixture, &repository_b, "").await;
        assert!(!is_expanded(&fixture, b_id), "B should start collapsed");
        commit_in_repository(&mut fixture, b_id, CommitKind::COMMIT);

        assert!(
            is_expanded(&fixture, b_id),
            "committing should open the repository block"
        );
        settle(&mut fixture);
        assert!(
            has_commit_editor(&fixture, b_id),
            "the panel should build B's message box"
        );
    }

    #[gpui::test]
    async fn test_stage_all_leaves_conflicted_files_out(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let b_dot_git = Path::new(path!("/root/b/.git"));
        seed_conflict(&mut fixture, b_dot_git, "conflicted.txt").await;

        let repository_b = fixture.repository_b.clone();
        let b_id = fixture.repository_id(&repository_b);
        let changes = fixture.changes();
        changes.update_in(&mut fixture.cx, |changes, _, cx| {
            changes.set_all_staged_for(b_id, true, cx);
        });
        settle(&mut fixture);

        let index = index_contents(&fixture.fs, b_dot_git);
        assert_eq!(
            index.get(&repo_path("b.txt")).map(Vec::as_slice),
            Some(&b"b base\n"[..]),
            "unconflicted files should still be staged"
        );
        assert!(
            !index.contains_key(&repo_path("conflicted.txt")),
            "staging everything should leave the conflict unresolved"
        );
        assert!(
            fixture.cx.read(|cx| {
                repository_b.read(cx).cached_status().any(|entry| {
                    entry.repo_path == repo_path("conflicted.txt") && entry.status.is_conflicted()
                })
            }),
            "the conflicted file should stay conflicted"
        );
    }

    #[gpui::test]
    async fn test_staging_a_conflicted_file_asks_first(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let b_dot_git = Path::new(path!("/root/b/.git"));
        seed_conflict(&mut fixture, b_dot_git, "conflicted.txt").await;

        let repository_b = fixture.repository_b.clone();
        let changes = fixture.changes();
        changes.update_in(&mut fixture.cx, |_changes, window, cx| {
            stage_file_or_ask(
                cx.weak_entity(),
                repository_b.clone(),
                repo_path("conflicted.txt"),
                true,
                window,
                cx,
            );
        });
        assert!(
            fixture.cx.has_pending_prompt(),
            "staging a conflicted file should ask first"
        );
        fixture.cx.simulate_prompt_answer("Cancel");
        fixture.cx.run_until_parked();
        assert!(
            !index_contents(&fixture.fs, b_dot_git).contains_key(&repo_path("conflicted.txt")),
            "cancelling should not stage the conflicted file"
        );

        changes.update_in(&mut fixture.cx, |_changes, window, cx| {
            stage_file_or_ask(
                cx.weak_entity(),
                repository_b.clone(),
                repo_path("conflicted.txt"),
                true,
                window,
                cx,
            );
        });
        fixture.cx.simulate_prompt_answer("Stage Changes");
        settle(&mut fixture);
        assert_eq!(
            index_contents(&fixture.fs, b_dot_git)
                .get(&repo_path("conflicted.txt"))
                .map(Vec::as_slice),
            Some(&b"worktree\n"[..]),
            "confirming should stage the conflicted file"
        );
    }

    async fn seed_conflict(fixture: &mut PanelFixture, dot_git: &Path, path: &str) {
        let worktree_path = dot_git
            .parent()
            .expect("the git directory should have a worktree")
            .join(path);
        fixture
            .fs
            .insert_file(worktree_path, b"worktree\n".to_vec())
            .await;
        fixture
            .fs
            .with_git_state(dot_git, true, |state| {
                state
                    .head_contents
                    .insert(repo_path(path), b"head\n".to_vec());
                state.index_contents.remove(&repo_path(path));
                state.unmerged_paths.insert(
                    repo_path(path),
                    UnmergedStatus {
                        first_head: UnmergedStatusCode::Updated,
                        second_head: UnmergedStatusCode::Updated,
                    },
                );
            })
            .expect("the fake repository should exist");
        rescan(fixture);
        wait_for_status(&fixture.repository_b, path, &mut fixture.cx);
    }

    #[gpui::test]
    async fn test_discard_file_cancel_changes_nothing(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let a_dot_git = Path::new(path!("/root/a/.git"));
        let b_dot_git = Path::new(path!("/root/b/.git"));
        let a_head_before = head_contents(&fixture.fs, a_dot_git);
        let b_head_before = head_contents(&fixture.fs, b_dot_git);
        let b_index_before = index_contents(&fixture.fs, b_dot_git);
        let b_worktree_before = worktree_contents(&fixture.fs, path!("/root/b/b.txt"));

        let repository_b = fixture.repository_b.clone();
        discard_in_repository(&mut fixture, repository_b, "b.txt", ChangeGroup::Changes);
        assert!(
            fixture.cx.has_pending_prompt(),
            "discarding a file should ask first"
        );
        fixture.cx.simulate_prompt_answer("Cancel");
        fixture.cx.run_until_parked();

        assert_eq!(
            worktree_contents(&fixture.fs, path!("/root/b/b.txt")),
            b_worktree_before,
            "cancelling should leave B's file alone"
        );
        assert_eq!(head_contents(&fixture.fs, b_dot_git), b_head_before);
        assert_eq!(index_contents(&fixture.fs, b_dot_git), b_index_before);
        assert_eq!(head_contents(&fixture.fs, a_dot_git), a_head_before);
        assert_eq!(commit_count(&fixture.fs, b_dot_git), 0);
    }

    #[gpui::test]
    async fn test_discard_all_restores_only_that_repository(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let a_dot_git = Path::new(path!("/root/a/.git"));
        let b_dot_git = Path::new(path!("/root/b/.git"));
        let a_head_before = head_contents(&fixture.fs, a_dot_git);
        let a_index_before = index_contents(&fixture.fs, a_dot_git);
        let a_worktree_before = worktree_contents(&fixture.fs, path!("/root/a/a.txt"));
        let b_head_before = head_contents(&fixture.fs, b_dot_git);
        let b_index_before = index_contents(&fixture.fs, b_dot_git);
        let b_indexed_contents = b_index_before
            .get(&repo_path("b.txt"))
            .cloned()
            .expect("B's index should hold b.txt");

        let repository_b = fixture.repository_b.clone();
        discard_all_in_repository(&mut fixture, repository_b, ChangeGroup::Changes);
        assert!(
            fixture.cx.has_pending_prompt(),
            "discarding all should ask first"
        );
        fixture.cx.simulate_prompt_answer("Discard");
        fixture.cx.run_until_parked();

        assert_eq!(
            worktree_contents(&fixture.fs, path!("/root/b/b.txt")),
            b_indexed_contents,
            "B's file should be restored from the index"
        );
        assert_eq!(
            head_contents(&fixture.fs, b_dot_git),
            b_head_before,
            "discarding should not move B's head"
        );
        assert_eq!(
            index_contents(&fixture.fs, b_dot_git),
            b_index_before,
            "discarding should not change B's index"
        );
        assert_eq!(
            worktree_contents(&fixture.fs, path!("/root/a/a.txt")),
            a_worktree_before,
            "A's worktree should not change"
        );
        assert_eq!(
            head_contents(&fixture.fs, a_dot_git),
            a_head_before,
            "A's head should not change"
        );
        assert_eq!(
            index_contents(&fixture.fs, a_dot_git),
            a_index_before,
            "A's index should not change"
        );
        assert_eq!(commit_count(&fixture.fs, b_dot_git), 0);
    }

    #[gpui::test]
    async fn test_discard_untracked_file_trashes_it(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let untracked = path!("/root/b/new.txt");
        fixture
            .fs
            .insert_file(untracked, b"new file\n".to_vec())
            .await;
        fixture.fs.set_status_for_repo(
            Path::new(path!("/root/b/.git")),
            &[("new.txt", FileStatus::Untracked)],
        );
        wait_for_status(&fixture.repository_b, "new.txt", &mut fixture.cx);
        let b_dot_git = Path::new(path!("/root/b/.git"));
        let b_head_before = head_contents(&fixture.fs, b_dot_git);
        let b_index_before = index_contents(&fixture.fs, b_dot_git);

        let repository_b = fixture.repository_b.clone();
        discard_in_repository(&mut fixture, repository_b, "new.txt", ChangeGroup::Changes);
        assert!(
            fixture.cx.has_pending_prompt(),
            "trashing an untracked file should ask first"
        );
        fixture.cx.simulate_prompt_answer("Trash");
        fixture.cx.run_until_parked();

        assert!(
            !fixture.fs.is_file(Path::new(untracked)).await,
            "the untracked file should leave the worktree"
        );
        assert!(
            fixture
                .fs
                .trashed_paths()
                .iter()
                .any(|path| path == Path::new(untracked)),
            "the untracked file should be in the trash, not deleted"
        );
        assert_eq!(head_contents(&fixture.fs, b_dot_git), b_head_before);
        assert_eq!(index_contents(&fixture.fs, b_dot_git), b_index_before);
    }

    #[gpui::test]
    async fn test_stash_all_cancel_changes_nothing(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let a_dot_git = Path::new(path!("/root/a/.git"));
        let b_dot_git = Path::new(path!("/root/b/.git"));
        let a_head_before = head_contents(&fixture.fs, a_dot_git);
        let a_index_before = index_contents(&fixture.fs, a_dot_git);
        let b_head_before = head_contents(&fixture.fs, b_dot_git);
        let b_index_before = index_contents(&fixture.fs, b_dot_git);
        let b_worktree_before = worktree_contents(&fixture.fs, path!("/root/b/b.txt"));

        let repository_b = fixture.repository_b.clone();
        let b_id = fixture.repository_id(&repository_b);
        stash_all_in_repository(&mut fixture, b_id);
        assert!(
            fixture.cx.has_pending_prompt(),
            "stashing all should ask first"
        );
        fixture.cx.simulate_prompt_answer("Cancel");
        fixture.cx.run_until_parked();

        let stash_count = fixture
            .fs
            .with_git_state(b_dot_git, false, |state| state.stash_entries.entries.len())
            .expect("the fake repository should exist");
        assert_eq!(stash_count, 0, "cancelling should not stash anything");
        assert_eq!(
            worktree_contents(&fixture.fs, path!("/root/b/b.txt")),
            b_worktree_before,
            "cancelling should leave B's file alone"
        );
        assert_eq!(head_contents(&fixture.fs, b_dot_git), b_head_before);
        assert_eq!(index_contents(&fixture.fs, b_dot_git), b_index_before);
        assert_eq!(head_contents(&fixture.fs, a_dot_git), a_head_before);
        assert_eq!(index_contents(&fixture.fs, a_dot_git), a_index_before);
    }

    #[gpui::test]
    async fn test_stash_cancel_changes_nothing(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let a_dot_git = Path::new(path!("/root/a/.git"));
        let b_dot_git = Path::new(path!("/root/b/.git"));
        let a_head_before = head_contents(&fixture.fs, a_dot_git);
        let a_index_before = index_contents(&fixture.fs, a_dot_git);
        let b_head_before = head_contents(&fixture.fs, b_dot_git);
        let b_index_before = index_contents(&fixture.fs, b_dot_git);
        let b_worktree_before = worktree_contents(&fixture.fs, path!("/root/b/b.txt"));

        let repository_b = fixture.repository_b.clone();
        let b_id = fixture.repository_id(&repository_b);
        stash_in_repository(&mut fixture, b_id, false);
        assert!(fixture.cx.has_pending_prompt(), "stashing should ask first");
        fixture.cx.simulate_prompt_answer("Cancel");
        fixture.cx.run_until_parked();

        assert_eq!(
            stash_count(&fixture, b_dot_git),
            0,
            "cancelling should not stash anything"
        );
        assert_eq!(
            worktree_contents(&fixture.fs, path!("/root/b/b.txt")),
            b_worktree_before,
            "cancelling should leave B's file alone"
        );
        assert_eq!(head_contents(&fixture.fs, b_dot_git), b_head_before);
        assert_eq!(index_contents(&fixture.fs, b_dot_git), b_index_before);
        assert_eq!(head_contents(&fixture.fs, a_dot_git), a_head_before);
        assert_eq!(index_contents(&fixture.fs, a_dot_git), a_index_before);
    }

    #[gpui::test]
    async fn test_stash_include_untracked_cancel_changes_nothing(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let b_dot_git = Path::new(path!("/root/b/.git"));
        let b_head_before = head_contents(&fixture.fs, b_dot_git);
        let b_index_before = index_contents(&fixture.fs, b_dot_git);
        let b_worktree_before = worktree_contents(&fixture.fs, path!("/root/b/b.txt"));

        let repository_b = fixture.repository_b.clone();
        let b_id = fixture.repository_id(&repository_b);
        stash_in_repository(&mut fixture, b_id, true);
        assert!(
            fixture.cx.has_pending_prompt(),
            "stashing including untracked files should ask first"
        );
        fixture.cx.simulate_prompt_answer("Cancel");
        fixture.cx.run_until_parked();

        assert_eq!(
            stash_count(&fixture, b_dot_git),
            0,
            "cancelling should not stash anything"
        );
        assert_eq!(
            worktree_contents(&fixture.fs, path!("/root/b/b.txt")),
            b_worktree_before,
            "cancelling should leave B's file alone"
        );
        assert_eq!(head_contents(&fixture.fs, b_dot_git), b_head_before);
        assert_eq!(index_contents(&fixture.fs, b_dot_git), b_index_before);
    }

    #[gpui::test]
    async fn test_stash_staged_cancel_changes_nothing(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let b_dot_git = Path::new(path!("/root/b/.git"));
        let b_head_before = head_contents(&fixture.fs, b_dot_git);
        let b_index_before = index_contents(&fixture.fs, b_dot_git);
        let b_worktree_before = worktree_contents(&fixture.fs, path!("/root/b/b.txt"));

        let repository_b = fixture.repository_b.clone();
        let b_id = fixture.repository_id(&repository_b);
        stash_staged_in_repository(&mut fixture, b_id);
        assert!(
            fixture.cx.has_pending_prompt(),
            "stashing staged changes should ask first"
        );
        fixture.cx.simulate_prompt_answer("Cancel");
        fixture.cx.run_until_parked();

        assert_eq!(
            stash_count(&fixture, b_dot_git),
            0,
            "cancelling should not stash anything"
        );
        assert_eq!(
            worktree_contents(&fixture.fs, path!("/root/b/b.txt")),
            b_worktree_before,
            "cancelling should leave B's file alone"
        );
        assert_eq!(head_contents(&fixture.fs, b_dot_git), b_head_before);
        assert_eq!(index_contents(&fixture.fs, b_dot_git), b_index_before);
    }

    #[gpui::test]
    async fn test_apply_latest_stash_cancel_changes_nothing(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let b_dot_git = Path::new(path!("/root/b/.git"));
        let repository_b = fixture.repository_b.clone();
        seed_stash(&mut fixture, &repository_b, "latest work");
        let b_head_before = head_contents(&fixture.fs, b_dot_git);
        let b_index_before = index_contents(&fixture.fs, b_dot_git);
        let b_worktree_before = worktree_contents(&fixture.fs, path!("/root/b/b.txt"));

        let b_id = fixture.repository_id(&repository_b);
        apply_latest_stash_in_repository(&mut fixture, b_id);
        assert!(
            fixture.cx.has_pending_prompt(),
            "applying the latest stash should ask first"
        );
        fixture.cx.simulate_prompt_answer("Cancel");
        fixture.cx.run_until_parked();

        assert_eq!(
            stash_count(&fixture, b_dot_git),
            1,
            "cancelling should keep the stash"
        );
        assert_eq!(
            worktree_contents(&fixture.fs, path!("/root/b/b.txt")),
            b_worktree_before,
            "cancelling should leave B's file alone"
        );
        assert_eq!(head_contents(&fixture.fs, b_dot_git), b_head_before);
        assert_eq!(index_contents(&fixture.fs, b_dot_git), b_index_before);
    }

    #[gpui::test]
    async fn test_pop_latest_stash_cancel_changes_nothing(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let b_dot_git = Path::new(path!("/root/b/.git"));
        let repository_b = fixture.repository_b.clone();
        seed_stash(&mut fixture, &repository_b, "latest work");
        let b_head_before = head_contents(&fixture.fs, b_dot_git);
        let b_index_before = index_contents(&fixture.fs, b_dot_git);
        let b_worktree_before = worktree_contents(&fixture.fs, path!("/root/b/b.txt"));

        let b_id = fixture.repository_id(&repository_b);
        pop_latest_stash_in_repository(&mut fixture, b_id);
        assert!(
            fixture.cx.has_pending_prompt(),
            "popping the latest stash should ask first"
        );
        fixture.cx.simulate_prompt_answer("Cancel");
        fixture.cx.run_until_parked();

        assert_eq!(
            stash_count(&fixture, b_dot_git),
            1,
            "cancelling should keep the stash"
        );
        assert_eq!(
            worktree_contents(&fixture.fs, path!("/root/b/b.txt")),
            b_worktree_before,
            "cancelling should leave B's file alone"
        );
        assert_eq!(head_contents(&fixture.fs, b_dot_git), b_head_before);
        assert_eq!(index_contents(&fixture.fs, b_dot_git), b_index_before);
    }

    #[gpui::test]
    async fn test_choose_stash_apply_cancel_changes_nothing(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let b_dot_git = Path::new(path!("/root/b/.git"));
        let repository_b = fixture.repository_b.clone();
        seed_stash(&mut fixture, &repository_b, "latest work");
        let b_head_before = head_contents(&fixture.fs, b_dot_git);
        let b_index_before = index_contents(&fixture.fs, b_dot_git);
        let b_worktree_before = worktree_contents(&fixture.fs, path!("/root/b/b.txt"));

        let b_id = fixture.repository_id(&repository_b);
        choose_stash_in_repository(&mut fixture, b_id, StashAction::Apply);
        fixture.cx.run_until_parked();
        assert!(
            fixture.cx.has_pending_prompt(),
            "applying a chosen stash should ask first"
        );
        fixture.cx.simulate_prompt_answer("Cancel");
        fixture.cx.run_until_parked();

        assert_eq!(
            stash_count(&fixture, b_dot_git),
            1,
            "cancelling should keep the stash"
        );
        assert_eq!(
            worktree_contents(&fixture.fs, path!("/root/b/b.txt")),
            b_worktree_before,
            "cancelling should leave B's file alone"
        );
        assert_eq!(head_contents(&fixture.fs, b_dot_git), b_head_before);
        assert_eq!(index_contents(&fixture.fs, b_dot_git), b_index_before);
    }

    #[gpui::test]
    async fn test_choose_stash_pop_cancel_changes_nothing(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let b_dot_git = Path::new(path!("/root/b/.git"));
        let repository_b = fixture.repository_b.clone();
        seed_stash(&mut fixture, &repository_b, "latest work");
        let b_head_before = head_contents(&fixture.fs, b_dot_git);
        let b_index_before = index_contents(&fixture.fs, b_dot_git);
        let b_worktree_before = worktree_contents(&fixture.fs, path!("/root/b/b.txt"));

        let b_id = fixture.repository_id(&repository_b);
        choose_stash_in_repository(&mut fixture, b_id, StashAction::Pop);
        fixture.cx.run_until_parked();
        assert!(
            fixture.cx.has_pending_prompt(),
            "popping a chosen stash should ask first"
        );
        fixture.cx.simulate_prompt_answer("Cancel");
        fixture.cx.run_until_parked();

        assert_eq!(
            stash_count(&fixture, b_dot_git),
            1,
            "cancelling should keep the stash"
        );
        assert_eq!(
            worktree_contents(&fixture.fs, path!("/root/b/b.txt")),
            b_worktree_before,
            "cancelling should leave B's file alone"
        );
        assert_eq!(head_contents(&fixture.fs, b_dot_git), b_head_before);
        assert_eq!(index_contents(&fixture.fs, b_dot_git), b_index_before);
    }

    /// The stash list is read from git again after the answer; if that read
    /// cannot happen, the cached index must not be used.
    #[gpui::test]
    async fn test_apply_latest_stash_aborts_when_stash_cannot_be_confirmed(
        cx: &mut TestAppContext,
    ) {
        let mut fixture = setup_two_repositories(cx).await;
        let b_dot_git = Path::new(path!("/root/b/.git"));
        let repository_b = fixture.repository_b.clone();
        seed_stash(&mut fixture, &repository_b, "latest work");
        let b_head_before = head_contents(&fixture.fs, b_dot_git);
        let b_index_before = index_contents(&fixture.fs, b_dot_git);
        let b_worktree_before = worktree_contents(&fixture.fs, path!("/root/b/b.txt"));

        let b_id = fixture.repository_id(&repository_b);
        apply_latest_stash_in_repository(&mut fixture, b_id);
        assert!(
            fixture.cx.has_pending_prompt(),
            "applying the latest stash should ask first"
        );
        fixture.cx.simulate_prompt_answer("Apply Stash");
        settle(&mut fixture);

        assert_eq!(
            stash_count(&fixture, b_dot_git),
            1,
            "the stash should stay when it cannot be confirmed"
        );
        assert_eq!(
            worktree_contents(&fixture.fs, path!("/root/b/b.txt")),
            b_worktree_before,
            "nothing should be applied"
        );
        assert_eq!(head_contents(&fixture.fs, b_dot_git), b_head_before);
        assert_eq!(index_contents(&fixture.fs, b_dot_git), b_index_before);
    }

    #[gpui::test]
    async fn test_pop_latest_stash_aborts_when_stash_cannot_be_confirmed(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let b_dot_git = Path::new(path!("/root/b/.git"));
        let repository_b = fixture.repository_b.clone();
        seed_stash(&mut fixture, &repository_b, "latest work");
        let b_head_before = head_contents(&fixture.fs, b_dot_git);
        let b_index_before = index_contents(&fixture.fs, b_dot_git);
        let b_worktree_before = worktree_contents(&fixture.fs, path!("/root/b/b.txt"));

        let b_id = fixture.repository_id(&repository_b);
        pop_latest_stash_in_repository(&mut fixture, b_id);
        assert!(
            fixture.cx.has_pending_prompt(),
            "popping the latest stash should ask first"
        );
        fixture.cx.simulate_prompt_answer("Pop Stash");
        settle(&mut fixture);

        assert_eq!(
            stash_count(&fixture, b_dot_git),
            1,
            "the stash should stay when it cannot be confirmed"
        );
        assert_eq!(
            worktree_contents(&fixture.fs, path!("/root/b/b.txt")),
            b_worktree_before,
            "nothing should be popped"
        );
        assert_eq!(head_contents(&fixture.fs, b_dot_git), b_head_before);
        assert_eq!(index_contents(&fixture.fs, b_dot_git), b_index_before);
    }

    #[gpui::test]
    async fn test_choose_stash_aborts_when_stash_cannot_be_confirmed(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let b_dot_git = Path::new(path!("/root/b/.git"));
        let repository_b = fixture.repository_b.clone();
        seed_stash(&mut fixture, &repository_b, "latest work");
        let b_head_before = head_contents(&fixture.fs, b_dot_git);
        let b_index_before = index_contents(&fixture.fs, b_dot_git);
        let b_worktree_before = worktree_contents(&fixture.fs, path!("/root/b/b.txt"));

        let b_id = fixture.repository_id(&repository_b);
        choose_stash_in_repository(&mut fixture, b_id, StashAction::Apply);
        fixture.cx.run_until_parked();
        assert!(
            fixture.cx.has_pending_prompt(),
            "applying a chosen stash should ask first"
        );
        fixture.cx.simulate_prompt_answer("Apply Stash");
        settle(&mut fixture);

        assert_eq!(
            stash_count(&fixture, b_dot_git),
            1,
            "the stash should stay when it cannot be confirmed"
        );
        assert_eq!(
            worktree_contents(&fixture.fs, path!("/root/b/b.txt")),
            b_worktree_before,
            "nothing should be applied"
        );
        assert_eq!(head_contents(&fixture.fs, b_dot_git), b_head_before);
        assert_eq!(index_contents(&fixture.fs, b_dot_git), b_index_before);
    }

    #[gpui::test]
    async fn test_drop_all_stashes_cancel_changes_nothing(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let b_dot_git = Path::new(path!("/root/b/.git"));
        let repository_b = fixture.repository_b.clone();
        seed_stash(&mut fixture, &repository_b, "latest work");

        let b_id = fixture.repository_id(&repository_b);
        drop_all_stashes_in_repository(&mut fixture, b_id);
        assert!(
            fixture.cx.has_pending_prompt(),
            "dropping all stashes should ask first"
        );
        fixture.cx.simulate_prompt_answer("Cancel");
        fixture.cx.run_until_parked();

        assert_eq!(
            stash_count(&fixture, b_dot_git),
            1,
            "cancelling should keep the stashes"
        );
    }

    #[gpui::test]
    async fn test_drop_all_stashes_aborts_when_stashes_cannot_be_confirmed(
        cx: &mut TestAppContext,
    ) {
        let mut fixture = setup_two_repositories(cx).await;
        let b_dot_git = Path::new(path!("/root/b/.git"));
        let repository_b = fixture.repository_b.clone();
        seed_stash(&mut fixture, &repository_b, "latest work");

        let b_id = fixture.repository_id(&repository_b);
        drop_all_stashes_in_repository(&mut fixture, b_id);
        assert!(
            fixture.cx.has_pending_prompt(),
            "dropping all stashes should ask first"
        );
        fixture.cx.simulate_prompt_answer("Drop All Stashes");
        settle(&mut fixture);

        assert_eq!(
            stash_count(&fixture, b_dot_git),
            1,
            "the stashes should stay when they cannot be confirmed"
        );
    }

    /// Undo Last Commit compares the branch and HEAD with those at the
    /// question after the answer; this is that comparison.
    #[gpui::test]
    async fn test_head_check_detects_changes_while_asking(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let b_dot_git = Path::new(path!("/root/b/.git"));
        let repository_b = fixture.repository_b.clone();
        fixture.fs.set_branch_name(b_dot_git, Some("main"));
        rescan(&mut fixture);
        wait_for_branch(&repository_b, "refs/heads/main", &mut fixture.cx);

        let branch_check = fixture
            .cx
            .read(|cx| HeadCheck::capture(repository_b.read(cx)));
        assert!(
            fixture
                .cx
                .read(|cx| branch_check.is_unchanged(repository_b.read(cx))),
            "an unchanged repository should pass the check"
        );

        fixture.fs.set_branch_name(b_dot_git, Some("other"));
        rescan(&mut fixture);
        wait_for_branch(&repository_b, "refs/heads/other", &mut fixture.cx);
        assert!(
            !fixture
                .cx
                .read(|cx| branch_check.is_unchanged(repository_b.read(cx))),
            "a branch change while asking should fail the check"
        );

        let head_check = fixture
            .cx
            .read(|cx| HeadCheck::capture(repository_b.read(cx)));
        assert!(
            fixture
                .cx
                .read(|cx| head_check.is_unchanged(repository_b.read(cx))),
            "an unchanged repository should pass the check"
        );

        fixture
            .fs
            .with_git_state(b_dot_git, true, |state| {
                state.refs.insert("HEAD".into(), "def".into());
            })
            .expect("the fake repository should exist");
        rescan(&mut fixture);
        wait_for_head(&repository_b, "def", &mut fixture.cx);
        assert!(
            !fixture
                .cx
                .read(|cx| head_check.is_unchanged(repository_b.read(cx))),
            "a HEAD change while asking should fail the check"
        );
    }

    #[gpui::test]
    async fn test_undo_last_commit_runs_update_ref_after_the_answer(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let b_dot_git = Path::new(path!("/root/b/.git"));
        let repository_b = fixture.repository_b.clone();

        let head_oid = Oid::from_bytes(&[3; 20]).expect("the head oid should be valid");
        let parent_oid = Oid::from_bytes(&[4; 20]).expect("the parent oid should be valid");
        fixture
            .fs
            .with_git_state(b_dot_git, true, |state| {
                state.current_branch_name = Some("main".into());
                state.branches.insert("main".into());
                state.refs.insert("HEAD".into(), head_oid.to_string());
                state
                    .refs
                    .insert("refs/heads/main".into(), head_oid.to_string());
            })
            .expect("the fake repository should exist");
        fixture.fs.set_commit_data(
            b_dot_git,
            [(
                CommitData {
                    sha: head_oid,
                    parents: [parent_oid].into_iter().collect(),
                    author_name: "Author".into(),
                    author_email: "author@example.com".into(),
                    commit_timestamp: 0,
                    subject: "Subject".into(),
                    message: "Message".into(),
                },
                false,
            )],
        );
        rescan(&mut fixture);
        wait_for_branch(&repository_b, "refs/heads/main", &mut fixture.cx);
        wait_for_head(&repository_b, &head_oid.to_string(), &mut fixture.cx);

        let b_id = fixture.repository_id(&repository_b);
        let changes = fixture.changes();
        changes.update_in(&mut fixture.cx, |changes, window, cx| {
            changes.undo_last_commit(b_id, window, cx);
        });
        wait_for_pending_prompt(&mut fixture);
        fixture.cx.simulate_prompt_answer("Undo Commit");
        settle(&mut fixture);

        let jobs = queued_job_descriptions(&repository_b, &mut fixture.cx);
        assert!(
            jobs.iter().any(|description| description == "undo commit"),
            "the undo should run as an atomic update-ref command"
        );
        assert!(
            !jobs.iter().any(|description| description == "reset"),
            "a local repository should not undo with a queued soft reset"
        );
    }

    #[gpui::test]
    async fn test_discard_aborts_when_file_changed_while_asking(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let b_dot_git = Path::new(path!("/root/b/.git"));
        let b_index_before = index_contents(&fixture.fs, b_dot_git);

        let repository_b = fixture.repository_b.clone();
        discard_in_repository(&mut fixture, repository_b, "b.txt", ChangeGroup::Changes);
        assert!(
            fixture.cx.has_pending_prompt(),
            "discarding a file should ask first"
        );
        fixture.cx.run_until_parked();

        fixture
            .fs
            .insert_file(path!("/root/b/b.txt"), b"changed while asking\n".to_vec())
            .await;
        fixture.cx.run_until_parked();

        fixture.cx.simulate_prompt_answer("Discard");
        settle(&mut fixture);

        assert_eq!(
            worktree_contents(&fixture.fs, path!("/root/b/b.txt")),
            b"changed while asking\n".to_vec(),
            "the file changed while the question was open, so nothing should be discarded"
        );
        assert_eq!(
            index_contents(&fixture.fs, b_dot_git),
            b_index_before,
            "the index should not change"
        );
    }

    #[gpui::test]
    async fn test_discard_aborts_when_branch_changed_while_asking(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let b_dot_git = Path::new(path!("/root/b/.git"));
        let b_worktree_before = worktree_contents(&fixture.fs, path!("/root/b/b.txt"));

        let repository_b = fixture.repository_b.clone();
        discard_in_repository(
            &mut fixture,
            repository_b.clone(),
            "b.txt",
            ChangeGroup::Changes,
        );
        assert!(
            fixture.cx.has_pending_prompt(),
            "discarding a file should ask first"
        );
        fixture.cx.run_until_parked();

        fixture.fs.set_branch_name(b_dot_git, Some("other"));
        rescan(&mut fixture);
        wait_for_branch(&repository_b, "refs/heads/other", &mut fixture.cx);

        fixture.cx.simulate_prompt_answer("Discard");
        settle(&mut fixture);

        assert_eq!(
            worktree_contents(&fixture.fs, path!("/root/b/b.txt")),
            b_worktree_before,
            "the branch changed while the question was open, so nothing should be discarded"
        );
    }

    #[gpui::test]
    async fn test_discard_aborts_when_head_changed_while_asking(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let b_dot_git = Path::new(path!("/root/b/.git"));
        let b_worktree_before = worktree_contents(&fixture.fs, path!("/root/b/b.txt"));

        let repository_b = fixture.repository_b.clone();
        discard_in_repository(
            &mut fixture,
            repository_b.clone(),
            "b.txt",
            ChangeGroup::Changes,
        );
        assert!(
            fixture.cx.has_pending_prompt(),
            "discarding a file should ask first"
        );
        fixture.cx.run_until_parked();

        fixture
            .fs
            .with_git_state(b_dot_git, true, |state| {
                state.refs.insert("HEAD".into(), "def".into());
            })
            .expect("the fake repository should exist");
        rescan(&mut fixture);
        wait_for_head(&repository_b, "def", &mut fixture.cx);

        fixture.cx.simulate_prompt_answer("Discard");
        settle(&mut fixture);

        assert_eq!(
            worktree_contents(&fixture.fs, path!("/root/b/b.txt")),
            b_worktree_before,
            "HEAD changed while the question was open, so nothing should be discarded"
        );
    }

    #[gpui::test]
    async fn test_discard_all_changes_keeps_staged_content(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        fixture
            .fs
            .insert_file(path!("/root/b/staged.txt"), b"staged base\n".to_vec())
            .await;
        fixture
            .fs
            .insert_file(path!("/root/b/unstaged.txt"), b"unstaged base\n".to_vec())
            .await;
        fixture.fs.set_status_for_repo(
            Path::new(path!("/root/b/.git")),
            &[
                (
                    "b.txt",
                    FileStatus::Tracked(TrackedStatus {
                        index_status: StatusCode::Modified,
                        worktree_status: StatusCode::Modified,
                    }),
                ),
                ("staged.txt", FileStatus::index(StatusCode::Modified)),
                ("unstaged.txt", FileStatus::worktree(StatusCode::Modified)),
            ],
        );
        wait_for_status(&fixture.repository_b, "b.txt", &mut fixture.cx);
        wait_for_status(&fixture.repository_b, "staged.txt", &mut fixture.cx);
        wait_for_status(&fixture.repository_b, "unstaged.txt", &mut fixture.cx);

        let b_dot_git = Path::new(path!("/root/b/.git"));
        let b_index_before = index_contents(&fixture.fs, b_dot_git);
        let b_indexed_contents = b_index_before
            .get(&repo_path("b.txt"))
            .cloned()
            .expect("B's index should hold b.txt");
        let staged_worktree_before = worktree_contents(&fixture.fs, path!("/root/b/staged.txt"));

        let repository_b = fixture.repository_b.clone();
        discard_all_changes_in_repository(&mut fixture, repository_b);
        assert!(
            fixture.cx.has_pending_prompt(),
            "discarding all changes should ask first"
        );
        fixture.cx.simulate_prompt_answer("Discard All");
        settle(&mut fixture);

        assert_eq!(
            worktree_contents(&fixture.fs, path!("/root/b/b.txt")),
            b_indexed_contents,
            "the unstaged part of a partially staged file should come back from the index"
        );
        assert_eq!(
            index_contents(&fixture.fs, b_dot_git),
            b_index_before,
            "discarding changes should leave the index alone"
        );
        assert_eq!(
            worktree_contents(&fixture.fs, path!("/root/b/staged.txt")),
            staged_worktree_before,
            "a fully staged file should be left alone"
        );
    }

    #[gpui::test]
    async fn test_discard_all_changes_restores_file_removed_from_index(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let removed = path!("/root/b/removed.txt");
        fixture
            .fs
            .insert_file(removed, b"worktree\n".to_vec())
            .await;
        let b_dot_git = Path::new(path!("/root/b/.git"));
        fixture
            .fs
            .with_git_state(b_dot_git, true, |state| {
                state
                    .head_contents
                    .insert(repo_path("removed.txt"), b"head\n".to_vec());
            })
            .expect("the fake repository should exist");
        rescan(&mut fixture);
        wait_for_status(&fixture.repository_b, "removed.txt", &mut fixture.cx);

        let repository_b = fixture.repository_b.clone();
        discard_all_changes_in_repository(&mut fixture, repository_b);
        assert!(
            fixture.cx.has_pending_prompt(),
            "discarding all changes should ask first"
        );
        fixture.cx.simulate_prompt_answer("Discard All");
        settle(&mut fixture);

        assert_eq!(
            worktree_contents(&fixture.fs, removed),
            b"head\n".to_vec(),
            "a file removed from the index should be restored from HEAD"
        );
        assert_eq!(
            index_contents(&fixture.fs, b_dot_git)
                .get(&repo_path("removed.txt"))
                .map(Vec::as_slice),
            Some(&b"head\n"[..]),
            "restoring the file should put it back in the index"
        );
        assert!(
            !fixture
                .fs
                .trashed_paths()
                .iter()
                .any(|path| path == Path::new(removed)),
            "the file should be restored, not trashed"
        );
    }

    #[gpui::test]
    async fn test_discard_all_restores_conflicts_before_trashing(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let conflicted = path!("/root/b/conflicted.txt");
        let untracked = path!("/root/b/untracked.txt");
        fixture
            .fs
            .insert_file(conflicted, b"worktree\n".to_vec())
            .await;
        fixture
            .fs
            .insert_file(untracked, b"untracked\n".to_vec())
            .await;
        let b_dot_git = Path::new(path!("/root/b/.git"));
        fixture
            .fs
            .with_git_state(b_dot_git, true, |state| {
                state
                    .head_contents
                    .insert(repo_path("conflicted.txt"), b"head\n".to_vec());
                state.index_contents.remove(&repo_path("conflicted.txt"));
                state.unmerged_paths.insert(
                    repo_path("conflicted.txt"),
                    UnmergedStatus {
                        first_head: UnmergedStatusCode::Updated,
                        second_head: UnmergedStatusCode::Updated,
                    },
                );
            })
            .expect("the fake repository should exist");
        rescan(&mut fixture);
        wait_for_status(&fixture.repository_b, "conflicted.txt", &mut fixture.cx);
        wait_for_status(&fixture.repository_b, "untracked.txt", &mut fixture.cx);

        let repository_b = fixture.repository_b.clone();
        discard_all_in_repository(&mut fixture, repository_b, ChangeGroup::Changes);
        assert!(
            fixture.cx.has_pending_prompt(),
            "discarding all should ask first"
        );
        fixture.cx.simulate_prompt_answer("Discard");
        settle(&mut fixture);

        assert_eq!(
            worktree_contents(&fixture.fs, conflicted),
            b"head\n".to_vec(),
            "the conflicted file should be restored before untracked files are trashed"
        );
        assert!(
            !fixture.fs.is_file(Path::new(untracked)).await,
            "the untracked file should be trashed after the restore"
        );
        assert!(
            fixture
                .fs
                .trashed_paths()
                .iter()
                .any(|path| path == Path::new(untracked)),
            "the untracked file should be in the trash"
        );
    }

    #[gpui::test]
    async fn test_discard_staged_group_does_nothing(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        fixture.fs.set_status_for_repo(
            Path::new(path!("/root/b/.git")),
            &[(
                "b.txt",
                FileStatus::Tracked(TrackedStatus {
                    index_status: StatusCode::Modified,
                    worktree_status: StatusCode::Modified,
                }),
            )],
        );
        wait_for_status(&fixture.repository_b, "b.txt", &mut fixture.cx);
        let b_dot_git = Path::new(path!("/root/b/.git"));
        let b_index_before = index_contents(&fixture.fs, b_dot_git);
        let b_worktree_before = worktree_contents(&fixture.fs, path!("/root/b/b.txt"));

        let repository_b = fixture.repository_b.clone();
        discard_in_repository(
            &mut fixture,
            repository_b.clone(),
            "b.txt",
            ChangeGroup::Staged,
        );
        assert!(
            !fixture.cx.has_pending_prompt(),
            "staged changes should only be unstaged, never discarded"
        );
        discard_all_in_repository(&mut fixture, repository_b, ChangeGroup::Staged);
        assert!(
            !fixture.cx.has_pending_prompt(),
            "staged changes should only be unstaged, never discarded"
        );

        assert_eq!(
            worktree_contents(&fixture.fs, path!("/root/b/b.txt")),
            b_worktree_before,
            "the working tree should not change"
        );
        assert_eq!(
            index_contents(&fixture.fs, b_dot_git),
            b_index_before,
            "the index should not change"
        );
    }

    #[gpui::test]
    async fn test_trash_path_refuses_folders_and_missing_files(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        fixture
            .fs
            .create_dir(Path::new(path!("/root/b/nested")))
            .await
            .expect("the nested directory should be created");
        fixture
            .fs
            .insert_file(path!("/root/b/nested/inside.txt"), b"inside\n".to_vec())
            .await;
        let workspace = fixture
            .cx
            .read(|cx| fixture.panel.read(cx).workspace.clone());
        let repository_b = fixture.repository_b.clone();
        let mut async_cx = fixture.cx.update(|window, cx| window.to_async(cx));

        let result = super::changes::trash_path(
            &workspace,
            &repository_b,
            &repo_path("nested"),
            &mut async_cx,
        )
        .await;
        assert!(
            result.is_err(),
            "a folder should never be moved to the trash"
        );
        assert!(
            fixture
                .fs
                .is_file(Path::new(path!("/root/b/nested/inside.txt")))
                .await,
            "the folder should stay in place"
        );

        let result = super::changes::trash_path(
            &workspace,
            &repository_b,
            &repo_path("missing.txt"),
            &mut async_cx,
        )
        .await;
        assert!(
            result.is_err(),
            "a missing file should be reported instead of counted as discarded"
        );
        assert!(
            fixture.fs.trashed_paths().is_empty(),
            "nothing should be moved to the trash"
        );
    }

    fn queued_job_descriptions(
        repository: &Entity<Repository>,
        cx: &mut VisualTestContext,
    ) -> Vec<String> {
        cx.read(|cx| {
            repository.read(cx).job_debug_queue().to_debug_value()["entries"]
                .as_array()
                .map(|entries| {
                    entries
                        .iter()
                        .filter_map(|entry| entry["description"].as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default()
        })
    }

    fn wait_for_pending_prompt(fixture: &mut PanelFixture) {
        for _ in 0..200 {
            if fixture.cx.has_pending_prompt() {
                return;
            }
            fixture
                .cx
                .executor()
                .advance_clock(Duration::from_millis(10));
            fixture.cx.run_until_parked();
        }
        panic!("the question should be shown");
    }

    fn branch_for_merge(fixture: &mut PanelFixture) -> (PathBuf, Entity<Repository>) {
        let b_dot_git = Path::new(path!("/root/b/.git")).to_path_buf();
        let repository_b = fixture.repository_b.clone();
        fixture.fs.insert_branches(&b_dot_git, &["main", "feature"]);
        fixture.fs.set_branch_name(&b_dot_git, Some("main"));
        rescan(fixture);
        wait_for_branch(&repository_b, "refs/heads/main", &mut fixture.cx);
        (b_dot_git, repository_b)
    }

    #[gpui::test]
    async fn test_merge_asks_before_running_with_one_other_branch(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let (_, repository_b) = branch_for_merge(&mut fixture);
        let b_id = fixture.repository_id(&repository_b);
        let changes = fixture.changes();

        changes.update_in(&mut fixture.cx, |changes, window, cx| {
            changes.merge_branch(b_id, window, cx);
        });
        wait_for_pending_prompt(&mut fixture);

        fixture.cx.simulate_prompt_answer("Cancel");
        fixture.cx.run_until_parked();
    }

    #[gpui::test]
    async fn test_merge_aborts_when_branch_changed_while_asking(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let (b_dot_git, repository_b) = branch_for_merge(&mut fixture);
        let b_id = fixture.repository_id(&repository_b);
        let changes = fixture.changes();

        changes.update_in(&mut fixture.cx, |changes, window, cx| {
            changes.merge_branch(b_id, window, cx);
        });
        wait_for_pending_prompt(&mut fixture);

        fixture.fs.insert_branches(&b_dot_git, &["other"]);
        fixture.fs.set_branch_name(&b_dot_git, Some("other"));
        rescan(&mut fixture);
        wait_for_branch(&repository_b, "refs/heads/other", &mut fixture.cx);

        fixture.cx.simulate_prompt_answer("Merge");
        settle(&mut fixture);

        assert!(
            !queued_job_descriptions(&repository_b, &mut fixture.cx)
                .iter()
                .any(|description| description == "merge"),
            "the branch changed while asking, so no merge should run"
        );
    }

    #[gpui::test]
    async fn test_merge_aborts_when_head_changed_while_asking(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let (b_dot_git, repository_b) = branch_for_merge(&mut fixture);
        let b_id = fixture.repository_id(&repository_b);
        let changes = fixture.changes();

        changes.update_in(&mut fixture.cx, |changes, window, cx| {
            changes.merge_branch(b_id, window, cx);
        });
        wait_for_pending_prompt(&mut fixture);

        fixture
            .fs
            .with_git_state(&b_dot_git, true, |state| {
                state.refs.insert("HEAD".into(), "def".into());
            })
            .expect("the fake repository should exist");
        rescan(&mut fixture);
        wait_for_head(&repository_b, "def", &mut fixture.cx);

        fixture.cx.simulate_prompt_answer("Merge");
        settle(&mut fixture);

        assert!(
            !queued_job_descriptions(&repository_b, &mut fixture.cx)
                .iter()
                .any(|description| description == "merge"),
            "HEAD changed while asking, so no merge should run"
        );
    }

    #[gpui::test]
    async fn test_rebase_aborts_when_head_changed_while_asking(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let (b_dot_git, repository_b) = branch_for_merge(&mut fixture);
        let b_id = fixture.repository_id(&repository_b);
        let changes = fixture.changes();

        changes.update_in(&mut fixture.cx, |changes, window, cx| {
            changes.rebase_branch(b_id, window, cx);
        });
        wait_for_pending_prompt(&mut fixture);

        fixture
            .fs
            .with_git_state(&b_dot_git, true, |state| {
                state.refs.insert("HEAD".into(), "def".into());
            })
            .expect("the fake repository should exist");
        rescan(&mut fixture);
        wait_for_head(&repository_b, "def", &mut fixture.cx);

        fixture.cx.simulate_prompt_answer("Rebase");
        settle(&mut fixture);

        assert!(
            !queued_job_descriptions(&repository_b, &mut fixture.cx)
                .iter()
                .any(|description| description == "rebase"),
            "HEAD changed while asking, so no rebase should run"
        );
    }

    #[gpui::test]
    async fn test_merge_is_queued_as_a_repository_job(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let (_, repository_b) = branch_for_merge(&mut fixture);
        let b_id = fixture.repository_id(&repository_b);
        let changes = fixture.changes();

        changes.update_in(&mut fixture.cx, |changes, window, cx| {
            changes.merge_branch(b_id, window, cx);
        });
        wait_for_pending_prompt(&mut fixture);

        fixture.cx.simulate_prompt_answer("Merge");
        settle(&mut fixture);

        assert!(
            queued_job_descriptions(&repository_b, &mut fixture.cx)
                .iter()
                .any(|description| description == "merge"),
            "the merge should run as a queued repository job"
        );
    }

    #[gpui::test]
    async fn test_create_tag_uses_head_after_the_name_is_entered(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let b_dot_git = Path::new(path!("/root/b/.git"));
        let repository_b = fixture.repository_b.clone();
        fixture.fs.insert_branches(b_dot_git, &["main"]);
        fixture.fs.set_branch_name(b_dot_git, Some("main"));
        rescan(&mut fixture);
        wait_for_branch(&repository_b, "refs/heads/main", &mut fixture.cx);
        wait_for_head(&repository_b, "abc", &mut fixture.cx);

        let b_id = fixture.repository_id(&repository_b);
        let changes = fixture.changes();
        changes.update_in(&mut fixture.cx, |changes, window, cx| {
            changes.create_tag(b_id, window, cx);
        });
        fixture.cx.run_until_parked();
        fixture.cx.update(|window, cx| window.draw(cx).clear(cx));
        fixture.cx.simulate_input("v1");
        fixture.cx.run_until_parked();

        fixture
            .fs
            .with_git_state(b_dot_git, true, |state| {
                state.refs.insert("HEAD".into(), "def".into());
            })
            .expect("the fake repository should exist");
        rescan(&mut fixture);
        wait_for_head(&repository_b, "def", &mut fixture.cx);

        fixture.cx.dispatch_action(menu::Confirm);
        settle(&mut fixture);

        let tag_commit = fixture
            .fs
            .with_git_state(b_dot_git, false, |state| {
                state.refs.get("refs/tags/v1").cloned()
            })
            .expect("the fake repository should exist");
        assert_eq!(
            tag_commit.as_deref(),
            Some("def"),
            "the tag should point at the HEAD that was checked out when the name was confirmed"
        );
    }

    #[gpui::test]
    async fn test_delete_worktree_refuses_when_it_cannot_be_checked(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let b_dot_git = Path::new(path!("/root/b/.git"));
        let worktree_path = Path::new(path!("/root/b-feature"));
        fixture
            .fs
            .add_linked_worktree_for_repo(
                b_dot_git,
                true,
                git::repository::Worktree {
                    path: worktree_path.to_path_buf(),
                    ref_name: Some("refs/heads/feature".into()),
                    sha: "abc".into(),
                    is_main: false,
                    is_bare: false,
                },
            )
            .await;
        fixture
            .fs
            .insert_file(path!("/root/b-feature/notes.txt"), b"notes\n".to_vec())
            .await;

        let repository_b = fixture.repository_b.clone();
        let b_id = fixture.repository_id(&repository_b);
        let changes = fixture.changes();
        changes.update_in(&mut fixture.cx, |changes, window, cx| {
            changes.delete_worktree(b_id, window, cx);
        });
        settle(&mut fixture);

        assert!(
            !fixture.cx.has_pending_prompt(),
            "a worktree that cannot be checked should not reach the question"
        );
        assert!(
            fixture
                .fs
                .is_file(Path::new(path!("/root/b-feature/notes.txt")))
                .await,
            "the worktree folder should stay in place"
        );
        assert!(
            fixture
                .fs
                .is_file(Path::new(path!("/root/b/.git/worktrees/feature/HEAD")))
                .await,
            "git's record of the worktree should stay in place"
        );
    }

    #[test]
    fn test_local_branch_ref_is_fully_qualified() {
        assert_eq!(
            super::branch::local_branch_ref("feature"),
            "refs/heads/feature",
            "merge, rebase and remote deletes must not resolve a tag instead"
        );
    }

    #[gpui::test]
    async fn test_remote_operation_reports_when_the_active_repository_changed(
        cx: &mut TestAppContext,
    ) {
        let mut fixture = setup_two_repositories(cx).await;
        let repository_a = active_repository(&fixture);
        let repository_b = fixture.repository_b.clone();

        fixture
            .panel
            .update_in(&mut fixture.cx, |panel, window, cx| {
                panel.run_remote_operation(repository_a, RemoteOperation::Fetch, window, cx);
                repository_b.update(cx, |repository, cx| repository.set_as_active_repository(cx));
            });
        fixture.cx.run_until_parked();

        assert!(
            has_notice(&fixture),
            "the panel should not silently skip the fetch"
        );
    }

    #[gpui::test]
    async fn test_pull_from_aborts_when_the_branch_changed_while_picking(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let b_dot_git = Path::new(path!("/root/b/.git"));
        let repository_b = fixture.repository_b.clone();
        fixture.fs.insert_branches(b_dot_git, &["main", "other"]);
        fixture.fs.set_branch_name(b_dot_git, Some("main"));
        fixture
            .fs
            .set_remote_for_repo(b_dot_git, "origin", "https://example.com/origin.git");
        fixture
            .fs
            .set_remote_for_repo(b_dot_git, "fork", "https://example.com/fork.git");
        rescan(&mut fixture);
        wait_for_branch(&repository_b, "refs/heads/main", &mut fixture.cx);

        let b_id = fixture.repository_id(&repository_b);
        fixture
            .changes()
            .update_in(&mut fixture.cx, |changes, window, cx| {
                changes.pull_from(b_id, window, cx);
            });
        fixture.cx.run_until_parked();

        let workspace = fixture.cx.read(|cx| {
            fixture
                .panel
                .read(cx)
                .workspace
                .upgrade()
                .expect("the workspace should exist")
        });
        assert!(
            workspace.read_with(&fixture.cx, |workspace, cx| {
                workspace
                    .active_modal::<crate::picker_prompt::PickerPrompt>(cx)
                    .is_some()
            }),
            "a remote picker should be open while the pull waits"
        );

        fixture.fs.set_branch_name(b_dot_git, Some("other"));
        rescan(&mut fixture);
        wait_for_branch(&repository_b, "refs/heads/other", &mut fixture.cx);

        fixture.cx.dispatch_action(menu::Confirm);
        settle(&mut fixture);

        assert!(
            !queued_job_descriptions(&repository_b, &mut fixture.cx)
                .iter()
                .any(|description| description.starts_with("git pull")),
            "the branch changed while picking, so no pull should run"
        );
    }

    #[gpui::test]
    async fn test_pull_from_without_a_branch_says_so(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let repository_b = fixture.repository_b.clone();
        assert!(
            fixture.cx.read(|cx| repository_b.read(cx).branch.is_none()),
            "the fixture should start without a checked-out branch"
        );

        let b_id = fixture.repository_id(&repository_b);
        fixture
            .changes()
            .update_in(&mut fixture.cx, |changes, window, cx| {
                changes.pull_from(b_id, window, cx);
            });
        fixture.cx.run_until_parked();

        assert!(
            has_notice(&fixture),
            "a pull without a branch should explain why it stopped"
        );
    }

    fn workspace_for(fixture: &PanelFixture) -> Entity<Workspace> {
        fixture.cx.read(|cx| {
            fixture
                .panel
                .read(cx)
                .workspace
                .upgrade()
                .expect("the workspace should exist")
        })
    }

    fn repository_for_fixture(fixture: &PanelFixture, directory: &str) -> Entity<Repository> {
        fixture.project.read_with(&fixture.cx, |project, cx| {
            project
                .git_store()
                .read(cx)
                .repositories()
                .values()
                .find(|repository| {
                    repository.read(cx).work_directory_abs_path.as_ref() == Path::new(directory)
                })
                .cloned()
                .expect("the project should contain the repository")
        })
    }

    fn open_scm_panel(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) {
        workspace.update_in(cx, |workspace, window, cx| {
            let dock = workspace.dock_at_position(DockPosition::Left);
            dock.update(cx, |dock, cx| dock.set_open(true, window, cx));
            if let Some(panel_index) = dock.read(cx).panel_index_for_type::<ScmPanel>() {
                dock.update(cx, |dock, cx| dock.activate_panel(panel_index, window, cx));
            }
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
    }

    struct ManyChangesFixture {
        panel: Entity<ScmPanel>,
        repositories: Vec<Entity<Repository>>,
        cx: VisualTestContext,
    }

    async fn setup_many_changed_files(cx: &mut TestAppContext) -> ManyChangesFixture {
        init_test(cx);

        let fs = FakeFs::new(cx.background_executor.clone());
        fs.insert_tree(
            path!("/root"),
            json!({
                "a": { ".git": {} },
                "b": { ".git": {}, "b.txt": "b base\n" },
                "c": { ".git": {}, "c.txt": "c base\n" },
                "d": { ".git": {}, "d.txt": "d base\n" },
            }),
        )
        .await;
        fs.with_git_state(Path::new(path!("/root/a/.git")), true, |state| {
            for index in 0..10_000 {
                let path = repo_path(&format!("file{index:05}.txt"));
                state.head_contents.insert(path.clone(), b"base\n".to_vec());
                state.index_contents.insert(path, b"base\n".to_vec());
            }
        })
        .expect("the fake repository should exist");
        fs.set_status_for_repo(
            Path::new(path!("/root/b/.git")),
            &[("b.txt", StatusCode::Modified.worktree())],
        );
        fs.set_status_for_repo(
            Path::new(path!("/root/c/.git")),
            &[("c.txt", StatusCode::Modified.worktree())],
        );
        fs.set_status_for_repo(
            Path::new(path!("/root/d/.git")),
            &[("d.txt", StatusCode::Modified.worktree())],
        );

        let directories = [
            path!("/root/a"),
            path!("/root/b"),
            path!("/root/c"),
            path!("/root/d"),
        ];
        let project = Project::test(
            fs.clone(),
            directories.iter().map(|path| Path::new(*path)),
            cx,
        )
        .await;
        let repositories = directories
            .iter()
            .map(|directory| repository_for(&project, directory, cx))
            .collect::<Vec<_>>();
        repositories[0].update(cx, |repository, cx| repository.set_as_active_repository(cx));

        let window_handle =
            cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace = window_handle
            .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
            .expect("test workspace should exist");
        let mut cx = VisualTestContext::from_window(window_handle.into(), cx);
        cx.read(|cx| {
            project
                .read(cx)
                .worktrees(cx)
                .next()
                .expect("project should have a worktree")
                .read(cx)
                .as_local()
                .expect("worktree should be local")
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

        let async_cx = cx.update(|window, cx| window.to_async(cx));
        let panel = ScmPanel::load(workspace.downgrade(), async_cx)
            .await
            .expect("the panel should load");
        cx.run_until_parked();
        workspace.update_in(&mut cx, |workspace, window, cx| {
            workspace.add_panel(panel.clone(), window, cx);
        });
        open_scm_panel(&workspace, &mut cx);

        for _ in 0..400 {
            let ready = cx.read(|cx| {
                repositories[0].read(cx).cached_status().count() >= 10_000
                    && repositories[1..]
                        .iter()
                        .all(|repository| repository.read(cx).cached_status().count() > 0)
            });
            if ready {
                break;
            }
            cx.executor().advance_clock(Duration::from_millis(10));
            cx.run_until_parked();
        }

        ManyChangesFixture {
            panel,
            repositories,
            cx,
        }
    }

    #[gpui::test]
    async fn test_event_rebuilds_only_its_repository_rows(cx: &mut TestAppContext) {
        let mut fixture = setup_many_changed_files(cx).await;
        let changes = fixture.cx.read(|cx| fixture.panel.read(cx).changes.clone());
        let ids = fixture.cx.read(|cx| {
            fixture
                .repositories
                .iter()
                .map(|repository| repository.read(cx).id)
                .collect::<Vec<_>>()
        });
        for _ in 0..200 {
            if fixture.cx.read(|cx| changes.read(cx).row_count_for_test()) == 10_007 {
                break;
            }
            fixture
                .cx
                .executor()
                .advance_clock(Duration::from_millis(10));
            fixture.cx.run_until_parked();
        }
        for _ in 0..4 {
            fixture
                .cx
                .executor()
                .advance_clock(Duration::from_millis(50));
            fixture.cx.run_until_parked();
        }
        let counts = |cx: &mut VisualTestContext| {
            cx.read(|cx| {
                ids.iter()
                    .map(|id| changes.read(cx).row_rebuild_count(*id))
                    .collect::<Vec<_>>()
            })
        };
        let before = counts(&mut fixture.cx);
        assert_eq!(
            fixture.cx.read(|cx| changes.read(cx).row_count_for_test()),
            10_007,
            "the expanded repository should contribute 10,000 file rows and the others one row each"
        );

        fixture.repositories[1].update(&mut fixture.cx, |_, cx| {
            cx.emit(RepositoryEvent::StatusesChanged)
        });
        fixture
            .cx
            .executor()
            .advance_clock(Duration::from_millis(100));
        fixture.cx.run_until_parked();

        let after = counts(&mut fixture.cx);
        assert_eq!(
            after[1],
            before[1] + 1,
            "the event should rebuild the repository it came from once"
        );
        for index in [0, 2, 3] {
            assert_eq!(
                after[index], before[index],
                "an event in one repository must not rebuild another repository's rows"
            );
        }
        assert_eq!(
            fixture.cx.read(|cx| changes.read(cx).row_count_for_test()),
            10_007
        );

        fixture.repositories[0].update(&mut fixture.cx, |_, cx| {
            cx.emit(RepositoryEvent::StatusesChanged)
        });
        fixture
            .cx
            .executor()
            .advance_clock(Duration::from_millis(100));
        fixture.cx.run_until_parked();

        let after_big = counts(&mut fixture.cx);
        assert_eq!(
            after_big[0],
            before[0] + 1,
            "the big repository's event should rebuild only it"
        );
        for index in 1..4 {
            assert_eq!(after_big[index], after[index]);
        }
    }

    #[gpui::test]
    async fn test_failed_commit_editor_load_waits_for_a_repository_event(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories_without_commit_language(cx).await;
        let workspace = workspace_for(&fixture);
        open_scm_panel(&workspace, &mut fixture.cx);
        let repository_a = repository_for_fixture(&fixture, path!("/root/a"));
        let a_id = fixture.repository_id(&repository_a);
        let changes = fixture.changes();
        fixture.cx.run_until_parked();

        let attempts = |cx: &mut VisualTestContext| {
            cx.read(|cx| changes.read(cx).commit_editor_load_count(a_id))
        };
        assert_eq!(
            attempts(&mut fixture.cx),
            1,
            "the first redraw should try to load the message box"
        );

        for _ in 0..3 {
            fixture.cx.update(|window, cx| window.draw(cx).clear(cx));
            fixture.cx.run_until_parked();
        }
        assert_eq!(
            attempts(&mut fixture.cx),
            1,
            "redrawing must not retry a failed message box load"
        );

        repository_a.update(&mut fixture.cx, |_, cx| {
            cx.emit(RepositoryEvent::StatusesChanged)
        });
        fixture.cx.run_until_parked();
        assert_eq!(
            attempts(&mut fixture.cx),
            2,
            "a repository event should retry the failed load once"
        );

        fixture.cx.update(|window, cx| window.draw(cx).clear(cx));
        fixture.cx.run_until_parked();
        assert_eq!(
            attempts(&mut fixture.cx),
            2,
            "the retry must not be repeated on redraw"
        );
    }

    #[gpui::test]
    async fn test_removed_repositories_are_pruned_from_the_filters(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let repository_b = fixture.repository_b.clone();
        let b_id = fixture.repository_id(&repository_b);
        let changes = fixture.changes();
        changes.update(&mut fixture.cx, |changes, cx| {
            changes.set_repository_visible(b_id, false, cx);
            changes.toggle_directory(b_id, ChangeGroup::Changes, repo_path("gone"), cx);
        });
        assert_eq!(
            fixture
                .cx
                .read(|cx| changes.read(cx).retained_filter_counts()),
            (1, 1)
        );

        let worktree_id = fixture
            .project
            .read_with(&fixture.cx, |project, cx| {
                project
                    .worktrees(cx)
                    .find(|worktree| {
                        worktree.read(cx).abs_path().as_ref() == Path::new(path!("/root/b"))
                    })
                    .map(|worktree| worktree.read(cx).id())
            })
            .expect("the project should contain the worktree");
        fixture.project.update(&mut fixture.cx, |project, cx| {
            project.remove_worktree(worktree_id, cx)
        });
        fixture.cx.run_until_parked();

        changes.update(&mut fixture.cx, |changes, cx| changes.rebuild_rows(cx));
        assert_eq!(
            fixture
                .cx
                .read(|cx| changes.read(cx).retained_filter_counts()),
            (0, 0),
            "the hidden and collapsed entries of a removed repository should be pruned"
        );
    }

    #[test]
    fn test_divider_drag_keeps_both_sections_above_the_minimum_height() {
        let bounds = Bounds::new(gpui::point(px(0.), px(0.)), gpui::size(px(400.), px(600.)));

        assert_eq!(
            changes_fraction_from_drag(px(20.), bounds),
            100. / 600.,
            "dragging above the minimum should stop at 100px for CHANGES"
        );
        assert_eq!(changes_fraction_from_drag(px(300.), bounds), 0.5);
        assert_eq!(
            changes_fraction_from_drag(px(590.), bounds),
            1.0 - 100. / 600.,
            "dragging below the minimum should stop at 100px for GRAPH"
        );

        let short = Bounds::new(gpui::point(px(0.), px(0.)), gpui::size(px(400.), px(150.)));
        assert_eq!(
            changes_fraction_from_drag(px(30.), short),
            0.5,
            "a panel shorter than two minimum sections has to split in half"
        );
    }

    fn saved_panel_state(
        workspace: &Entity<Workspace>,
        cx: &mut VisualTestContext,
    ) -> Option<SerializedScmPanel> {
        let (serialization_key, kvp) = cx.read(|cx| {
            (
                ScmPanel::serialization_key(workspace.read(cx)),
                KeyValueStore::global(cx),
            )
        });
        let serialization_key = serialization_key?;
        let panel = kvp
            .read_kvp(&serialization_key)
            .expect("the test database should be readable")?;
        Some(serde_json::from_str(&panel).expect("the saved layout should be valid JSON"))
    }

    #[gpui::test]
    async fn test_layout_state_is_saved_by_work_directory_and_restored(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        fixture.workspace.update(&mut fixture.cx, |workspace, _| {
            workspace.set_random_database_id();
        });
        let repository_a = repository_for_fixture(&fixture, path!("/root/a"));
        let repository_b = fixture.repository_b.clone();
        let a_id = fixture.repository_id(&repository_a);
        let b_id = fixture.repository_id(&repository_b);

        let changes = fixture.changes();
        changes.update(&mut fixture.cx, |changes, cx| {
            changes.toggle_repository(a_id, cx);
            changes.toggle_repository(b_id, cx);
            changes.toggle_directory(b_id, ChangeGroup::Changes, repo_path("src"), cx);
        });
        fixture.panel.update(&mut fixture.cx, |panel, cx| {
            panel.changes_collapsed = true;
            panel.graph_collapsed = true;
            panel.changes_fraction = 0.55;
            panel.serialize(cx);
        });
        fixture
            .cx
            .executor()
            .advance_clock(SERIALIZATION_THROTTLE_TIME);
        fixture.cx.run_until_parked();

        let saved = saved_panel_state(&fixture.workspace, &mut fixture.cx)
            .expect("the panel layout should be saved");
        assert!(saved.changes_collapsed);
        assert!(saved.graph_collapsed);
        assert_eq!(saved.changes_fraction, 0.55);
        assert_eq!(
            saved.expanded_repositories,
            HashSet::from([path!("/root/b").to_string()]),
            "expanded repositories should be saved by work directory path"
        );
        assert!(
            saved
                .collapsed_directories
                .contains(&SerializedCollapsedDirectory {
                    work_directory: path!("/root/b").to_string(),
                    group: ChangeGroup::Changes,
                    path: "src".to_string(),
                })
        );

        let async_cx = fixture.cx.update(|window, cx| window.to_async(cx));
        let restored = ScmPanel::load(fixture.workspace.downgrade(), async_cx)
            .await
            .expect("the saved layout should load");
        fixture.cx.run_until_parked();

        restored.read_with(&fixture.cx, |panel, cx| {
            assert!(panel.changes_collapsed);
            assert!(panel.graph_collapsed);
            assert_eq!(panel.changes_fraction, 0.55);
            let changes = panel.changes.read(cx);
            assert_eq!(changes.expanded_repositories, HashSet::from([b_id]));
            assert!(!changes.expanded_repositories.contains(&a_id));
            assert!(
                changes.collapsed_directories.contains(&(
                    b_id,
                    ChangeGroup::Changes,
                    repo_path("src"),
                )),
                "the collapsed folder should be restored"
            );
        });
    }

    #[gpui::test]
    async fn test_unreadable_saved_layout_uses_defaults(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        fixture.workspace.update(&mut fixture.cx, |workspace, _| {
            workspace.set_random_database_id();
        });
        let (serialization_key, kvp) = fixture.cx.read(|cx| {
            (
                ScmPanel::serialization_key(fixture.workspace.read(cx)),
                KeyValueStore::global(cx),
            )
        });
        let serialization_key =
            serialization_key.expect("the test workspace should have a serialization key");
        kvp.write_kvp(serialization_key, "{".to_string())
            .await
            .expect("the test database should accept the invalid layout");

        let async_cx = fixture.cx.update(|window, cx| window.to_async(cx));
        let panel = ScmPanel::load(fixture.workspace.downgrade(), async_cx)
            .await
            .expect("an unreadable layout must not stop the panel from loading");
        fixture.cx.run_until_parked();

        let repository_a = repository_for_fixture(&fixture, path!("/root/a"));
        let a_id = fixture.repository_id(&repository_a);
        panel.read_with(&fixture.cx, |panel, cx| {
            assert_eq!(panel.changes_fraction, DEFAULT_CHANGES_FRACTION);
            assert!(!panel.changes_collapsed);
            assert!(!panel.graph_collapsed);
            assert!(
                panel.changes.read(cx).expanded_repositories.contains(&a_id),
                "defaults should expand the active repository"
            );
        });
    }

    #[gpui::test]
    async fn test_refresh_rescans_only_its_repository(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let repository_a = repository_for_fixture(&fixture, path!("/root/a"));
        let repository_b = fixture.repository_b.clone();
        let a_id = fixture.repository_id(&repository_a);
        let a_dot_git = Path::new(path!("/root/a/.git"));
        let b_dot_git = Path::new(path!("/root/b/.git"));
        fixture
            .fs
            .with_git_state(a_dot_git, false, |state| {
                state
                    .head_contents
                    .insert(repo_path("a.txt"), b"a base\n".to_vec());
                state
                    .index_contents
                    .insert(repo_path("a.txt"), b"a base\n".to_vec());
            })
            .expect("the fake repository should exist");
        fixture
            .fs
            .with_git_state(b_dot_git, false, |state| {
                state
                    .head_contents
                    .insert(repo_path("b.txt"), b"b base\n".to_vec());
                state
                    .index_contents
                    .insert(repo_path("b.txt"), b"b base\n".to_vec());
            })
            .expect("the fake repository should exist");

        let changes = fixture.changes();
        changes.update(&mut fixture.cx, |changes, cx| {
            changes.refresh_repository(a_id, cx)
        });

        let mut a_clean = false;
        for _ in 0..200 {
            a_clean = fixture.cx.read(|cx| {
                !repository_a
                    .read(cx)
                    .cached_status()
                    .any(|entry| entry.repo_path.as_unix_str() == "a.txt")
            });
            if a_clean {
                break;
            }
            fixture
                .cx
                .executor()
                .advance_clock(Duration::from_millis(10));
            fixture.cx.run_until_parked();
        }
        assert!(
            a_clean,
            "refreshing a repository should rescan that repository"
        );
        assert!(
            fixture.cx.read(|cx| repository_b
                .read(cx)
                .cached_status()
                .any(|entry| entry.repo_path.as_unix_str() == "b.txt")),
            "refreshing one repository must not rescan the others"
        );
    }

    #[gpui::test]
    async fn test_commit_graph_loads_only_when_the_panel_is_shown(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let repository = repository_for(&fixture.project, path!("/root/a"), &mut fixture.cx);

        let commits: Vec<Arc<InitialGraphCommitData>> = (0..3)
            .map(|index| {
                let sha =
                    Oid::from_bytes(&[index as u8 + 1; 20]).expect("test oid should be valid");
                let parent =
                    Oid::from_bytes(&[index as u8 + 2; 20]).expect("test oid should be valid");
                Arc::new(InitialGraphCommitData {
                    sha,
                    parents: [parent].into_iter().collect(),
                    ref_names: Vec::new(),
                })
            })
            .collect();
        let dot_git = Path::new(path!("/root/a/.git"));
        fixture.fs.set_graph_commits(dot_git, commits.clone());
        fixture.fs.set_commit_data(
            dot_git,
            commits.iter().map(|commit| {
                (
                    CommitData {
                        sha: commit.sha,
                        parents: commit.parents.clone(),
                        author_name: "Author".into(),
                        author_email: "author@example.com".into(),
                        commit_timestamp: 0,
                        subject: "Subject".into(),
                        message: "Message".into(),
                    },
                    false,
                )
            }),
        );

        assert!(
            !fixture.cx.read(|cx| repository
                .read(cx)
                .get_graph_data(LogSource::All, LogOrder::default())
                .is_some()),
            "a panel that was never shown must not load the commit log"
        );

        fixture
            .workspace
            .update_in(&mut fixture.cx, |workspace, window, cx| {
                workspace.open_panel::<ScmPanel>(window, cx);
            });
        fixture.cx.run_until_parked();

        let mut laid_out = 0;
        for _ in 0..10 {
            fixture.cx.update(|window, cx| window.draw(cx).clear(cx));
            fixture.cx.run_until_parked();
            laid_out = fixture.cx.read(|cx| {
                fixture
                    .panel
                    .read(cx)
                    .graph
                    .as_ref()
                    .map(|(_, graph)| graph.read(cx).laid_out_rows())
                    .unwrap_or(0)
            });
            if laid_out == commits.len() {
                break;
            }
        }

        assert!(
            fixture.cx.read(|cx| fixture.panel.read(cx).graph.is_some()),
            "the shown panel should build a graph"
        );
        assert!(
            fixture.cx.read(|cx| repository
                .read(cx)
                .get_graph_data(LogSource::All, LogOrder::default())
                .is_some()),
            "showing the panel should start loading the commit log"
        );
        assert_eq!(
            laid_out,
            commits.len(),
            "the shown graph should lay out its commits"
        );
        assert!(
            fixture.cx.read(|cx| fixture
                .panel
                .read(cx)
                .graph
                .as_ref()
                .is_some_and(|(_, graph)| graph.read(cx).stored_rows() < 100)),
            "the graph should keep only the rows near the viewport"
        );
    }

    fn branch_diffs(fixture: &PanelFixture) -> Vec<Entity<BranchDiff>> {
        fixture.cx.read(|cx| {
            fixture
                .workspace
                .read(cx)
                .items_of_type::<BranchDiff>(cx)
                .collect()
        })
    }

    #[gpui::test]
    async fn test_review_branch_opens_the_graph_repository_default_branch_diff(
        cx: &mut TestAppContext,
    ) {
        let mut fixture = setup_two_repositories(cx).await;
        let repository_b = repository_for_fixture(&fixture, path!("/root/b"));
        let repository_b_id = fixture.repository_id(&repository_b);
        fixture.panel.update(&mut fixture.cx, |panel, _| {
            panel.picked_repository = Some(repository_b_id);
        });

        fixture
            .panel
            .update_in(&mut fixture.cx, |panel, window, cx| {
                panel.review_branch(window, cx);
            });
        settle(&mut fixture);

        let diffs = branch_diffs(&fixture);
        assert_eq!(diffs.len(), 1, "a click should open one branch diff");
        let (repo_id, base) = diffs[0].read_with(&fixture.cx, |diff, cx| {
            (
                diff.repo(cx).map(|repo| repo.read(cx).id),
                diff.diff_base(cx).clone(),
            )
        });
        assert_eq!(
            repo_id,
            Some(repository_b_id),
            "the diff should use the repository shown in the graph"
        );
        assert_eq!(
            base,
            DiffBase::Merge {
                base_ref: "origin/main".into(),
            },
            "the diff should compare against the default branch"
        );

        fixture
            .panel
            .update_in(&mut fixture.cx, |panel, window, cx| {
                panel.review_branch(window, cx);
            });
        settle(&mut fixture);

        assert_eq!(
            branch_diffs(&fixture).len(),
            1,
            "a second click should reuse the open diff"
        );
        assert!(
            fixture.cx.read(|cx| fixture
                .workspace
                .read(cx)
                .active_item(cx)
                .is_some_and(|item| item.act_as::<BranchDiff>(cx).is_some())),
            "the dialog should bring the open diff to the front"
        );
    }

    #[gpui::test]
    async fn test_review_branch_reports_a_missing_default_branch(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let repository_b = repository_for_fixture(&fixture, path!("/root/b"));
        let repository_b_id = fixture.repository_id(&repository_b);
        fixture
            .fs
            .with_git_state(Path::new(path!("/root/b/.git")), true, |state| {
                state.default_branch_ref = None;
            })
            .expect("the fake repository should exist");
        fixture.panel.update(&mut fixture.cx, |panel, _| {
            panel.picked_repository = Some(repository_b_id);
        });

        fixture
            .panel
            .update_in(&mut fixture.cx, |panel, window, cx| {
                panel.review_branch(window, cx);
            });
        settle(&mut fixture);

        assert!(
            has_notice(&fixture),
            "a missing default branch should show a toast"
        );
        assert!(
            branch_diffs(&fixture).is_empty(),
            "no diff should open without a default branch"
        );
    }

    fn graph_log_source(fixture: &PanelFixture) -> Option<LogSource> {
        fixture.cx.read(|cx| {
            fixture
                .panel
                .read(cx)
                .graph
                .as_ref()
                .map(|(_, graph)| graph.read(cx).log_source(cx))
        })
    }

    fn graph_filter(fixture: &PanelFixture) -> Option<GraphFilter> {
        fixture.cx.read(|cx| {
            let panel = fixture.panel.read(cx);
            let (_, repository) = panel.graph_repository(cx)?;
            Some(panel.graph_filter_for(&repository, cx))
        })
    }

    fn set_fake_branches(
        fixture: &mut PanelFixture,
        dot_git: &Path,
        current_branch: &str,
        branches: &[&str],
    ) {
        fixture
            .fs
            .with_git_state(dot_git, true, |state| {
                state.current_branch_name = Some(current_branch.to_owned());
                state.branches = branches.iter().map(|branch| (*branch).to_owned()).collect();
            })
            .expect("the fake repository should exist");
        rescan(fixture);
    }

    fn show_panel(fixture: &mut PanelFixture) {
        fixture
            .workspace
            .update_in(&mut fixture.cx, |workspace, window, cx| {
                workspace.open_panel::<ScmPanel>(window, cx);
            });
        fixture.cx.run_until_parked();
        for _ in 0..10 {
            fixture.cx.update(|window, cx| window.draw(cx).clear(cx));
            fixture.cx.run_until_parked();
            if fixture.cx.read(|cx| fixture.panel.read(cx).graph.is_some()) {
                return;
            }
        }
        panic!("the shown panel should build a graph");
    }

    #[gpui::test]
    async fn test_graph_filter_is_saved_by_work_directory_and_restored(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        fixture.workspace.update(&mut fixture.cx, |workspace, _| {
            workspace.set_random_database_id();
        });
        let a_dot_git = Path::new(path!("/root/a/.git"));
        set_fake_branches(&mut fixture, a_dot_git, "main", &["main", "feature"]);
        let repository_a = repository_for_fixture(&fixture, path!("/root/a"));
        wait_for_branch(&repository_a, "refs/heads/main", &mut fixture.cx);
        show_panel(&mut fixture);

        let filter = GraphFilter::Refs(vec!["refs/heads/feature".into()]);
        fixture.panel.update(&mut fixture.cx, |panel, cx| {
            panel.apply_graph_filter(filter.clone(), cx);
        });
        assert_eq!(
            graph_log_source(&fixture),
            Some(LogSource::Refs(vec!["refs/heads/feature".into()]))
        );
        fixture
            .panel
            .update(&mut fixture.cx, |panel, cx| panel.serialize(cx));
        fixture
            .cx
            .executor()
            .advance_clock(SERIALIZATION_THROTTLE_TIME);
        fixture.cx.run_until_parked();

        let saved = saved_panel_state(&fixture.workspace, &mut fixture.cx)
            .expect("the panel layout should be saved");
        assert_eq!(
            saved.graph_filters.get(path!("/root/a")),
            Some(&filter),
            "the choice should be saved by work directory path"
        );

        let async_cx = fixture.cx.update(|window, cx| window.to_async(cx));
        let restored = ScmPanel::load(fixture.workspace.downgrade(), async_cx)
            .await
            .expect("the saved layout should load");
        fixture.cx.run_until_parked();
        assert_eq!(
            restored.read_with(&fixture.cx, |panel, cx| {
                let (_, repository) = panel.graph_repository(cx)?;
                Some(panel.graph_filter_for(&repository, cx))
            }),
            Some(filter),
            "the restored panel should keep the repository's branch filter"
        );
    }

    #[gpui::test]
    async fn test_graph_filter_drops_a_branch_that_no_longer_exists(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let a_dot_git = Path::new(path!("/root/a/.git"));
        set_fake_branches(&mut fixture, a_dot_git, "main", &["main", "feature"]);
        let repository_a = repository_for_fixture(&fixture, path!("/root/a"));
        wait_for_branch(&repository_a, "refs/heads/main", &mut fixture.cx);
        show_panel(&mut fixture);

        fixture.panel.update(&mut fixture.cx, |panel, cx| {
            panel.apply_graph_filter(
                GraphFilter::Refs(vec!["refs/heads/main".into(), "refs/heads/feature".into()]),
                cx,
            );
        });
        fixture
            .fs
            .with_git_state(a_dot_git, true, |state| {
                state.branches.remove("feature");
            })
            .expect("the fake repository should exist");
        rescan(&mut fixture);
        wait_for_branch_list(&repository_a, &["refs/heads/main"], &mut fixture.cx);

        assert_eq!(
            graph_filter(&fixture),
            Some(GraphFilter::Refs(vec!["refs/heads/main".into()])),
            "a branch that disappeared should be dropped from the filter"
        );
        assert_eq!(
            graph_log_source(&fixture),
            Some(LogSource::Refs(vec!["refs/heads/main".into()]))
        );
    }

    fn wait_for_branch_list(
        repository: &Entity<Repository>,
        expected: &[&str],
        cx: &mut VisualTestContext,
    ) {
        for _ in 0..200 {
            let matches = cx.read(|cx| {
                repository
                    .read(cx)
                    .branch_list
                    .iter()
                    .map(|branch| branch.ref_name.to_string())
                    .eq(expected.iter().map(|ref_name| (*ref_name).to_owned()))
            });
            if matches {
                return;
            }
            cx.executor().advance_clock(Duration::from_millis(10));
            cx.run_until_parked();
        }
        panic!("the repository should report branches {expected:?}");
    }

    #[gpui::test]
    async fn test_auto_filter_follows_the_current_branch(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let a_dot_git = Path::new(path!("/root/a/.git"));
        set_fake_branches(&mut fixture, a_dot_git, "main", &["main", "feature"]);
        let repository_a = repository_for_fixture(&fixture, path!("/root/a"));
        wait_for_branch(&repository_a, "refs/heads/main", &mut fixture.cx);
        show_panel(&mut fixture);

        fixture.panel.update(&mut fixture.cx, |panel, cx| {
            panel.apply_graph_filter(GraphFilter::Auto, cx);
        });
        wait_for_graph_refs(&fixture, &["refs/heads/main"]);

        fixture
            .fs
            .with_git_state(a_dot_git, true, |state| {
                state.current_branch_name = Some("feature".to_owned());
            })
            .expect("the fake repository should exist");
        rescan(&mut fixture);
        wait_for_branch(&repository_a, "refs/heads/feature", &mut fixture.cx);
        wait_for_graph_refs(&fixture, &["refs/heads/feature"]);

        assert_eq!(
            graph_filter(&fixture),
            Some(GraphFilter::Auto),
            "following the branch must not replace the Auto choice"
        );
    }

    fn wait_for_graph_refs(fixture: &PanelFixture, expected: &[&str]) {
        let expected: Vec<SharedString> =
            expected.iter().map(|ref_name| (*ref_name).into()).collect();
        for _ in 0..200 {
            if graph_log_source(fixture) == Some(LogSource::Refs(expected.clone())) {
                return;
            }
            fixture
                .cx
                .executor()
                .advance_clock(Duration::from_millis(10));
            fixture.cx.run_until_parked();
        }
        panic!(
            "the graph should load {:?}, not {:?}",
            expected,
            graph_log_source(fixture)
        );
    }

    #[gpui::test]
    async fn test_reveal_current_commit_switches_to_auto(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let a_dot_git = Path::new(path!("/root/a/.git"));
        let head_oid = Oid::from_bytes(&[3; 20]).expect("the head oid should be valid");
        fixture
            .fs
            .with_git_state(a_dot_git, true, |state| {
                state.current_branch_name = Some("main".to_owned());
                state.branches = ["main", "other"].into_iter().map(str::to_owned).collect();
                state.refs.insert("HEAD".to_owned(), head_oid.to_string());
                state
                    .refs
                    .insert("refs/heads/main".to_owned(), head_oid.to_string());
            })
            .expect("the fake repository should exist");
        fixture.fs.set_commit_data(
            a_dot_git,
            [(
                CommitData {
                    sha: head_oid,
                    parents: [Oid::from_bytes(&[4; 20]).expect("the parent oid should be valid")]
                        .into_iter()
                        .collect(),
                    author_name: "Author".into(),
                    author_email: "author@example.com".into(),
                    commit_timestamp: 0,
                    subject: "Subject".into(),
                    message: "Message".into(),
                },
                false,
            )],
        );
        rescan(&mut fixture);
        let repository_a = repository_for_fixture(&fixture, path!("/root/a"));
        wait_for_branch(&repository_a, "refs/heads/main", &mut fixture.cx);
        wait_for_head(&repository_a, &head_oid.to_string(), &mut fixture.cx);
        show_panel(&mut fixture);

        fixture.panel.update(&mut fixture.cx, |panel, cx| {
            panel.apply_graph_filter(GraphFilter::Refs(vec!["refs/heads/other".into()]), cx);
            panel.reveal_current_commit(cx);
        });

        assert_eq!(
            graph_filter(&fixture),
            Some(GraphFilter::Auto),
            "revealing a commit the filter hides should switch to Auto"
        );
        assert_eq!(
            graph_log_source(&fixture),
            Some(LogSource::Refs(vec!["refs/heads/main".into()])),
            "Auto should show the current branch"
        );
    }

    #[gpui::test]
    async fn test_reveal_switches_to_auto_for_an_upstream_only_filter_behind_head(
        cx: &mut TestAppContext,
    ) {
        let mut fixture = setup_two_repositories(cx).await;
        let a_dot_git = Path::new(path!("/root/a/.git"));
        let head_oid = Oid::from_bytes(&[3; 20]).expect("the head oid should be valid");
        let upstream_oid = Oid::from_bytes(&[4; 20]).expect("the upstream oid should be valid");
        fixture
            .fs
            .with_git_state(a_dot_git, true, |state| {
                state.current_branch_name = Some("main".to_owned());
                state.branches = ["main", "origin/main"]
                    .into_iter()
                    .map(str::to_owned)
                    .collect();
                state.branch_upstreams.insert(
                    "main".to_owned(),
                    Upstream {
                        ref_name: "refs/remotes/origin/main".into(),
                        tracking: UpstreamTracking::Tracked(UpstreamTrackingStatus {
                            ahead: 1,
                            behind: 0,
                        }),
                    },
                );
                state.refs.insert("HEAD".to_owned(), head_oid.to_string());
                state
                    .refs
                    .insert("refs/heads/main".to_owned(), head_oid.to_string());
                state.refs.insert(
                    "refs/remotes/origin/main".to_owned(),
                    upstream_oid.to_string(),
                );
            })
            .expect("the fake repository should exist");
        fixture.fs.set_commit_data(
            a_dot_git,
            [
                (
                    CommitData {
                        sha: head_oid,
                        parents: [].into_iter().collect(),
                        author_name: "Author".into(),
                        author_email: "author@example.com".into(),
                        commit_timestamp: 1,
                        subject: "Head".into(),
                        message: "Head".into(),
                    },
                    false,
                ),
                (
                    CommitData {
                        sha: upstream_oid,
                        parents: [].into_iter().collect(),
                        author_name: "Author".into(),
                        author_email: "author@example.com".into(),
                        commit_timestamp: 0,
                        subject: "Upstream".into(),
                        message: "Upstream".into(),
                    },
                    false,
                ),
            ],
        );
        rescan(&mut fixture);
        let repository_a = repository_for_fixture(&fixture, path!("/root/a"));
        wait_for_branch(&repository_a, "refs/heads/main", &mut fixture.cx);
        wait_for_head(&repository_a, &head_oid.to_string(), &mut fixture.cx);
        show_panel(&mut fixture);

        fixture.panel.update(&mut fixture.cx, |panel, cx| {
            panel.apply_graph_filter(
                GraphFilter::Refs(vec!["refs/remotes/origin/main".into()]),
                cx,
            );
            panel.reveal_current_commit(cx);
        });

        assert_eq!(
            graph_filter(&fixture),
            Some(GraphFilter::Auto),
            "an upstream behind HEAD does not show HEAD, so revealing should switch to Auto"
        );
    }

    #[gpui::test]
    async fn test_graph_marks_outgoing_and_incoming_changes(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let a_dot_git = Path::new(path!("/root/a/.git"));
        let head_oid = Oid::from_bytes(&[3; 20]).expect("the head oid should be valid");
        let upstream_oid = Oid::from_bytes(&[4; 20]).expect("the upstream oid should be valid");
        let older_oid = Oid::from_bytes(&[5; 20]).expect("the older oid should be valid");

        fixture
            .fs
            .with_git_state(a_dot_git, true, |state| {
                state.current_branch_name = Some("main".to_owned());
                state.branches = ["main", "origin/main"]
                    .into_iter()
                    .map(str::to_owned)
                    .collect();
                state.branch_upstreams.insert(
                    "main".to_owned(),
                    Upstream {
                        ref_name: "refs/remotes/origin/main".into(),
                        tracking: UpstreamTracking::Tracked(UpstreamTrackingStatus {
                            ahead: 2,
                            behind: 1,
                        }),
                    },
                );
                state.refs.insert("HEAD".to_owned(), head_oid.to_string());
                state
                    .refs
                    .insert("refs/heads/main".to_owned(), head_oid.to_string());
                state.refs.insert(
                    "refs/remotes/origin/main".to_owned(),
                    upstream_oid.to_string(),
                );
            })
            .expect("the fake repository should exist");

        let commits = vec![
            Arc::new(InitialGraphCommitData {
                sha: head_oid,
                parents: [older_oid].into_iter().collect(),
                ref_names: vec!["HEAD -> main".into()],
            }),
            Arc::new(InitialGraphCommitData {
                sha: upstream_oid,
                parents: [older_oid].into_iter().collect(),
                ref_names: vec!["origin/main".into()],
            }),
            Arc::new(InitialGraphCommitData {
                sha: older_oid,
                parents: [].into_iter().collect(),
                ref_names: Vec::new(),
            }),
        ];
        fixture.fs.set_graph_commits(a_dot_git, commits.clone());
        fixture.fs.set_commit_data(
            a_dot_git,
            commits.iter().map(|commit| {
                (
                    CommitData {
                        sha: commit.sha,
                        parents: commit.parents.clone(),
                        author_name: "Author".into(),
                        author_email: "author@example.com".into(),
                        commit_timestamp: 0,
                        subject: "Subject".into(),
                        message: "Message".into(),
                    },
                    false,
                )
            }),
        );

        rescan(&mut fixture);
        let repository_a = repository_for_fixture(&fixture, path!("/root/a"));
        wait_for_branch(&repository_a, "refs/heads/main", &mut fixture.cx);
        wait_for_head(&repository_a, &head_oid.to_string(), &mut fixture.cx);
        show_panel(&mut fixture);

        let mut rows = None;
        for _ in 0..100 {
            fixture.cx.update(|window, cx| window.draw(cx).clear(cx));
            fixture.cx.run_until_parked();
            let change_rows = fixture.cx.read(|cx| {
                fixture.panel.read(cx).graph.as_ref().map(|(_, graph)| {
                    let graph = graph.read(cx);
                    (
                        graph.change_row_count(),
                        graph.display_row_of_commit(0),
                        graph.display_row_of_commit(1),
                    )
                })
            });
            if change_rows == Some((2, 1, 3)) {
                rows = change_rows;
                break;
            }
        }
        assert_eq!(
            rows,
            Some((2, 1, 3)),
            "the outgoing row should sit above HEAD and the incoming row above the upstream commit"
        );
    }

    #[gpui::test]
    async fn test_graph_reuses_the_upstream_tip_across_redraws(cx: &mut TestAppContext) {
        let mut fixture = setup_two_repositories(cx).await;
        let a_dot_git = Path::new(path!("/root/a/.git"));
        let head_oid = Oid::from_bytes(&[3; 20]).expect("the head oid should be valid");
        let upstream_oid = Oid::from_bytes(&[4; 20]).expect("the upstream oid should be valid");
        let older_oid = Oid::from_bytes(&[5; 20]).expect("the older oid should be valid");

        fixture
            .fs
            .with_git_state(a_dot_git, true, |state| {
                state.current_branch_name = Some("main".to_owned());
                state.branches = ["main"].into_iter().map(str::to_owned).collect();
                state.branch_upstreams.insert(
                    "main".to_owned(),
                    Upstream {
                        ref_name: "refs/remotes/origin/main".into(),
                        tracking: UpstreamTracking::Tracked(UpstreamTrackingStatus {
                            ahead: 2,
                            behind: 1,
                        }),
                    },
                );
                state.refs.insert("HEAD".to_owned(), head_oid.to_string());
                state
                    .refs
                    .insert("refs/heads/main".to_owned(), head_oid.to_string());
                state.refs.insert(
                    "refs/remotes/origin/main".to_owned(),
                    upstream_oid.to_string(),
                );
            })
            .expect("the fake repository should exist");

        let commits = vec![
            Arc::new(InitialGraphCommitData {
                sha: head_oid,
                parents: [older_oid].into_iter().collect(),
                ref_names: vec!["HEAD -> main".into()],
            }),
            Arc::new(InitialGraphCommitData {
                sha: upstream_oid,
                parents: [older_oid].into_iter().collect(),
                ref_names: vec!["origin/main".into()],
            }),
            Arc::new(InitialGraphCommitData {
                sha: older_oid,
                parents: [].into_iter().collect(),
                ref_names: Vec::new(),
            }),
        ];
        fixture.fs.set_graph_commits(a_dot_git, commits.clone());
        fixture.fs.set_commit_data(
            a_dot_git,
            commits.iter().map(|commit| {
                (
                    CommitData {
                        sha: commit.sha,
                        parents: commit.parents.clone(),
                        author_name: "Author".into(),
                        author_email: "author@example.com".into(),
                        commit_timestamp: 0,
                        subject: "Subject".into(),
                        message: "Message".into(),
                    },
                    false,
                )
            }),
        );

        rescan(&mut fixture);
        let repository_a = repository_for_fixture(&fixture, path!("/root/a"));
        wait_for_branch(&repository_a, "refs/heads/main", &mut fixture.cx);
        wait_for_head(&repository_a, &head_oid.to_string(), &mut fixture.cx);
        show_panel(&mut fixture);

        let searches = |fixture: &PanelFixture| {
            fixture.cx.read(|cx| {
                fixture
                    .panel
                    .read(cx)
                    .graph
                    .as_ref()
                    .map(|(_, graph)| graph.read(cx).upstream_tip_searches())
            })
        };
        let change_rows = |fixture: &PanelFixture| {
            fixture.cx.read(|cx| {
                fixture
                    .panel
                    .read(cx)
                    .graph
                    .as_ref()
                    .map(|(_, graph)| graph.read(cx).change_row_count())
            })
        };

        let mut settled = None;
        for _ in 0..100 {
            fixture.cx.update(|window, cx| window.draw(cx).clear(cx));
            fixture.cx.run_until_parked();
            if change_rows(&fixture) == Some(2) {
                settled = searches(&fixture);
                break;
            }
        }
        let settled = settled.expect("the graph should show both change rows");
        assert!(
            settled >= 1,
            "the upstream tip should be searched for at least once"
        );

        for _ in 0..5 {
            fixture.cx.update(|window, cx| window.draw(cx).clear(cx));
            fixture.cx.run_until_parked();
        }
        assert_eq!(
            searches(&fixture),
            Some(settled),
            "redraws that change no input should reuse the upstream tip"
        );
    }
}

#[cfg(test)]
mod real_git_tests;

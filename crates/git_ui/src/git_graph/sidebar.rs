//! The commit graph as narrow rows, for the Source Control panel. Loading, selection and menus are [`GitGraph`]'s.

use super::commit_hover::{CommitHoverCard, DiffStatsCache};
use super::lanes::{
    CIRCLE_RADIUS, CIRCLE_STROKE_WIDTH, LANE_WIDTH, LaneColor, LaneLayout, LaneRow, ROW_HEIGHT,
    Segment,
};
use super::*;
use collections::HashSet;
use git::repository::{Branch, InitialGraphCommitData, Upstream};
use gpui::{FontWeight, HighlightStyle, StyledText, UniformListScrollHandle, canvas};

pub struct SidebarGraph {
    graph: Entity<GitGraph>,
    layout: LaneLayout,
    /// The running background layout, kept so a reset can cancel it.
    layout_task: Option<Task<()>>,
    /// Bumped on reset so a layout finishing after it is ignored.
    layout_generation: usize,
    /// The commits with a lane color of their own: the checked out one and its upstream.
    labels: HashMap<Oid, LaneColor>,
    head: Option<Oid>,
    branches: Arc<[Branch]>,
    remote_branches: HashSet<SharedString>,
    diff_stats: DiffStatsCache,
    /// Where the incoming and outgoing change rows sit among the commit rows.
    row_map: RowMap,
    /// The last upstream tip lookup, reused until its inputs change.
    upstream_tip: UpstreamTipCache,
    change_tooltips: HashMap<ChangeKind, ChangeTooltip>,
    /// The commit row last scrolled to, so unrelated notifications do not move the list.
    last_selected: Option<usize>,
    scroll_handle: UniformListScrollHandle,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum RefKind {
    Head,
    Local,
    Remote,
    Tag,
}

/// The commits not pushed yet, or the commits of the upstream not pulled yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum ChangeKind {
    Incoming,
    Outgoing,
}

impl ChangeKind {
    fn label(self) -> &'static str {
        match self {
            Self::Incoming => "Incoming",
            Self::Outgoing => "Outgoing",
        }
    }
}

/// A row that stands for commits but is not a commit itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ChangeMarker {
    kind: ChangeKind,
    /// The commit whose row this marker is inserted above.
    anchor: usize,
    count: u32,
}

impl ChangeMarker {
    fn color(self) -> LaneColor {
        match self.kind {
            ChangeKind::Incoming => LaneColor::RemoteRef,
            ChangeKind::Outgoing => LaneColor::CurrentRef,
        }
    }

    fn label(self) -> SharedString {
        format!("{} Changes ({})", self.kind.label(), self.count).into()
    }
}

#[derive(Clone, Debug)]
struct MarkerRow {
    marker: ChangeMarker,
    tooltip: SharedString,
}

/// The display rows of the graph: every commit has a row, and a marker row may sit
/// directly above it. Lanes are laid out from commits only.
#[derive(Default)]
struct RowMap {
    markers: Vec<MarkerRow>,
}

impl RowMap {
    fn new(mut markers: Vec<MarkerRow>, commit_rows: usize) -> Self {
        markers.retain(|row| row.marker.anchor < commit_rows);
        markers.sort_by_key(|row| row.marker.anchor);
        Self { markers }
    }

    fn rows(&self, commit_rows: usize) -> usize {
        commit_rows + self.markers.len()
    }

    /// The marker row at `display`, if any. Its position is the anchor plus the
    /// number of markers inserted before it.
    fn marker_at(&self, display: usize) -> Option<&MarkerRow> {
        self.markers
            .iter()
            .enumerate()
            .find(|&(index, row)| row.marker.anchor + index == display)
            .map(|(_, row)| row)
    }

    /// The number of commit rows before `display`.
    fn commit_before(&self, display: usize) -> usize {
        let markers = self
            .markers
            .iter()
            .enumerate()
            .filter(|&(index, row)| row.marker.anchor + index < display)
            .count();
        display - markers
    }

    /// The commit row at `display`; `None` for a marker row.
    fn commit_at(&self, display: usize) -> Option<usize> {
        if self.marker_at(display).is_some() {
            return None;
        }
        Some(self.commit_before(display))
    }

    fn display_of_commit(&self, commit: usize) -> usize {
        let markers = self
            .markers
            .iter()
            .filter(|row| row.marker.anchor <= commit)
            .count();
        commit + markers
    }

    /// Whether both maps put the same markers above the same commits, ignoring
    /// their tooltips; only then do commit rows keep their display row.
    fn same_positions(&self, other: &Self) -> bool {
        self.markers.len() == other.markers.len()
            && self
                .markers
                .iter()
                .zip(&other.markers)
                .all(|(left, right)| {
                    left.marker.kind == right.marker.kind
                        && left.marker.anchor == right.marker.anchor
                })
    }

    #[cfg(test)]
    fn marker_rows(&self) -> usize {
        self.markers.len()
    }
}

struct ChangeTooltip {
    /// The commits and ref the subjects were asked for.
    key: (Oid, Option<Oid>, SharedString),
    subjects: Vec<SharedString>,
    /// Dropping it stops waiting for the subjects.
    _task: Task<()>,
}

impl ChangeTooltip {
    fn text(&self) -> SharedString {
        self.subjects
            .iter()
            .map(|subject| subject.as_ref())
            .collect::<Vec<_>>()
            .join("\n")
            .into()
    }
}

/// The marker rows for the current branch, if it is out of sync with its upstream.
fn change_markers(
    branch: Option<&Branch>,
    head: Option<Oid>,
    upstream_tip: Option<Oid>,
    commit_index: &HashMap<Oid, usize>,
) -> Vec<ChangeMarker> {
    let Some(branch) = branch else {
        return Vec::new();
    };
    let Some(upstream) = branch.upstream.as_ref() else {
        return Vec::new();
    };
    let Some(tracking) = upstream.tracking.status() else {
        return Vec::new();
    };

    let mut markers = Vec::new();
    if tracking.ahead > 0
        && let Some(index) = head.and_then(|head| commit_index.get(&head))
    {
        markers.push(ChangeMarker {
            kind: ChangeKind::Outgoing,
            anchor: *index,
            count: tracking.ahead,
        });
    }
    if tracking.behind > 0
        && let Some(index) = upstream_tip.and_then(|tip| commit_index.get(&tip))
    {
        markers.push(ChangeMarker {
            kind: ChangeKind::Incoming,
            anchor: *index,
            count: tracking.behind,
        });
    }
    markers
}

/// The commit the upstream points at. The branch list knows it for local
/// repositories; the loaded log's ref decorations fill in for test repositories.
fn find_upstream_tip<'a>(
    branches: &[Branch],
    upstream: &Upstream,
    commits: impl Iterator<Item = &'a InitialGraphCommitData>,
) -> Option<Oid> {
    if let Some(tip) = branches
        .iter()
        .find(|branch| branch.ref_name == upstream.ref_name)
        .and_then(|branch| branch.most_recent_commit.as_ref())
        .and_then(|commit| commit.sha.as_ref().parse::<Oid>().ok())
    {
        return Some(tip);
    }

    let short = short_ref_name(&upstream.ref_name);
    commits.into_iter().find_map(|commit| {
        commit
            .ref_names
            .iter()
            .any(|name| {
                let name = name.as_ref();
                !name.starts_with("HEAD -> ")
                    && (name == upstream.ref_name.as_ref() || name == short)
            })
            .then_some(commit.sha)
    })
}

fn short_ref_name(ref_name: &str) -> &str {
    ref_name
        .strip_prefix("refs/heads/")
        .or_else(|| ref_name.strip_prefix("refs/remotes/"))
        .unwrap_or(ref_name)
}

/// Whether looking for the upstream tip can change any change row.
fn needs_upstream_tip_search(upstream: &Upstream) -> bool {
    upstream
        .tracking
        .status()
        .is_some_and(|status| status.ahead > 0 || status.behind > 0)
}

/// The inputs of the last upstream tip lookup.
#[derive(Clone)]
struct UpstreamTipInputs {
    head: Option<Oid>,
    upstream: Upstream,
    /// A scan replaces the branch list with a new `Arc`, so its identity tells whether it changed.
    branches: Arc<[Branch]>,
    commit_count: usize,
    first_commit: Option<Oid>,
    last_commit: Option<Oid>,
}

impl UpstreamTipInputs {
    fn same_as(&self, other: &Self) -> bool {
        self.head == other.head
            && self.upstream == other.upstream
            && Arc::ptr_eq(&self.branches, &other.branches)
            && self.commit_count == other.commit_count
            && self.first_commit == other.first_commit
            && self.last_commit == other.last_commit
    }
}

/// The upstream tip, kept until an input of the search changes.
#[derive(Default)]
struct UpstreamTipCache {
    inputs: Option<UpstreamTipInputs>,
    tip: Option<Oid>,
    #[cfg(test)]
    searches: usize,
}

impl UpstreamTipCache {
    fn tip_for(
        &mut self,
        inputs: UpstreamTipInputs,
        search: impl FnOnce() -> Option<Oid>,
    ) -> Option<Oid> {
        let changed = self
            .inputs
            .as_ref()
            .is_none_or(|previous| !previous.same_as(&inputs));
        if changed {
            self.tip = search();
            self.inputs = Some(inputs);
            #[cfg(test)]
            {
                self.searches += 1;
            }
        }
        self.tip
    }

    fn forget(&mut self) {
        self.inputs = None;
        self.tip = None;
    }

    #[cfg(test)]
    fn searches(&self) -> usize {
        self.searches
    }
}

fn commit_subjects(output: &str) -> Vec<SharedString> {
    output
        .lines()
        .filter_map(|line| {
            let line = line.trim_end();
            (!line.is_empty()).then(|| SharedString::from(line.to_owned()))
        })
        .take(10)
        .collect()
}

impl SidebarGraph {
    pub fn new(
        repo_id: RepositoryId,
        git_store: Entity<GitStore>,
        workspace: WeakEntity<Workspace>,
        log_source: LogSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let graph =
            cx.new(|cx| GitGraph::new(repo_id, git_store, workspace, Some(log_source), window, cx));
        cx.observe(&graph, |this, _, cx| {
            this.scroll_to_selected(ScrollStrategy::Nearest, cx);
            cx.notify();
        })
        .detach();
        Self {
            graph,
            layout: LaneLayout::default(),
            layout_task: None,
            layout_generation: 0,
            labels: HashMap::default(),
            head: None,
            branches: Arc::from([]),
            remote_branches: HashSet::default(),
            diff_stats: DiffStatsCache::default(),
            row_map: RowMap::default(),
            upstream_tip: UpstreamTipCache::default(),
            change_tooltips: HashMap::default(),
            last_selected: None,
            scroll_handle: UniformListScrollHandle::new(),
        }
    }

    /// Scrolls to the selected commit's display row, which the change rows shift.
    /// Notifications that leave the selection alone do not move the list.
    fn scroll_to_selected(&mut self, strategy: ScrollStrategy, cx: &mut Context<Self>) {
        self.scroll_selection(strategy, false, cx);
    }

    /// Also scrolls when the change rows themselves moved, so the selection keeps
    /// the display row it had before a marker was added or removed.
    fn scroll_selection(&mut self, strategy: ScrollStrategy, force: bool, cx: &mut Context<Self>) {
        let selected = self.graph.read(cx).selected_entry_idx;
        if !force && self.last_selected == selected {
            return;
        }
        self.last_selected = selected;
        if let Some(commit) = selected {
            self.scroll_handle
                .scroll_to_item(self.row_map.display_of_commit(commit), strategy);
        }
    }

    pub fn set_repository(&mut self, repo_id: RepositoryId, cx: &mut Context<Self>) {
        self.graph
            .update(cx, |graph, cx| graph.set_repo_id(repo_id, cx));
    }

    pub fn reveal_head(&mut self, cx: &mut Context<Self>) {
        let Some(head) = self.head_oid(cx) else {
            return;
        };
        let before = self.graph.read(cx).selected_entry_idx;
        self.graph
            .update(cx, |graph, cx| graph.select_commit_by_sha(head, cx));
        let selected = self.graph.read(cx).selected_entry_idx;
        // The selection may have changed while the graph's own scroll handle was
        // aimed at the commit's index; use the display row that has our change rows.
        if selected != before
            && let Some(commit) = selected
        {
            self.scroll_handle.scroll_to_item(
                self.row_map.display_of_commit(commit),
                ScrollStrategy::Center,
            );
        }
        self.last_selected = selected;
    }

    fn select_first_entry(
        &mut self,
        action: &SelectFirst,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.graph
            .update(cx, |graph, cx| graph.select_first(action, window, cx));
        self.scroll_to_selected(ScrollStrategy::Nearest, cx);
    }

    fn select_previous_entry(
        &mut self,
        action: &SelectPrevious,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.graph
            .update(cx, |graph, cx| graph.select_prev(action, window, cx));
        self.scroll_to_selected(ScrollStrategy::Nearest, cx);
    }

    fn select_next_entry(
        &mut self,
        action: &SelectNext,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.graph
            .update(cx, |graph, cx| graph.select_next(action, window, cx));
        self.scroll_to_selected(ScrollStrategy::Nearest, cx);
    }

    fn select_last_entry(
        &mut self,
        action: &SelectLast,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.graph
            .update(cx, |graph, cx| graph.select_last(action, window, cx));
        self.scroll_to_selected(ScrollStrategy::Nearest, cx);
    }

    pub fn head_oid(&self, cx: &App) -> Option<Oid> {
        let repository = self.graph.read(cx).get_repository(cx)?;
        repository
            .read(cx)
            .head_commit
            .as_ref()?
            .sha
            .as_ref()
            .parse()
            .ok()
    }

    /// Whether the commit is part of the currently loaded log, as opposed to a commit of
    /// another branch that the filter leaves out.
    pub fn has_loaded_log(&self, cx: &App) -> bool {
        let graph = self.graph.read(cx);
        let Some(repository) = graph.get_repository(cx) else {
            return false;
        };
        repository
            .read(cx)
            .get_graph_data(graph.log_source.clone(), graph.log_order)
            .is_some()
    }

    pub fn shows_commit(&self, oid: Oid, cx: &App) -> bool {
        let graph = self.graph.read(cx);
        let Some(repository) = graph.get_repository(cx) else {
            return false;
        };
        repository
            .read(cx)
            .get_graph_data(graph.log_source.clone(), graph.log_order)
            .is_some_and(|data| data.commit_oid_to_index.contains_key(&oid))
    }

    pub fn set_log_source(&mut self, log_source: LogSource, cx: &mut Context<Self>) {
        self.graph.update(cx, |graph, cx| {
            if graph.log_source == log_source {
                return;
            }
            graph.log_source = log_source;
            graph.invalidate_state(cx);
            graph.fetch_initial_graph_data(cx);
        });
    }

    #[cfg(test)]
    pub(crate) fn log_source(&self, cx: &App) -> LogSource {
        self.graph.read(cx).log_source.clone()
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.graph
            .update(cx, |graph, cx| graph.invalidate_state(cx));
    }

    #[cfg(test)]
    pub(crate) fn laid_out_rows(&self) -> usize {
        self.layout.row_count()
    }

    #[cfg(test)]
    pub(crate) fn stored_rows(&self) -> usize {
        self.layout.rows.len()
    }

    #[cfg(test)]
    pub(crate) fn selected_commit(&self, cx: &App) -> Option<Oid> {
        let graph = self.graph.read(cx);
        graph
            .selected_entry_idx
            .and_then(|index| graph.graph_data.commits.get(index))
            .map(|commit| commit.data.sha)
    }

    #[cfg(test)]
    pub(crate) fn change_row_count(&self) -> usize {
        self.row_map.marker_rows()
    }

    #[cfg(test)]
    pub(crate) fn upstream_tip_searches(&self) -> usize {
        self.upstream_tip.searches()
    }

    #[cfg(test)]
    pub(crate) fn display_row_of_commit(&self, commit: usize) -> usize {
        self.row_map.display_of_commit(commit)
    }

    /// Lays out the commits loaded since the last frame, or all of them after the history changed.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let Some(repository) = self.graph.read(cx).get_repository(cx) else {
            self.layout = LaneLayout::default();
            self.layout_task = None;
            self.layout_generation += 1;
            self.row_map = RowMap::default();
            self.change_tooltips.clear();
            return;
        };

        {
            let graph = self.graph.read(cx);
            let repository = repository.read(cx);

            if !Arc::ptr_eq(&self.branches, &repository.branch_list) {
                self.branches = repository.branch_list.clone();
                self.remote_branches = self
                    .branches
                    .iter()
                    .filter(|branch| branch.is_remote())
                    .map(|branch| SharedString::from(branch.name().to_string()))
                    .collect();
            }

            let head = repository
                .head_commit
                .as_ref()
                .and_then(|commit| commit.sha.as_ref().parse::<Oid>().ok());
            let upstream = repository
                .branch
                .as_ref()
                .and_then(|branch| branch.upstream.as_ref())
                .and_then(|upstream| {
                    self.branches
                        .iter()
                        .find(|branch| branch.ref_name == upstream.ref_name)
                })
                .and_then(|branch| branch.most_recent_commit.as_ref())
                .and_then(|commit| commit.sha.as_ref().parse::<Oid>().ok());
            let mut labels = HashMap::default();
            if let Some(upstream) = upstream {
                labels.insert(upstream, LaneColor::RemoteRef);
            }
            if let Some(head) = head {
                labels.insert(head, LaneColor::CurrentRef);
            }

            let commits = &graph.graph_data.commits;
            let laid_out = self.layout.row_count();
            let is_stale = labels != self.labels
                || laid_out > commits.len()
                || self
                    .layout
                    .first_commit()
                    .is_some_and(|sha| commits.first().is_none_or(|commit| commit.data.sha != sha))
                || self.layout.last_commit().is_some_and(|sha| {
                    commits
                        .get(laid_out.saturating_sub(1))
                        .is_none_or(|commit| commit.data.sha != sha)
                });
            if is_stale {
                self.layout = LaneLayout::default();
                self.layout_task = None;
                self.layout_generation += 1;
            }
            self.head = head;
            self.labels = labels;

            if self
                .layout_task
                .as_ref()
                .is_some_and(|task| task.is_ready())
            {
                self.layout_task = None;
            }
            if self.layout_task.is_none() && self.layout.row_count() < commits.len() {
                let start = self.layout.checkpoint_before(self.layout.row_count());
                let batch: Vec<Arc<InitialGraphCommitData>> = commits[start.row..]
                    .iter()
                    .map(|commit| commit.data.clone())
                    .collect();
                let labels = self.labels.clone();
                let generation = self.layout_generation;
                self.layout_task = Some(cx.spawn(async move |this, cx| {
                    let appended = cx
                        .background_spawn(
                            async move { LaneLayout::append_from(start, &batch, &labels) },
                        )
                        .await;
                    this.update(cx, |this, cx| {
                        if this.layout_generation == generation {
                            this.layout.append(appended);
                            cx.notify();
                        }
                    })
                    .log_err();
                }));
            }
        }

        self.update_change_rows(&repository, cx);
    }

    /// Places the incoming and outgoing change rows and keeps their tooltips current.
    fn update_change_rows(&mut self, repository: &Entity<Repository>, cx: &mut Context<Self>) {
        let graph = self.graph.read(cx);
        let (head, upstream, upstream_tip, markers) = {
            let snapshot = repository.read(cx);
            let branch = snapshot.branch.as_ref();
            let head = snapshot
                .head_commit
                .as_ref()
                .and_then(|commit| commit.sha.as_ref().parse::<Oid>().ok());
            let upstream = branch.and_then(|branch| branch.upstream.as_ref()).cloned();
            let upstream_tip = if let Some(upstream) = upstream
                .as_ref()
                .filter(|upstream| needs_upstream_tip_search(upstream))
            {
                let commits = &graph.graph_data.commits;
                let branches = self.branches.clone();
                let inputs = UpstreamTipInputs {
                    head,
                    upstream: upstream.to_owned(),
                    branches: branches.clone(),
                    commit_count: commits.len(),
                    first_commit: commits.first().map(|commit| commit.data.sha),
                    last_commit: commits.last().map(|commit| commit.data.sha),
                };
                self.upstream_tip.tip_for(inputs, || {
                    find_upstream_tip(
                        &branches,
                        upstream,
                        commits.iter().map(|commit| commit.data.as_ref()),
                    )
                })
            } else {
                self.upstream_tip.forget();
                None
            };
            let markers = snapshot
                .get_graph_data(graph.log_source.clone(), graph.log_order)
                .map(|data| change_markers(branch, head, upstream_tip, &data.commit_oid_to_index))
                .unwrap_or_default();
            (head, upstream, upstream_tip, markers)
        };

        let present: Vec<ChangeKind> = markers.iter().map(|marker| marker.kind).collect();
        self.change_tooltips
            .retain(|kind, _| present.contains(kind));

        if let (Some(head), Some(upstream)) = (head, upstream) {
            let key = (head, upstream_tip, upstream.ref_name.clone());
            for kind in &present {
                let needs_request = self
                    .change_tooltips
                    .get(kind)
                    .is_none_or(|tooltip| tooltip.key != key);
                if !needs_request {
                    continue;
                }

                let description = match kind {
                    ChangeKind::Incoming => "scm graph incoming commits",
                    ChangeKind::Outgoing => "scm graph outgoing commits",
                };
                let upstream_ref = upstream.ref_name.to_string();
                let arguments = match kind {
                    ChangeKind::Incoming => vec![
                        "log".to_owned(),
                        "--max-count=10".to_owned(),
                        "--format=%s".to_owned(),
                        upstream_ref,
                        "--not".to_owned(),
                        "HEAD".to_owned(),
                    ],
                    ChangeKind::Outgoing => vec![
                        "log".to_owned(),
                        "--max-count=10".to_owned(),
                        "--format=%s".to_owned(),
                        "HEAD".to_owned(),
                        "--not".to_owned(),
                        upstream_ref,
                    ],
                };
                let receiver = repository.update(cx, |repository, _| {
                    repository.run_git_command(description, arguments)
                });
                let kind = *kind;
                let tooltip_key = key.clone();
                let task = cx.spawn(async move |this, cx| {
                    let output = match receiver.await {
                        Ok(Ok(output)) => output,
                        Ok(Err(error)) => {
                            Err::<(), _>(error).log_err();
                            return;
                        }
                        Err(error) => {
                            Err::<(), _>(error).log_err();
                            return;
                        }
                    };
                    this.update(cx, |this, cx| {
                        if let Some(tooltip) = this.change_tooltips.get_mut(&kind)
                            && tooltip.key == tooltip_key
                        {
                            tooltip.subjects = commit_subjects(&output);
                            cx.notify();
                        }
                    })
                    .log_err();
                });
                self.change_tooltips.insert(
                    kind,
                    ChangeTooltip {
                        key: key.clone(),
                        subjects: Vec::new(),
                        _task: task,
                    },
                );
            }
        }

        let markers = markers
            .into_iter()
            .map(|marker| MarkerRow {
                marker,
                tooltip: self
                    .change_tooltips
                    .get(&marker.kind)
                    .map(ChangeTooltip::text)
                    .unwrap_or_default(),
            })
            .collect();
        let row_map = RowMap::new(markers, self.layout.row_count());
        let positions_changed = !self.row_map.same_positions(&row_map);
        self.row_map = row_map;
        if positions_changed {
            self.scroll_selection(ScrollStrategy::Nearest, true, cx);
        }
    }

    fn refs(
        &self,
        names: &[SharedString],
        head_branch: Option<&str>,
    ) -> Vec<(RefKind, SharedString)> {
        let mut refs: Vec<_> = names
            .iter()
            .filter(|name| !name.ends_with("/HEAD"))
            .filter_map(|decoration| {
                let name = GitGraph::ref_name_from_decoration(decoration)?;
                let kind = if decoration.starts_with("tag: ") {
                    RefKind::Tag
                } else if head_branch == Some(name.as_ref()) {
                    RefKind::Head
                } else if self.remote_branches.contains(&name) {
                    RefKind::Remote
                } else {
                    RefKind::Local
                };
                Some((kind, name))
            })
            .collect();
        refs.sort_by_key(|(kind, _)| *kind);
        refs
    }

    /// The first ref shows its name; the others are grouped by kind into an icon with their count.
    fn render_refs(
        &self,
        display: usize,
        index: usize,
        refs: Vec<(RefKind, SharedString)>,
        color: Hsla,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut pills: Vec<(RefKind, Vec<SharedString>, bool)> = Vec::new();
        for (kind, name) in refs {
            match pills.iter_mut().skip(1).find(|pill| pill.0 == kind) {
                Some(pill) => pill.1.push(name),
                None => pills.push((kind, vec![name], pills.is_empty())),
            }
        }
        let foreground = Color::Custom(cx.theme().colors().panel_background);

        pills
            .into_iter()
            .map(|(kind, names, shows_name)| {
                let icon = match kind {
                    RefKind::Head => IconName::Crosshair,
                    RefKind::Local => IconName::GitBranch,
                    RefKind::Remote => IconName::CloudDownload,
                    RefKind::Tag => IconName::GitCommit,
                };
                let tooltip = SharedString::from(names.join("\n"));
                let name = names[0].clone();
                h_flex()
                    .id(SharedString::from(format!(
                        "scm-graph-ref-{display}-{name}"
                    )))
                    .flex_none()
                    .h(px(18.))
                    .px_1()
                    .gap_0p5()
                    .rounded_full()
                    .bg(color)
                    .child(Icon::new(icon).size(IconSize::XSmall).color(foreground))
                    .when(names.len() > 1, |pill| {
                        pill.child(
                            Label::new(names.len().to_string())
                                .size(LabelSize::Small)
                                .color(foreground),
                        )
                    })
                    .when(shows_name, |pill| {
                        pill.child(
                            div().max_w(px(100.)).overflow_hidden().child(
                                Label::new(name.clone())
                                    .size(LabelSize::Small)
                                    .color(foreground)
                                    .truncate(),
                            ),
                        )
                    })
                    .tooltip(move |_, cx| Tooltip::simple(tooltip.clone(), cx))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            this.graph.update(cx, |graph, cx| {
                                graph.deploy_ref_context_menu(
                                    event.position,
                                    index,
                                    name.clone(),
                                    window,
                                    cx,
                                )
                            });
                        }),
                    )
                    .into_any_element()
            })
            .collect()
    }

    fn render_rows(
        &mut self,
        range: Range<usize>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let graph = self.graph.read(cx);
        let Some(repository) = graph.get_repository(cx) else {
            return Vec::new();
        };
        let selected = graph
            .selected_entry_idx
            .map(|index| self.row_map.display_of_commit(index));
        let menu_target = graph
            .context_menu
            .as_ref()
            .and_then(|menu| menu.target_entry_index)
            .map(|index| self.row_map.display_of_commit(index));
        let commits = &graph.graph_data.commits;

        let mut commit_start = self.row_map.commit_before(range.start).min(commits.len());
        let mut commit_end = self.row_map.commit_before(range.end).min(commits.len());
        let anchors: Vec<usize> = range
            .clone()
            .filter_map(|display| self.row_map.marker_at(display).map(|row| row.marker.anchor))
            .collect();
        // A marker row draws the lanes entering the commit below it, so that commit
        // must be laid out even when only the marker row is on screen.
        if let Some(anchor) = anchors.iter().copied().min() {
            commit_start = commit_start.min(anchor);
        }
        if let Some(anchor) = anchors.iter().copied().max() {
            commit_end = commit_end.max(anchor + 1).min(commits.len());
        }
        if commit_start < commit_end && !self.layout.covers(commit_start..commit_end) {
            let start = self.layout.checkpoint_before(commit_start);
            let batch: Vec<Arc<InitialGraphCommitData>> = commits[start.row..commit_end]
                .iter()
                .map(|commit| commit.data.clone())
                .collect();
            let rows = LaneLayout::compute_rows(&start, &batch, &self.labels);
            self.layout.set_window(start.row, rows);
        }

        let head_branch = repository
            .read(cx)
            .branch
            .as_ref()
            .map(|branch| branch.name().to_string());
        let commits: Vec<_> = commits
            .get(commit_start..commit_end)
            .unwrap_or_default()
            .iter()
            .map(|commit| commit.data.clone())
            .collect();

        range
            .filter_map(|display| {
                if let Some(marker) = self.row_map.marker_at(display) {
                    let anchor = self.layout.row(marker.marker.anchor)?;
                    return Some(render_change_row(display, marker, &anchor, cx));
                }

                let index = self.row_map.commit_at(display)?;
                let commit = commits.get(index.checked_sub(commit_start)?)?;
                let row = self.layout.row(index)?;
                let data = repository.update(cx, |repository, cx| {
                    repository.fetch_commit_data(commit.sha, false, cx).clone()
                });
                let (subject, author) = match data {
                    CommitDataState::Loaded(data) => {
                        (data.subject.clone(), data.author_name.clone())
                    }
                    CommitDataState::Loading(_) => ("Loading…".into(), SharedString::default()),
                };

                let colors = cx.theme().colors();
                let (hover, active) = (colors.ghost_element_hover, colors.ghost_element_selected);
                let muted = colors.text_muted;
                let color = cx
                    .theme()
                    .accents()
                    .color_for_index(row.circle_color().accent_index());
                let is_head = self.head == Some(commit.sha);
                let refs = self.refs(&commit.ref_names, head_branch.as_deref());
                let tooltip_refs = refs.clone();
                let tooltip_sha = commit.sha;
                let tooltip_repository = repository.clone();
                let stats_cache = self.diff_stats.clone();
                let refs = self.render_refs(display, index, refs, color, cx);

                let subject_len = subject.len();
                let text = format!("{subject}  {author}");
                let author_style = HighlightStyle {
                    color: Some(muted),
                    font_weight: Some(FontWeight::NORMAL),
                    ..Default::default()
                };
                let text_len = text.len();
                let label =
                    StyledText::new(text).with_highlights([(subject_len..text_len, author_style)]);

                Some(
                    h_flex()
                        .id(("scm-graph-row", display))
                        .debug_selector({
                            let selector = format!("scm-graph-commit-{}", commit.sha);
                            move || selector
                        })
                        .w_full()
                        .h(px(ROW_HEIGHT))
                        .pr_2()
                        .gap_1()
                        .cursor_pointer()
                        .hover(|row| row.bg(hover))
                        .hoverable_tooltip(move |_window, cx| {
                            cx.new(|cx| {
                                CommitHoverCard::new(
                                    tooltip_sha,
                                    tooltip_refs.clone(),
                                    color,
                                    tooltip_repository.clone(),
                                    stats_cache.clone(),
                                    cx,
                                )
                            })
                            .into()
                        })
                        .when(
                            selected == Some(display) || menu_target == Some(display),
                            |row| row.bg(active),
                        )
                        .child(render_lanes(row, is_head, cx))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_ui(cx)
                                .when(is_head, |label| label.font_weight(FontWeight::SEMIBOLD))
                                .child(label),
                        )
                        .children(refs)
                        .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                            this.graph.update(cx, |graph, cx| {
                                let focus_handle = graph.focus_handle.clone();
                                graph.handle_entry_click(
                                    index,
                                    event,
                                    ScrollStrategy::Nearest,
                                    Some(&focus_handle),
                                    window,
                                    cx,
                                )
                            });
                            this.scroll_to_selected(ScrollStrategy::Nearest, cx);
                        }))
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                                this.graph.update(cx, |graph, cx| {
                                    graph
                                        .handle_entry_secondary_mouse_down(index, event, window, cx)
                                });
                            }),
                        )
                        .into_any_element(),
                )
            })
            .collect()
    }
}

/// A change marker row: the lanes pass straight through and a dashed ring marks
/// the lane of the branch the commits belong to.
fn render_change_row(display: usize, row: &MarkerRow, anchor: &LaneRow, cx: &App) -> AnyElement {
    let marker = row.marker;
    let tooltip = row.tooltip.clone();
    h_flex()
        .id(("scm-graph-change-row", display))
        .w_full()
        .h(px(ROW_HEIGHT))
        .pr_2()
        .gap_1()
        .child(render_change_lanes(anchor, marker.color(), cx))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_ui(cx)
                .child(Label::new(marker.label()).color(Color::Muted)),
        )
        .when(!tooltip.is_empty(), |row| {
            row.tooltip(move |_, cx| Tooltip::simple(tooltip.clone(), cx))
        })
        .into_any_element()
}

/// The lanes of a row that is not a commit. They enter the commit below it, so
/// drawing them straight through keeps every real row's lanes where they were.
fn render_change_lanes(row: &LaneRow, color: LaneColor, cx: &App) -> impl IntoElement {
    let accents = cx.theme().accents().clone();
    let ring_color = accents.color_for_index(color.accent_index());
    let circle_x = row.circle_x();
    let lanes: Vec<(f32, LaneColor)> = row.input_lanes().collect();
    let width = row.width();

    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let at = |x: f32, y: f32| bounds.origin + point(px(x), px(y));
            for (x, lane_color) in lanes {
                let mut builder = PathBuilder::stroke(px(1.));
                builder.move_to(at(x, 0.));
                builder.line_to(at(x, ROW_HEIGHT));
                if let Ok(path) = builder.build() {
                    window.paint_path(path, accents.color_for_index(lane_color.accent_index()));
                }
            }

            let radius = CIRCLE_RADIUS;
            let center = at(circle_x, ROW_HEIGHT / 2.);
            let mut builder = PathBuilder::stroke(px(1.)).dash_array(&[px(2.), px(2.)]);
            builder.move_to(center + point(px(-radius), px(0.)));
            builder.arc_to(
                point(px(radius), px(radius)),
                px(0.),
                false,
                true,
                center + point(px(radius), px(0.)),
            );
            builder.arc_to(
                point(px(radius), px(radius)),
                px(0.),
                false,
                true,
                center + point(px(-radius), px(0.)),
            );
            if let Ok(path) = builder.build() {
                window.paint_path(path, ring_color);
            }
        },
    )
    .flex_none()
    .w(px(width))
    .h(px(ROW_HEIGHT))
}

/// The lanes and the circle of one row, as VS Code's `renderSCMHistoryItemGraph` draws them.
fn render_lanes(row: LaneRow, is_head: bool, cx: &App) -> impl IntoElement {
    let accents = cx.theme().accents().clone();
    let background = cx.theme().colors().panel_background;
    let width = row.width();

    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let at = |x: f32, y: f32| bounds.origin + point(px(x), px(y));
            for (color, segments) in row.paths() {
                let mut builder = PathBuilder::stroke(px(1.));
                for segment in segments {
                    match segment {
                        Segment::Move(x, y) => builder.move_to(at(x, y)),
                        Segment::Line(x, y) => builder.line_to(at(x, y)),
                        Segment::Arc {
                            radius,
                            sweep,
                            x,
                            y,
                        } => builder.arc_to(
                            point(px(radius), px(radius)),
                            px(0.),
                            false,
                            sweep,
                            at(x, y),
                        ),
                    }
                }
                if let Ok(path) = builder.build() {
                    window.paint_path(path, accents.color_for_index(color.accent_index()));
                }
            }

            let color = accents.color_for_index(row.circle_color().accent_index());
            // A circle and its background-colored stroke, as two discs.
            let circle = |radius: f32, stroke: f32, fill: Hsla| {
                [
                    (radius + stroke / 2., background),
                    (radius - stroke / 2., fill),
                ]
            };
            let discs = if is_head {
                [
                    circle(CIRCLE_RADIUS + 3., CIRCLE_STROKE_WIDTH, color),
                    circle(CIRCLE_STROKE_WIDTH, CIRCLE_RADIUS, background),
                ]
                .concat()
            } else if row.parents.len() > 1 {
                [
                    circle(CIRCLE_RADIUS + 2., CIRCLE_STROKE_WIDTH, color),
                    circle(CIRCLE_RADIUS - 1., CIRCLE_STROKE_WIDTH, color),
                ]
                .concat()
            } else {
                circle(CIRCLE_RADIUS + 1., CIRCLE_STROKE_WIDTH, color).to_vec()
            };
            for (radius, color) in discs.into_iter().filter(|(radius, _)| *radius > 0.) {
                let corner = at(row.circle_x() - radius, LANE_WIDTH - radius);
                let size = gpui::size(px(radius * 2.), px(radius * 2.));
                window.paint_quad(
                    gpui::fill(Bounds::new(corner, size), color).corner_radii(px(radius)),
                );
            }
        },
    )
    .flex_none()
    .w(px(width))
    .h(px(ROW_HEIGHT))
}

impl Focusable for SidebarGraph {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.graph.read(cx).focus_handle.clone()
    }
}

impl Render for SidebarGraph {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Starts the loading as well.
        let (_, is_loading) = self
            .graph
            .update(cx, |graph, cx| graph.commit_count_and_loading_state(cx));
        self.sync(cx);

        let graph = self.graph.read(cx);
        let scroll_handle = self.scroll_handle.clone();
        let menu = graph.context_menu.as_ref().map(|menu| {
            deferred(
                anchored()
                    .position(menu.position)
                    .anchor(Anchor::TopLeft)
                    .child(menu.menu.clone()),
            )
            .with_priority(1)
        });
        let count = self.row_map.rows(self.layout.row_count());
        let is_loading = is_loading || (count == 0 && !graph.graph_data.commits.is_empty());

        macro_rules! forward {
            ($element:expr, $($action:ty => $method:ident),* $(,)?) => {
                $element$(.on_action(cx.listener(|this, action: &$action, window, cx| {
                    this.graph.update(cx, |graph, cx| graph.$method(action, window, cx));
                })))*
            };
        }

        let element = div()
            .id("scm-graph-panel")
            .key_context("GitGraph")
            .track_focus(&self.focus_handle(cx))
            .size_full()
            .on_action(cx.listener(|this, action: &SelectFirst, window, cx| {
                this.select_first_entry(action, window, cx);
            }))
            .on_action(cx.listener(|this, action: &SelectPrevious, window, cx| {
                this.select_previous_entry(action, window, cx);
            }))
            .on_action(cx.listener(|this, action: &SelectNext, window, cx| {
                this.select_next_entry(action, window, cx);
            }))
            .on_action(cx.listener(|this, action: &SelectLast, window, cx| {
                this.select_last_entry(action, window, cx);
            }));

        forward!(
            element,
            menu::Confirm => confirm,
            CopyCommitSha => copy_selected_commit_sha,
            CopyCommitTag => copy_selected_commit_tag,
        )
        .on_action(cx.listener(|this, _: &OpenCommitView, window, cx| {
            this.graph
                .update(cx, |graph, cx| graph.open_selected_commit_view(window, cx));
        }))
        .map(|element| {
            if count == 0 {
                let message = if is_loading {
                    "Loading…"
                } else {
                    "No commits"
                };
                element.child(div().p_2().child(Label::new(message).color(Color::Muted)))
            } else {
                element
                    .child(
                        uniform_list("scm-graph", count, cx.processor(Self::render_rows))
                            .size_full()
                            .track_scroll(&scroll_handle),
                    )
                    .vertical_scrollbar_for(&scroll_handle, window, cx)
            }
        })
        .children(menu)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use git::repository::{UpstreamTracking, UpstreamTrackingStatus};

    fn test_oid(value: u8) -> Oid {
        Oid::from_bytes(&[value; 20]).expect("test oid should be valid")
    }

    fn upstream() -> Upstream {
        Upstream {
            ref_name: "refs/remotes/origin/main".into(),
            tracking: UpstreamTracking::Tracked(UpstreamTrackingStatus {
                ahead: 0,
                behind: 0,
            }),
        }
    }

    fn branch(ahead: u32, behind: u32) -> Branch {
        let mut upstream = upstream();
        upstream.tracking = UpstreamTracking::Tracked(UpstreamTrackingStatus { ahead, behind });
        Branch {
            is_head: true,
            ref_name: "refs/heads/main".into(),
            upstream: Some(upstream),
            most_recent_commit: None,
        }
    }

    fn marker(kind: ChangeKind, anchor: usize, count: u32) -> MarkerRow {
        MarkerRow {
            marker: ChangeMarker {
                kind,
                anchor,
                count,
            },
            tooltip: SharedString::default(),
        }
    }

    #[test]
    fn changes_are_marked_only_when_the_branch_is_out_of_sync_with_an_upstream() {
        let head = test_oid(1);
        let tip = test_oid(2);
        let mut commit_index = HashMap::default();
        commit_index.insert(head, 0);
        commit_index.insert(tip, 2);

        assert_eq!(
            change_markers(Some(&branch(2, 1)), Some(head), Some(tip), &commit_index),
            vec![
                ChangeMarker {
                    kind: ChangeKind::Outgoing,
                    anchor: 0,
                    count: 2,
                },
                ChangeMarker {
                    kind: ChangeKind::Incoming,
                    anchor: 2,
                    count: 1,
                },
            ]
        );

        assert!(
            change_markers(Some(&branch(0, 0)), Some(head), Some(tip), &commit_index).is_empty(),
            "an upstream in sync needs no rows"
        );

        let mut no_upstream = branch(2, 1);
        no_upstream.upstream = None;
        assert!(
            change_markers(Some(&no_upstream), Some(head), Some(tip), &commit_index).is_empty(),
            "a branch without an upstream needs no rows"
        );

        let mut gone_upstream = branch(1, 1);
        if let Some(upstream) = gone_upstream.upstream.as_mut() {
            upstream.tracking = UpstreamTracking::Gone;
        }
        assert!(
            change_markers(Some(&gone_upstream), Some(head), Some(tip), &commit_index).is_empty(),
            "a gone upstream needs no rows"
        );

        assert_eq!(
            change_markers(Some(&branch(2, 0)), Some(head), Some(tip), &commit_index).len(),
            1,
            "only an outgoing row when the branch is not behind"
        );
        assert_eq!(
            change_markers(Some(&branch(0, 1)), Some(head), Some(tip), &commit_index).len(),
            1,
            "only an incoming row when the branch is not ahead"
        );
    }

    #[test]
    fn marker_rows_shift_later_commit_rows_without_moving_lanes() {
        let rows = RowMap::new(
            vec![
                marker(ChangeKind::Incoming, 2, 1),
                marker(ChangeKind::Outgoing, 0, 2),
            ],
            4,
        );
        assert_eq!(
            rows.marker_at(0).map(|row| row.marker.kind),
            Some(ChangeKind::Outgoing),
            "the outgoing row sits directly above the first commit"
        );
        assert_eq!(
            rows.marker_at(3).map(|row| row.marker.kind),
            Some(ChangeKind::Incoming),
            "the incoming row sits directly above the third commit"
        );
        assert_eq!(rows.commit_at(0), None, "a marker row is not a commit");
        assert_eq!(rows.commit_at(3), None, "a marker row is not a commit");
        assert_eq!(rows.commit_at(1), Some(0));
        assert_eq!(rows.commit_at(2), Some(1));
        assert_eq!(rows.commit_at(4), Some(2));
        assert_eq!(rows.commit_at(5), Some(3));
        assert_eq!(rows.rows(4), 6);
        assert_eq!(rows.commit_before(6), 4);
    }

    #[test]
    fn selection_scrolling_and_hover_use_the_commit_row_under_the_markers() {
        let rows = RowMap::new(vec![marker(ChangeKind::Incoming, 1, 1)], 3);
        assert_eq!(rows.display_of_commit(0), 0);
        assert_eq!(
            rows.display_of_commit(1),
            2,
            "the commit below the incoming row moved down one row"
        );
        assert_eq!(
            rows.commit_at(rows.display_of_commit(1)),
            Some(1),
            "the selected commit's display row maps back to the same commit"
        );
        assert_eq!(
            rows.marker_at(rows.display_of_commit(1) - 1)
                .map(|row| row.marker.kind),
            Some(ChangeKind::Incoming),
            "keyboard selection from commit 0 goes straight to commit 1"
        );
        assert_eq!(
            rows.commit_at(rows.display_of_commit(1) - 1),
            None,
            "that row is the marker, so it selects nothing"
        );
    }

    #[test]
    fn markers_above_commits_that_are_not_laid_out_are_left_out() {
        let rows = RowMap::new(
            vec![
                marker(ChangeKind::Outgoing, 0, 1),
                marker(ChangeKind::Incoming, 5, 1),
            ],
            3,
        );
        assert_eq!(rows.marker_rows(), 1);
        assert_eq!(rows.rows(3), 4);
    }

    #[test]
    fn the_upstream_tip_falls_back_to_the_loaded_refs() {
        let commits = [InitialGraphCommitData {
            sha: test_oid(2),
            parents: [].into_iter().collect(),
            ref_names: vec!["origin/main".into()],
        }];
        assert_eq!(
            find_upstream_tip(&[], &upstream(), commits.iter()),
            Some(test_oid(2))
        );
        assert_eq!(
            find_upstream_tip(&[], &upstream(), [].iter()),
            None,
            "an upstream that is not loaded has no known tip"
        );
    }

    #[test]
    fn the_upstream_tip_is_searched_only_for_an_out_of_sync_tracked_upstream() {
        assert!(
            !needs_upstream_tip_search(&upstream()),
            "an upstream in sync with the branch needs no search"
        );

        let mut gone = upstream();
        gone.tracking = UpstreamTracking::Gone;
        assert!(!needs_upstream_tip_search(&gone));

        for (ahead, behind) in [(1, 0), (0, 1), (2, 3)] {
            let mut upstream = upstream();
            upstream.tracking = UpstreamTracking::Tracked(UpstreamTrackingStatus { ahead, behind });
            assert!(
                needs_upstream_tip_search(&upstream),
                "a branch {ahead} ahead and {behind} behind needs its upstream tip"
            );
        }
    }

    #[test]
    fn a_change_tooltip_lists_at_most_ten_subject_lines() {
        let output: String = (0..12).map(|index| format!("subject {index}\n")).collect();
        let subjects = commit_subjects(&output);
        assert_eq!(subjects.len(), 10);
        assert_eq!(subjects[0].as_ref(), "subject 0");
        assert_eq!(commit_subjects("one\n\ntwo\n").len(), 2);
    }
}

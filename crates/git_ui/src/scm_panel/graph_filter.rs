//! The GRAPH toolbar's branch filter: which refs the Source Control graph shows.

use std::collections::HashSet;
use std::sync::Arc;

use git::repository::Branch;
use gpui::{Anchor, DismissEvent, Task, WeakEntity, Window};
use picker::{Picker, PickerDelegate};
use serde::{Deserialize, Serialize};
use ui::prelude::*;
use ui::{ListItem, ListItemSpacing, PopoverMenu, Tooltip};

use super::ScmPanel;

/// The choice is kept per repository and saved with the panel's layout.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum GraphFilter {
    #[default]
    All,
    Auto,
    /// Full ref names, e.g. `refs/heads/main` or `refs/tags/v1.0`.
    Refs(Vec<SharedString>),
}

/// Drops refs the repository no longer has. Tags are only checked once their list loaded.
pub(super) fn normalize_refs(
    refs: Vec<SharedString>,
    known_refs: &HashSet<SharedString>,
    known_tag_refs: &HashSet<SharedString>,
    tags_loaded: bool,
) -> Vec<SharedString> {
    let mut kept = Vec::new();
    for ref_name in refs {
        let known = if ref_name.starts_with("refs/tags/") {
            !tags_loaded || known_tag_refs.contains(&ref_name)
        } else {
            known_refs.contains(&ref_name)
        };
        if known && !kept.contains(&ref_name) {
            kept.push(ref_name);
        }
    }
    kept
}

pub(super) fn normalize_filter(
    filter: GraphFilter,
    known_refs: &HashSet<SharedString>,
    known_tag_refs: &HashSet<SharedString>,
    tags_loaded: bool,
) -> GraphFilter {
    match filter {
        GraphFilter::Refs(refs) => {
            let refs = normalize_refs(refs, known_refs, known_tag_refs, tags_loaded);
            if refs.is_empty() {
                GraphFilter::All
            } else {
                GraphFilter::Refs(refs)
            }
        }
        filter => filter,
    }
}

/// The current branch, its upstream, and the remote default branch, in that order.
pub(super) fn auto_ref_names(
    branch: Option<&Branch>,
    default_branch: Option<&str>,
    known_refs: &HashSet<SharedString>,
) -> Vec<SharedString> {
    let mut refs = Vec::new();
    if let Some(branch) = branch {
        push_unique(&mut refs, branch.ref_name.clone());
        if let Some(upstream) = branch.upstream.as_ref()
            && known_refs.contains(&upstream.ref_name)
        {
            push_unique(&mut refs, upstream.ref_name.clone());
        }
    }
    if let Some(default_branch) = default_branch {
        let ref_name: SharedString = if default_branch.starts_with("refs/") {
            default_branch.to_owned().into()
        } else {
            format!("refs/remotes/{default_branch}").into()
        };
        if known_refs.contains(&ref_name) {
            push_unique(&mut refs, ref_name);
        }
    }
    refs
}

fn push_unique(refs: &mut Vec<SharedString>, ref_name: SharedString) {
    if !refs.contains(&ref_name) {
        refs.push(ref_name);
    }
}

pub(super) fn short_ref_name(ref_name: &str) -> SharedString {
    ref_name
        .strip_prefix("refs/heads/")
        .or_else(|| ref_name.strip_prefix("refs/remotes/"))
        .or_else(|| ref_name.strip_prefix("refs/tags/"))
        .unwrap_or(ref_name)
        .to_owned()
        .into()
}

#[derive(Clone)]
pub(super) enum GraphFilterChoice {
    All,
    Auto,
    Ref {
        ref_name: SharedString,
        display: SharedString,
    },
}

impl GraphFilterChoice {
    pub(super) fn display(&self) -> SharedString {
        match self {
            Self::All => "All".into(),
            Self::Auto => "Auto".into(),
            Self::Ref { display, .. } => display.clone(),
        }
    }

    fn is_checked(&self, filter: &GraphFilter) -> bool {
        match (self, filter) {
            (Self::All, GraphFilter::All) | (Self::Auto, GraphFilter::Auto) => true,
            (Self::Ref { ref_name, .. }, GraphFilter::Refs(refs)) => refs.contains(ref_name),
            _ => false,
        }
    }
}

pub(super) fn graph_filter_menu(
    label: SharedString,
    panel: WeakEntity<ScmPanel>,
    filter: GraphFilter,
) -> impl IntoElement {
    PopoverMenu::new("scm-graph-filter")
        .trigger_with_tooltip(
            Button::new("scm-graph-filter-button", label)
                .size(ButtonSize::None)
                .label_size(LabelSize::Small)
                .color(Color::Muted)
                .truncate(true)
                .start_icon(
                    Icon::new(IconName::GitBranch)
                        .size(IconSize::XSmall)
                        .color(Color::Muted),
                ),
            Tooltip::text("Filter Branches and Tags"),
        )
        .menu(move |window, cx| {
            let filter = filter.clone();
            let panel = panel.clone();
            let choices = panel
                .read_with(&*cx, |panel, cx| panel.graph_filter_choices(cx))
                .unwrap_or_default();
            Some(cx.new(|cx| {
                let delegate = GraphFilterDelegate {
                    panel,
                    matches: (0..choices.len()).collect(),
                    choices,
                    filter,
                    selected_index: 0,
                };
                Picker::uniform_list(delegate, window, cx)
                    .popover()
                    .initial_width(rems(18.))
            }))
        })
        .anchor(Anchor::TopLeft)
}

struct GraphFilterDelegate {
    panel: WeakEntity<ScmPanel>,
    choices: Arc<[GraphFilterChoice]>,
    matches: Vec<usize>,
    filter: GraphFilter,
    selected_index: usize,
}

impl GraphFilterDelegate {
    fn choice(&self, index: usize) -> Option<&GraphFilterChoice> {
        self.matches
            .get(index)
            .and_then(|index| self.choices.get(*index))
    }
}

impl PickerDelegate for GraphFilterDelegate {
    type ListItem = ListItem;

    fn name() -> &'static str {
        "scm-graph-filter"
    }

    fn placeholder_text(&self, _window: &mut Window, _cx: &mut App) -> Arc<str> {
        "Filter branches and tags…".into()
    }

    fn match_count(&self) -> usize {
        self.matches.len()
    }

    fn selected_index(&self) -> usize {
        self.selected_index
    }

    fn set_selected_index(
        &mut self,
        index: usize,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) {
        self.selected_index = index;
    }

    fn update_matches(
        &mut self,
        query: String,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        let query = query.to_lowercase();
        self.matches = self
            .choices
            .iter()
            .enumerate()
            .filter(|(_, choice)| {
                query.is_empty() || choice.display().to_lowercase().contains(&query)
            })
            .map(|(index, _)| index)
            .collect();
        self.selected_index = 0;
        Task::ready(())
    }

    fn confirm(&mut self, _secondary: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let Some(choice) = self.choice(self.selected_index).cloned() else {
            return;
        };
        let dismiss = matches!(choice, GraphFilterChoice::All | GraphFilterChoice::Auto);
        let filter = match &choice {
            GraphFilterChoice::All => GraphFilter::All,
            GraphFilterChoice::Auto => GraphFilter::Auto,
            GraphFilterChoice::Ref { ref_name, .. } => {
                let mut refs = match &self.filter {
                    GraphFilter::Refs(refs) => refs.clone(),
                    _ => Vec::new(),
                };
                match refs.iter().position(|existing| existing == ref_name) {
                    Some(index) => {
                        refs.remove(index);
                    }
                    None => refs.push(ref_name.clone()),
                }
                if refs.is_empty() {
                    GraphFilter::All
                } else {
                    GraphFilter::Refs(refs)
                }
            }
        };
        self.filter = self
            .panel
            .update(cx, |panel, cx| panel.apply_graph_filter(filter, cx))
            .unwrap_or_else(|_| self.filter.clone());
        if dismiss {
            self.dismissed(window, cx);
        } else {
            cx.notify();
        }
    }

    fn dismissed(&mut self, _window: &mut Window, cx: &mut Context<Picker<Self>>) {
        cx.emit(DismissEvent);
    }

    fn render_match(
        &self,
        index: usize,
        selected: bool,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) -> Option<Self::ListItem> {
        let choice = self.choice(index)?;
        let check: AnyElement = if choice.is_checked(&self.filter) {
            Icon::new(IconName::Check)
                .size(IconSize::XSmall)
                .color(Color::Accent)
                .into_any_element()
        } else {
            div().w_4().into_any_element()
        };
        let display = choice.display();
        let selector = format!("scm-graph-filter-choice-{display}");
        Some(
            ListItem::new(index)
                .inset(true)
                .spacing(ListItemSpacing::Sparse)
                .toggle_state(selected)
                .start_slot(check)
                .child(
                    div()
                        .debug_selector(move || selector)
                        .child(Label::new(display)),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refs(names: &[&str]) -> Vec<SharedString> {
        names.iter().map(|name| (*name).into()).collect()
    }

    fn set(names: &[&str]) -> HashSet<SharedString> {
        names.iter().map(|name| (*name).into()).collect()
    }

    #[test]
    fn missing_branches_are_dropped_and_an_empty_filter_becomes_all() {
        let known = set(&["refs/heads/main", "refs/heads/feature"]);
        let tags = set(&["refs/tags/v1"]);

        assert_eq!(
            normalize_filter(
                GraphFilter::Refs(refs(&["refs/heads/main", "refs/heads/gone"])),
                &known,
                &tags,
                true,
            ),
            GraphFilter::Refs(refs(&["refs/heads/main"]))
        );
        assert_eq!(
            normalize_filter(
                GraphFilter::Refs(refs(&["refs/heads/gone"])),
                &known,
                &tags,
                true,
            ),
            GraphFilter::All,
            "with no branch left the graph falls back to every branch"
        );
        assert_eq!(
            normalize_filter(GraphFilter::Auto, &known, &tags, true),
            GraphFilter::Auto
        );
    }

    #[test]
    fn tags_are_kept_until_their_list_loaded() {
        let known = set(&["refs/heads/main"]);
        let tags = set(&["refs/tags/v1"]);
        let filter = GraphFilter::Refs(refs(&["refs/tags/v2"]));

        assert_eq!(
            normalize_filter(filter.clone(), &known, &tags, false),
            filter,
            "an unloaded tag list must not drop a saved tag"
        );
        assert_eq!(
            normalize_filter(filter, &known, &tags, true),
            GraphFilter::All,
            "a tag missing from the loaded list is dropped"
        );
    }

    #[test]
    fn auto_lists_the_current_branch_its_upstream_and_the_default_branch() {
        let branch = Branch {
            is_head: true,
            ref_name: "refs/heads/feature".into(),
            upstream: Some(git::repository::Upstream {
                ref_name: "refs/remotes/origin/feature".into(),
                tracking: git::repository::UpstreamTracking::Tracked(
                    git::repository::UpstreamTrackingStatus {
                        ahead: 0,
                        behind: 0,
                    },
                ),
            }),
            most_recent_commit: None,
        };
        let known = set(&[
            "refs/heads/feature",
            "refs/remotes/origin/feature",
            "refs/remotes/origin/main",
        ]);

        assert_eq!(
            auto_ref_names(Some(&branch), Some("origin/main"), &known),
            refs(&[
                "refs/heads/feature",
                "refs/remotes/origin/feature",
                "refs/remotes/origin/main",
            ])
        );

        let without_default = set(&["refs/heads/feature"]);
        assert_eq!(
            auto_ref_names(Some(&branch), Some("origin/main"), &without_default),
            refs(&["refs/heads/feature"]),
            "a default branch that does not exist locally is left out"
        );
    }

    #[test]
    fn ref_names_are_shortened_for_labels() {
        assert_eq!(
            short_ref_name("refs/heads/main"),
            SharedString::from("main")
        );
        assert_eq!(
            short_ref_name("refs/remotes/origin/main"),
            SharedString::from("origin/main")
        );
        assert_eq!(short_ref_name("refs/tags/v1.0"), SharedString::from("v1.0"));
    }
}

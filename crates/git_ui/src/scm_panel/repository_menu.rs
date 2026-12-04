//! The "..." menu on a repository row of the Source Control panel.

use gpui::{Action as _, Anchor, App, Context, WeakEntity, Window};
use project::git_store::RepositoryId;
use ui::{
    ContextMenu, ContextMenuEntry, ContextMenuSubmenu, IconButton, PopoverMenu, Tooltip, prelude::*,
};

use super::RemoteOperation;
use super::changes::{ChangesSection, CommitKind, StashAction};

#[derive(Clone, Copy)]
pub(super) struct RepositoryMenuState {
    pub commands_available: bool,
    pub rebase_in_progress: bool,
    pub undo_disabled: bool,
}

pub(super) fn render(id: RepositoryId, changes: WeakEntity<ChangesSection>) -> impl IntoElement {
    PopoverMenu::new(ElementId::Name(
        format!("scm-repository-menu-{}", id.0).into(),
    ))
    .trigger_with_tooltip(
        IconButton::new(
            ElementId::Name(format!("scm-repository-menu-trigger-{}", id.0).into()),
            IconName::Ellipsis,
        )
        .icon_size(IconSize::XSmall),
        Tooltip::text("More Actions"),
    )
    .menu(move |window, cx| {
        let state = changes
            .upgrade()?
            .update(cx, |changes, cx| changes.repository_menu_state(id, cx))?;
        let changes = changes.clone();
        Some(ContextMenu::build(window, cx, move |menu, window, cx| {
            build(menu, id, changes, state, window, cx)
        }))
    })
    .anchor(Anchor::BottomRight)
}

pub(super) fn build(
    menu: ContextMenu,
    id: RepositoryId,
    changes: WeakEntity<ChangesSection>,
    state: RepositoryMenuState,
    _window: &mut Window,
    _cx: &mut Context<ContextMenu>,
) -> ContextMenu {
    menu.item(remote_entry("Pull", id, &changes, RemoteOperation::Pull))
        .item(remote_entry("Push", id, &changes, RemoteOperation::Push))
        .item(entry("Clone", &changes, false, |_, window, cx| {
            window.dispatch_action(git::Clone.boxed_clone(), cx);
        }))
        .item(entry(
            "Checkout to...",
            &changes,
            false,
            move |this, window, cx| this.checkout_to(id, window, cx),
        ))
        .item(remote_entry("Fetch", id, &changes, RemoteOperation::Fetch))
        .separator()
        .item(submenu("Commit", {
            let changes = changes.clone();
            move |menu, window, cx| build_commit_menu(menu, id, changes.clone(), state, window, cx)
        }))
        .item(submenu("Changes", {
            let changes = changes.clone();
            move |menu, window, cx| build_changes_menu(menu, id, changes.clone(), window, cx)
        }))
        .item(submenu("Pull, Push", {
            let changes = changes.clone();
            move |menu, window, cx| {
                build_pull_push_menu(menu, id, changes.clone(), state, window, cx)
            }
        }))
        .item(submenu("Branch", {
            let changes = changes.clone();
            move |menu, window, cx| build_branch_menu(menu, id, changes.clone(), state, window, cx)
        }))
        .item(submenu("Remote", {
            let changes = changes.clone();
            move |menu, window, cx| build_remote_menu(menu, id, changes.clone(), state, window, cx)
        }))
        .item(submenu("Stash", {
            let changes = changes.clone();
            move |menu, window, cx| build_stash_menu(menu, id, changes.clone(), state, window, cx)
        }))
        .item(submenu("Tags", {
            let changes = changes.clone();
            move |menu, window, cx| build_tags_menu(menu, id, changes.clone(), state, window, cx)
        }))
        .item(submenu("Worktrees", {
            let changes = changes.clone();
            move |menu, window, cx| {
                build_worktrees_menu(menu, id, changes.clone(), state, window, cx)
            }
        }))
        .separator()
        .item(entry(
            "Show Commit Graph",
            &changes,
            false,
            move |this, window, cx| this.show_commit_graph(id, window, cx),
        ))
}

/// A submenu whose trigger is the built-in row but carries a selector, so the
/// click tests can open it with a real click like the user does.
fn submenu(
    label: &'static str,
    builder: impl Fn(ContextMenu, &mut Window, &mut Context<ContextMenu>) -> ContextMenu + 'static,
) -> ContextMenuSubmenu {
    ContextMenuSubmenu::new(label, builder).custom_trigger(move |_window, _cx| {
        h_flex()
            .w_full()
            .gap_2()
            .justify_between()
            .debug_selector(move || format!("scm-repository-submenu-{label}"))
            .child(
                h_flex()
                    .gap_1p5()
                    .child(Label::new(label).color(Color::Default)),
            )
            .child(
                Icon::new(IconName::ChevronRight)
                    .size(IconSize::Small)
                    .color(Color::Muted),
            )
            .into_any_element()
    })
}

pub(super) fn build_commit_menu(
    menu: ContextMenu,
    id: RepositoryId,
    changes: WeakEntity<ChangesSection>,
    state: RepositoryMenuState,
    _window: &mut Window,
    _cx: &mut Context<ContextMenu>,
) -> ContextMenu {
    let commit_entry = |label: &'static str, kind: CommitKind| {
        entry(label, &changes, false, move |this, window, cx| {
            this.commit(id, kind, window, cx)
        })
    };
    menu.item(commit_entry("Commit", CommitKind::COMMIT))
        .item(commit_entry("Commit Staged", CommitKind::STAGED))
        .item(commit_entry("Commit All", CommitKind::ALL))
        .item(entry(
            "Undo Last Commit",
            &changes,
            state.undo_disabled,
            move |this, window, cx| this.undo_last_commit(id, window, cx),
        ))
        .item(entry(
            "Abort Rebase",
            &changes,
            !state.rebase_in_progress,
            move |this, window, cx| this.abort_rebase(id, window, cx),
        ))
        .separator()
        .item(commit_entry("Commit (Amend)", CommitKind::COMMIT_AMEND))
        .item(commit_entry(
            "Commit Staged (Amend)",
            CommitKind::STAGED_AMEND,
        ))
        .item(commit_entry("Commit All (Amend)", CommitKind::ALL_AMEND))
        .separator()
        .item(commit_entry(
            "Commit (Signed Off)",
            CommitKind::COMMIT_SIGNED_OFF,
        ))
        .item(commit_entry(
            "Commit Staged (Signed Off)",
            CommitKind::STAGED_SIGNED_OFF,
        ))
        .item(commit_entry(
            "Commit All (Signed Off)",
            CommitKind::ALL_SIGNED_OFF,
        ))
}

pub(super) fn build_changes_menu(
    menu: ContextMenu,
    id: RepositoryId,
    changes: WeakEntity<ChangesSection>,
    _window: &mut Window,
    _cx: &mut Context<ContextMenu>,
) -> ContextMenu {
    menu.item(entry(
        "Stage All Changes",
        &changes,
        false,
        move |this, _window, cx| this.set_all_staged_for(id, true, cx),
    ))
    .item(entry(
        "Unstage All Changes",
        &changes,
        false,
        move |this, _window, cx| this.set_all_staged_for(id, false, cx),
    ))
    .item(entry(
        "Discard All Changes",
        &changes,
        false,
        move |this, window, cx| this.discard_all_changes(id, window, cx),
    ))
    .separator()
    .item(entry(
        "Copy Changes (Patch)",
        &changes,
        false,
        move |this, _window, cx| this.copy_changes_patch(id, cx),
    ))
}

pub(super) fn build_pull_push_menu(
    menu: ContextMenu,
    id: RepositoryId,
    changes: WeakEntity<ChangesSection>,
    state: RepositoryMenuState,
    _window: &mut Window,
    _cx: &mut Context<ContextMenu>,
) -> ContextMenu {
    menu.item(entry("Sync", &changes, false, move |this, window, cx| {
        this.sync_repository(id, window, cx)
    }))
    .separator()
    .item(remote_entry("Pull", id, &changes, RemoteOperation::Pull))
    .item(remote_entry(
        "Pull (Rebase)",
        id,
        &changes,
        RemoteOperation::PullRebase,
    ))
    .item(entry(
        "Pull from...",
        &changes,
        false,
        move |this, window, cx| this.pull_from(id, window, cx),
    ))
    .separator()
    .item(remote_entry("Push", id, &changes, RemoteOperation::Push))
    .item(entry(
        "Push to...",
        &changes,
        false,
        move |this, window, cx| this.push_to(id, window, cx),
    ))
    .separator()
    .item(remote_entry(
        "Fetch",
        id,
        &changes,
        RemoteOperation::FetchDefault,
    ))
    .item(entry(
        "Fetch (Prune)",
        &changes,
        !state.commands_available,
        move |this, _window, cx| this.fetch_prune(id, cx),
    ))
    .item(entry(
        "Fetch From All Remotes",
        &changes,
        false,
        move |this, window, cx| this.fetch_all_remotes(id, window, cx),
    ))
}

pub(super) fn build_branch_menu(
    menu: ContextMenu,
    id: RepositoryId,
    changes: WeakEntity<ChangesSection>,
    state: RepositoryMenuState,
    _window: &mut Window,
    _cx: &mut Context<ContextMenu>,
) -> ContextMenu {
    menu.item(entry(
        "Merge...",
        &changes,
        !state.commands_available,
        move |this, window, cx| this.merge_branch(id, window, cx),
    ))
    .item(entry(
        "Rebase Branch...",
        &changes,
        !state.commands_available,
        move |this, window, cx| this.rebase_branch(id, window, cx),
    ))
    .separator()
    .item(entry(
        "Create Branch...",
        &changes,
        false,
        move |this, window, cx| this.create_branch(id, window, cx),
    ))
    .item(entry(
        "Create Branch From...",
        &changes,
        false,
        move |this, window, cx| this.create_branch_from(id, window, cx),
    ))
    .separator()
    .item(entry(
        "Rename Branch...",
        &changes,
        false,
        move |this, window, cx| this.rename_branch(id, window, cx),
    ))
    .item(entry(
        "Delete Branch...",
        &changes,
        false,
        move |this, window, cx| this.delete_branch(id, window, cx),
    ))
    .item(entry(
        "Delete Remote Branch...",
        &changes,
        !state.commands_available,
        move |this, window, cx| this.delete_remote_branch(id, window, cx),
    ))
    .separator()
    .item(entry(
        "Publish Branch...",
        &changes,
        false,
        move |this, window, cx| this.publish_branch(id, window, cx),
    ))
}

pub(super) fn build_remote_menu(
    menu: ContextMenu,
    id: RepositoryId,
    changes: WeakEntity<ChangesSection>,
    _state: RepositoryMenuState,
    _window: &mut Window,
    _cx: &mut Context<ContextMenu>,
) -> ContextMenu {
    menu.item(entry(
        "Add Remote...",
        &changes,
        false,
        move |this, window, cx| this.add_remote(id, window, cx),
    ))
    .item(entry(
        "Remove Remote",
        &changes,
        false,
        move |this, window, cx| this.remove_remote(id, window, cx),
    ))
}

pub(super) fn build_stash_menu(
    menu: ContextMenu,
    id: RepositoryId,
    changes: WeakEntity<ChangesSection>,
    state: RepositoryMenuState,
    _window: &mut Window,
    _cx: &mut Context<ContextMenu>,
) -> ContextMenu {
    menu.item(entry("Stash", &changes, false, move |this, window, cx| {
        this.stash_changes(id, false, window, cx)
    }))
    .item(entry(
        "Stash (Include Untracked)",
        &changes,
        false,
        move |this, window, cx| this.stash_changes(id, true, window, cx),
    ))
    .item(entry(
        "Stash Staged",
        &changes,
        false,
        move |this, window, cx| this.stash_staged_changes(id, window, cx),
    ))
    .separator()
    .item(entry(
        "Apply Latest Stash",
        &changes,
        false,
        move |this, window, cx| this.apply_latest_stash(id, window, cx),
    ))
    .item(entry(
        "Apply Stash...",
        &changes,
        false,
        move |this, window, cx| this.choose_stash(id, StashAction::Apply, window, cx),
    ))
    .separator()
    .item(entry(
        "Pop Latest Stash",
        &changes,
        false,
        move |this, window, cx| this.pop_latest_stash(id, window, cx),
    ))
    .item(entry(
        "Pop Stash...",
        &changes,
        false,
        move |this, window, cx| this.choose_stash(id, StashAction::Pop, window, cx),
    ))
    .separator()
    .item(entry(
        "Drop Stash...",
        &changes,
        false,
        move |this, window, cx| this.choose_stash(id, StashAction::Drop, window, cx),
    ))
    .item(entry(
        "Drop All Stashes...",
        &changes,
        !state.commands_available,
        move |this, window, cx| this.drop_all_stashes(id, window, cx),
    ))
    .separator()
    .item(entry(
        "View Stash...",
        &changes,
        false,
        move |this, window, cx| this.choose_stash(id, StashAction::View, window, cx),
    ))
}

pub(super) fn build_tags_menu(
    menu: ContextMenu,
    id: RepositoryId,
    changes: WeakEntity<ChangesSection>,
    state: RepositoryMenuState,
    _window: &mut Window,
    _cx: &mut Context<ContextMenu>,
) -> ContextMenu {
    menu.item(entry(
        "Create Tag...",
        &changes,
        false,
        move |this, window, cx| this.create_tag(id, window, cx),
    ))
    .item(entry(
        "Delete Tag...",
        &changes,
        !state.commands_available,
        move |this, window, cx| this.delete_tag(id, window, cx),
    ))
    .item(entry(
        "Delete Remote Tag...",
        &changes,
        !state.commands_available,
        move |this, window, cx| this.delete_remote_tag(id, window, cx),
    ))
}

pub(super) fn build_worktrees_menu(
    menu: ContextMenu,
    id: RepositoryId,
    changes: WeakEntity<ChangesSection>,
    _state: RepositoryMenuState,
    _window: &mut Window,
    _cx: &mut Context<ContextMenu>,
) -> ContextMenu {
    menu.item(entry(
        "Delete Worktree",
        &changes,
        false,
        move |this, window, cx| this.delete_worktree(id, window, cx),
    ))
}

fn remote_entry(
    label: &'static str,
    id: RepositoryId,
    changes: &WeakEntity<ChangesSection>,
    operation: RemoteOperation,
) -> ContextMenuEntry {
    entry(label, changes, false, move |this, window, cx| {
        this.run_remote_operation_for(id, operation, window, cx)
    })
}

fn entry(
    label: &'static str,
    changes: &WeakEntity<ChangesSection>,
    disabled: bool,
    run: impl Fn(&mut ChangesSection, &mut Window, &mut Context<ChangesSection>) + 'static,
) -> ContextMenuEntry {
    ContextMenuEntry::new(label)
        .disabled(disabled)
        .handler(action(changes.clone(), run))
}

fn action(
    changes: WeakEntity<ChangesSection>,
    run: impl Fn(&mut ChangesSection, &mut Window, &mut Context<ChangesSection>) + 'static,
) -> impl Fn(&mut Window, &mut App) {
    move |window, cx| {
        if let Some(changes) = changes.upgrade() {
            changes.update(cx, |changes, cx| run(changes, window, cx));
        }
    }
}

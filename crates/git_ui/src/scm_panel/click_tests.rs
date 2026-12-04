//! Clicks every control of the Source Control panel with simulated mouse
//! events, then checks the result against git or against what the panel shows.

use super::super::ScmPanel;
use super::super::graph_filter::GraphFilter;
use super::super::settings::CodeGitPanelSettings;
use super::*;
use crate::commit_view::CommitView;
use crate::git_graph::GitGraph;
use crate::unstaged_diff::UnstagedDiff;
use ::settings::{CodeGitPanelSortBy, PixelSetting, Settings as _, SettingsStore, StatusStyle};
use editor::Editor;
use git::status::{FileStatus, StatusCode};
use gpui::{
    Bounds, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, Pixels, TestAppContext, point, px,
};
use std::time::Duration;
use workspace::dock::{Panel as _, PanelSizeState};

/// The unit tests do not start the app, so the global hosting provider
/// registry is empty. This provider gives the hover card its GitHub link.
pub(super) struct TestGithubProvider;

impl git::GitHostingProvider for TestGithubProvider {
    fn name(&self) -> String {
        "GitHub".to_owned()
    }

    fn base_url(&self) -> url::Url {
        url::Url::parse("https://github.com").expect("the base URL should parse")
    }

    fn build_commit_permalink(
        &self,
        remote: &git::ParsedGitRemote,
        params: git::BuildCommitPermalinkParams,
    ) -> url::Url {
        url::Url::parse(&format!(
            "https://github.com/{}/{}/commit/{}",
            remote.owner, remote.repo, params.sha
        ))
        .expect("the commit URL should parse")
    }

    fn build_permalink(
        &self,
        remote: git::ParsedGitRemote,
        params: git::BuildPermalinkParams,
    ) -> url::Url {
        url::Url::parse(&format!(
            "https://github.com/{}/{}/blob/{}/{}",
            remote.owner, remote.repo, params.sha, params.path
        ))
        .expect("the file URL should parse")
    }

    fn supports_avatars(&self) -> bool {
        false
    }

    fn format_line_number(&self, line: u32) -> String {
        format!("#L{line}")
    }

    fn format_line_numbers(&self, start: u32, end: u32) -> String {
        format!("#L{start}-L{end}")
    }

    fn parse_remote_url(&self, url: &str) -> Option<git::ParsedGitRemote> {
        let rest = url.strip_prefix("https://github.com/")?;
        let rest = rest.strip_suffix(".git").unwrap_or(rest);
        let (owner, repo) = rest.split_once('/')?;
        Some(git::ParsedGitRemote {
            owner: owner.into(),
            repo: repo.into(),
        })
    }
}

pub(super) fn register_github_provider(fixture: &mut RealGitFixture) {
    fixture.cx.update(|_window, cx| {
        git::GitHostingProviderRegistry::default_global(cx)
            .register_hosting_provider(std::sync::Arc::new(TestGithubProvider));
    });
}

/// Every control selector, including menu labels. The last test checks that
/// each one is clicked somewhere in this file.
const ALL_CONTROLS: &[&str] = &[
    "scm-changes-collapse",
    "scm-view-toggle",
    "scm-review-branch",
    "scm-collapse-all",
    "scm-changes-menu-trigger",
    "MENU_ITEM-View & Sort",
    "MENU_ITEM-Repositories",
    "MENU_ITEM-repo",
    "MENU_ITEM-View as List",
    "MENU_ITEM-View as Tree",
    "MENU_ITEM-Sort Changes by Name",
    "MENU_ITEM-Sort Changes by Path",
    "MENU_ITEM-Sort Changes by Status",
    "MENU_ITEM-Refresh All",
    "MENU_ITEM-Fetch All",
    "scm-repository-toggle",
    "scm-branch-button",
    "scm-sync",
    "scm-stash",
    "scm-show-in-graph",
    "scm-commit-check",
    "scm-refresh",
    "scm-commit-message",
    "scm-commit-button",
    "scm-commit-chevron",
    "MENU_ITEM-Commit",
    "MENU_ITEM-Commit (Amend)",
    "MENU_ITEM-Commit & Push",
    "scm-stage-all-changes",
    "scm-stage-all-staged",
    "scm-discard-all-changes",
    "scm-folder-row-src",
    "scm-stage-folder-src",
    "scm-discard-folder-src",
    "scm-file-row-tracked.txt",
    "scm-open-file-tracked.txt",
    "scm-discard-file-tracked.txt",
    "scm-stage-file-tracked.txt",
    "MENU_ITEM-Open File",
    "MENU_ITEM-Open Diff",
    "MENU_ITEM-Stage Changes",
    "MENU_ITEM-Unstage Changes",
    "MENU_ITEM-Discard Changes",
    "MENU_ITEM-Copy Path",
    "scm-graph-collapse",
    "scm-graph-repository-button",
    "MENU_ITEM-work",
    "scm-graph-filter-button",
    "scm-graph-filter-choice-Auto",
    "scm-graph-filter-choice-All",
    "scm-graph-head",
    "scm-graph-fetch",
    "scm-graph-pull",
    "scm-graph-push",
    "scm-graph-refresh",
    "scm-divider-handle",
    "scm-graph-commit-",
    "MENU_ITEM-Copy SHA",
    "scm-graph-hover-copy-sha",
    "scm-graph-hover-open-on-host",
    // The repository row's "..." menu and its submenus.
    "scm-repository-menu-trigger",
    "scm-repository-submenu-Commit",
    "scm-repository-submenu-Changes",
    "scm-repository-submenu-Pull, Push",
    "scm-repository-submenu-Branch",
    "scm-repository-submenu-Remote",
    "scm-repository-submenu-Stash",
    "scm-repository-submenu-Tags",
    "scm-repository-submenu-Worktrees",
    "MENU_ITEM-Pull",
    "MENU_ITEM-Push",
    "MENU_ITEM-Clone",
    "MENU_ITEM-Checkout to...",
    "MENU_ITEM-Fetch",
    "MENU_ITEM-Commit Staged",
    "MENU_ITEM-Commit All",
    "MENU_ITEM-Undo Last Commit",
    "MENU_ITEM-Abort Rebase",
    "MENU_ITEM-Commit Staged (Amend)",
    "MENU_ITEM-Commit All (Amend)",
    "MENU_ITEM-Commit (Signed Off)",
    "MENU_ITEM-Commit Staged (Signed Off)",
    "MENU_ITEM-Commit All (Signed Off)",
    "MENU_ITEM-Stage All Changes",
    "MENU_ITEM-Unstage All Changes",
    "MENU_ITEM-Discard All Changes",
    "MENU_ITEM-Copy Changes (Patch)",
    "MENU_ITEM-Sync",
    "MENU_ITEM-Pull (Rebase)",
    "MENU_ITEM-Pull from...",
    "MENU_ITEM-Push to...",
    "MENU_ITEM-Fetch (Prune)",
    "MENU_ITEM-Fetch From All Remotes",
    "MENU_ITEM-Merge...",
    "MENU_ITEM-Rebase Branch...",
    "MENU_ITEM-Create Branch...",
    "MENU_ITEM-Create Branch From...",
    "MENU_ITEM-Rename Branch...",
    "MENU_ITEM-Delete Branch...",
    "MENU_ITEM-Delete Remote Branch...",
    "MENU_ITEM-Publish Branch...",
    "MENU_ITEM-Add Remote...",
    "MENU_ITEM-Remove Remote",
    "MENU_ITEM-Stash",
    "MENU_ITEM-Stash (Include Untracked)",
    "MENU_ITEM-Stash Staged",
    "MENU_ITEM-Apply Latest Stash",
    "MENU_ITEM-Apply Stash...",
    "MENU_ITEM-Pop Latest Stash",
    "MENU_ITEM-Pop Stash...",
    "MENU_ITEM-Drop Stash...",
    "MENU_ITEM-Drop All Stashes...",
    "MENU_ITEM-View Stash...",
    "MENU_ITEM-Create Tag...",
    "MENU_ITEM-Delete Tag...",
    "MENU_ITEM-Delete Remote Tag...",
    "MENU_ITEM-Delete Worktree",
    "MENU_ITEM-Show Commit Graph",
];

pub(super) fn leak(selector: String) -> &'static str {
    Box::leak(selector.into_boxed_str())
}

fn draw_frames(fixture: &mut RealGitFixture, frames: usize) {
    for _ in 0..frames {
        fixture.cx.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
        fixture.cx.run_until_parked();
    }
}

pub(super) fn maybe_bounds(
    fixture: &mut RealGitFixture,
    selector: &'static str,
) -> Option<Bounds<Pixels>> {
    fixture.cx.debug_bounds(selector)
}

fn bounds_of(fixture: &mut RealGitFixture, selector: &'static str) -> Bounds<Pixels> {
    maybe_bounds(fixture, selector)
        .unwrap_or_else(|| panic!("no drawn control for selector {selector}"))
}

/// Like `RealGitFixture::wait_until`, for checks that must draw the panel and
/// therefore need mutable access to the fixture.
async fn wait_for_control(
    fixture: &mut RealGitFixture,
    description: &str,
    mut done: impl FnMut(&mut RealGitFixture) -> bool,
) {
    for _ in 0..WAIT_ATTEMPTS {
        if done(fixture) {
            return;
        }
        fixture.cx.background_executor.timer(WAIT_INTERVAL).await;
        fixture.cx.run_until_parked();
        fixture.draw();
    }
    panic!("timed out waiting for {description}");
}

fn click_at(fixture: &mut RealGitFixture, selector: &'static str, x_fraction: f32) {
    fixture.draw();
    let bounds = bounds_of(fixture, selector);
    let position = point(
        bounds.origin.x + bounds.size.width * x_fraction,
        bounds.center().y,
    );
    fixture.cx.simulate_click(position, Modifiers::default());
    fixture.cx.run_until_parked();
    fixture.draw();
}

pub(super) fn click_control(fixture: &mut RealGitFixture, selector: &'static str) {
    click_at(fixture, selector, 0.5);
}

/// Hovers the control's row first, because some buttons only appear on hover.
pub(super) fn click_hover_control(fixture: &mut RealGitFixture, selector: &'static str) {
    fixture.draw();
    let position = bounds_of(fixture, selector).center();
    fixture
        .cx
        .simulate_mouse_move(position, None, Modifiers::default());
    draw_frames(fixture, 1);
    click_control(fixture, selector);
}

fn double_click_control(fixture: &mut RealGitFixture, selector: &'static str) {
    let position = bounds_of(fixture, selector).center();
    fixture.cx.simulate_event(MouseDownEvent {
        position,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
        click_count: 2,
        first_mouse: false,
    });
    fixture.cx.simulate_event(MouseUpEvent {
        position,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
        click_count: 2,
    });
    fixture.cx.run_until_parked();
    fixture.draw();
}

fn right_click(fixture: &mut RealGitFixture, selector: &'static str) {
    fixture.draw();
    let position = bounds_of(fixture, selector).center();
    fixture
        .cx
        .simulate_mouse_down(position, MouseButton::Right, Modifiers::default());
    draw_frames(fixture, 3);
}

pub(super) fn open_menu(fixture: &mut RealGitFixture, trigger: &'static str) {
    click_control(fixture, trigger);
    draw_frames(fixture, 3);
}

pub(super) fn click_menu_entry(fixture: &mut RealGitFixture, label: &str) {
    draw_frames(fixture, 3);
    let selector = leak(format!("MENU_ITEM-{label}"));
    let position = bounds_of(fixture, selector).center();
    fixture.cx.simulate_click(position, Modifiers::default());
    fixture.cx.run_until_parked();
    fixture.draw();
}

fn click_filter_choice(fixture: &mut RealGitFixture, label: &str) {
    draw_frames(fixture, 3);
    let selector = leak(format!("scm-graph-filter-choice-{label}"));
    let position = bounds_of(fixture, selector).center();
    fixture.cx.simulate_click(position, Modifiers::default());
    fixture.cx.run_until_parked();
    draw_frames(fixture, 2);
}

/// Opens the first submenu of the focused menu with the keyboard: a submenu
/// trigger has no debug selector of its own.
fn open_first_submenu(fixture: &mut RealGitFixture) {
    fixture.cx.dispatch_action(menu::SelectFirst);
    fixture.cx.run_until_parked();
    fixture.cx.dispatch_action(menu::Confirm);
    draw_frames(fixture, 3);
}

fn cancel_menu(fixture: &mut RealGitFixture) {
    fixture.cx.dispatch_action(menu::Cancel);
    draw_frames(fixture, 2);
}

/// Opens the "..." menu on the repository row.
pub(super) fn open_repository_menu(fixture: &mut RealGitFixture) {
    // Clicking the trigger toggles the popover, so make sure a menu left open
    // by an earlier step is closed rather than closing the one being opened.
    draw_frames(fixture, 2);
    if maybe_bounds(fixture, "MENU_ITEM-Pull").is_some() {
        cancel_menu(fixture);
    }
    click_hover_control(fixture, "scm-repository-menu-trigger");
    draw_frames(fixture, 3);
    assert!(
        maybe_bounds(fixture, "MENU_ITEM-Pull").is_some(),
        "clicking the repository row button should open its menu"
    );
}

/// Opens one submenu of the already open repository menu with a click on its
/// trigger.
pub(super) fn open_repository_submenu(fixture: &mut RealGitFixture, selector: &'static str) {
    draw_frames(fixture, 2);
    let position = bounds_of(fixture, selector).center();
    fixture.cx.simulate_click(position, Modifiers::default());
    fixture.cx.run_until_parked();
    draw_frames(fixture, 3);
}

/// Answers the waiting question with Cancel, so nothing changes.
async fn cancel_question(fixture: &mut RealGitFixture) {
    fixture.wait_for_prompt().await;
    fixture.answer("Cancel");
    fixture.cx.run_until_parked();
    fixture.draw();
}

/// Answers the waiting question with its confirming button.
async fn answer_question(fixture: &mut RealGitFixture, button: &str) {
    fixture.wait_for_prompt().await;
    fixture.answer(button);
    fixture.cx.run_until_parked();
    fixture.draw();
}

/// Dismisses the open modal with Escape and waits for it to close.
async fn cancel_modal(fixture: &mut RealGitFixture) {
    fixture.cx.dispatch_action(menu::Cancel);
    fixture.cx.run_until_parked();
    for _ in 0..WAIT_ATTEMPTS {
        fixture.draw();
        if !fixture.any_modal_open() {
            return;
        }
        fixture.cx.background_executor.timer(WAIT_INTERVAL).await;
        fixture.cx.run_until_parked();
    }
    panic!("the modal should close on Escape");
}

fn graph_item_count(fixture: &RealGitFixture) -> usize {
    let workspace = fixture.workspace();
    fixture
        .cx
        .read(|cx| workspace.read(cx).items_of_type::<GitGraph>(cx).count())
}

fn clipboard_text(fixture: &RealGitFixture) -> Option<String> {
    fixture
        .cx
        .read_from_clipboard()
        .and_then(|item| item.text())
}

/// Puts a modified tracked file back to the committed contents.
async fn reset_tracked_file(fixture: &mut RealGitFixture, path: &'static str) {
    fixture.wait_for_idle_repository().await;
    fixture.git(&["checkout", "--", path]);
    fixture.rescan().await;
    fixture
        .wait_until("the restored file", move |fixture| {
            fixture.cached_status(path).is_none()
        })
        .await;
}

/// Shows the commit's hover card and waits until it stops growing. Its stats
/// row arrives from an async git command, and GPUI drops a click whose element
/// moves between press and release, so the caller must not click too early.
pub(super) async fn show_graph_hover_card(fixture: &mut RealGitFixture, row: &'static str) {
    let panel = bounds_of(fixture, "scm-panel");
    fixture.cx.simulate_mouse_move(
        point(panel.origin.x + px(4.), panel.origin.y + px(4.)),
        None,
        Modifiers::default(),
    );
    draw_frames(fixture, 1);
    fixture
        .cx
        .executor()
        .advance_clock(Duration::from_millis(600));
    fixture.cx.run_until_parked();
    draw_frames(fixture, 2);
    let position = bounds_of(fixture, row).center();
    fixture
        .cx
        .simulate_mouse_move(position, None, Modifiers::default());
    draw_frames(fixture, 1);
    fixture
        .cx
        .executor()
        .advance_clock(Duration::from_millis(600));
    fixture.cx.run_until_parked();
    draw_frames(fixture, 3);

    let stats_jobs = fixture.finished_jobs("commit stats");
    fixture
        .wait_until("the hover card's stats", move |fixture| {
            fixture.finished_jobs("commit stats") > stats_jobs
                || (fixture.unfinished_jobs("commit stats") == 0 && fixture.repository_is_idle())
        })
        .await;
    draw_frames(fixture, 2);
}

fn click_graph_row(fixture: &mut RealGitFixture, sha: &str) {
    let selector = leak(format!("scm-graph-commit-{sha}"));
    click_control(fixture, selector);
}

fn selected_commit(fixture: &RealGitFixture) -> Option<git::Oid> {
    let graph = fixture.graph().expect("the panel should show a graph");
    fixture.cx.read(|cx| graph.read(cx).selected_commit(cx))
}

pub(super) fn head_oid(fixture: &mut RealGitFixture) -> git::Oid {
    let sha = fixture
        .head_sha()
        .expect("the repository should have a HEAD");
    sha.parse().expect("HEAD should be an oid")
}

fn editor_count(fixture: &RealGitFixture) -> usize {
    let workspace = fixture.workspace();
    fixture
        .cx
        .read(|cx| workspace.read(cx).items_of_type::<Editor>(cx).count())
}

fn active_is<T: 'static>(fixture: &RealGitFixture) -> bool {
    let workspace = fixture.workspace();
    fixture
        .cx
        .read(|cx| workspace.read(cx).active_item_as::<T>(cx).is_some())
}

fn unstaged_diffs(fixture: &RealGitFixture) -> usize {
    let workspace = fixture.workspace();
    fixture
        .cx
        .read(|cx| workspace.read(cx).items_of_type::<UnstagedDiff>(cx).count())
}

fn scan_id(fixture: &RealGitFixture) -> u64 {
    fixture.cx.read(|cx| fixture.repository.read(cx).scan_id)
}

fn message_text(fixture: &RealGitFixture) -> Option<String> {
    fixture.cx.read(|cx| {
        fixture
            .repository
            .read(cx)
            .commit_message_buffer()
            .map(|buffer| buffer.read(cx).text())
    })
}

async fn replace_message(fixture: &mut RealGitFixture, message: &str) {
    wait_for_control(fixture, "the commit message box", |fixture| {
        maybe_bounds(fixture, "scm-commit-message").is_some()
    })
    .await;
    for _ in 0..5 {
        // Click the padding of the box: that focuses the editor through the
        // box's own click handler, which is more reliable than the inner area.
        click_at(fixture, "scm-commit-message", 0.02);
        fixture.cx.dispatch_action(editor::actions::SelectAll);
        fixture.cx.run_until_parked();
        fixture.cx.simulate_input(message);
        fixture.cx.run_until_parked();
        fixture.draw();
        if message_text(fixture).as_deref() == Some(message) {
            return;
        }
        fixture.cx.background_executor.timer(WAIT_INTERVAL).await;
    }
    panic!(
        "typing into the commit box left {:?}, wanted {message:?}",
        message_text(fixture)
    );
}

async fn stage_with_git(fixture: &mut RealGitFixture, file: &str, contents: &str) {
    fixture.wait_for_idle_repository().await;
    write_file(&fixture.root, file, contents);
    fixture.git(&["add", file]);
    fixture.rescan().await;
    let expected = FileStatus::index(StatusCode::Modified);
    fixture
        .wait_until("the staged change", move |fixture| {
            fixture.cached_status(file) == Some(expected)
        })
        .await;
}

async fn modify_with_git(fixture: &mut RealGitFixture, file: &str, contents: &str) {
    fixture.wait_for_idle_repository().await;
    write_file(&fixture.root, file, contents);
    fixture.rescan().await;
    let expected = FileStatus::worktree(StatusCode::Modified);
    fixture
        .wait_until("the unstaged change", move |fixture| {
            fixture.cached_status(file) == Some(expected)
        })
        .await;
}

fn load_default_keymap(fixture: &mut RealGitFixture) {
    fixture.cx.update(|_window, cx| {
        cx.bind_keys(
            ::settings::KeymapFile::load_asset_allow_partial_failure(
                ::settings::DEFAULT_KEYMAP_PATH,
                cx,
            )
            .expect("the default keymap should load"),
        );
    });
}

fn set_user_settings(
    fixture: &mut RealGitFixture,
    update: impl FnOnce(&mut ::settings::SettingsContent),
) {
    fixture.cx.update_global(|store: &mut SettingsStore, cx| {
        store.update_user_settings(cx, update);
    });
    fixture.cx.run_until_parked();
    fixture.draw();
}

#[gpui::test]
async fn test_changes_header_controls_click(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(
        cx,
        "repo",
        &[("tracked.txt", "base\n"), ("src/lib.rs", "lib\n")],
    )
    .await;
    modify_with_git(&mut fixture, "tracked.txt", "changed\n").await;
    modify_with_git(&mut fixture, "src/lib.rs", "changed\n").await;
    fixture.show_panel().await;
    fixture.draw();
    assert!(maybe_bounds(&mut fixture, "scm-file-row-tracked.txt").is_some());

    click_control(&mut fixture, "scm-changes-collapse");
    assert!(
        maybe_bounds(&mut fixture, "scm-file-row-tracked.txt").is_none(),
        "collapsing CHANGES should hide its rows"
    );
    click_control(&mut fixture, "scm-changes-collapse");
    assert!(maybe_bounds(&mut fixture, "scm-file-row-tracked.txt").is_some());

    click_control(&mut fixture, "scm-view-toggle");
    wait_for_control(&mut fixture, "the tree view", |fixture| {
        maybe_bounds(fixture, "scm-folder-row-src").is_some()
    })
    .await;
    click_control(&mut fixture, "scm-view-toggle");
    wait_for_control(&mut fixture, "the list view", |fixture| {
        maybe_bounds(fixture, "scm-folder-row-src").is_none()
    })
    .await;

    click_control(&mut fixture, "scm-collapse-all");
    wait_for_control(&mut fixture, "all repositories collapsed", |fixture| {
        maybe_bounds(fixture, "scm-file-row-tracked.txt").is_none()
    })
    .await;
    click_control(&mut fixture, "scm-repository-toggle");
    wait_for_control(&mut fixture, "the repository expanded", |fixture| {
        maybe_bounds(fixture, "scm-file-row-tracked.txt").is_some()
    })
    .await;
}

#[gpui::test]
async fn test_review_branch_button_opens_the_branch_diff(cx: &mut TestAppContext) {
    let mut fixture = setup_remote_repository(cx, &[("tracked.txt", "base\n")]).await;
    commit_with_git(&mut fixture, "main-only.txt", "main\n", "main work").await;
    fixture.show_panel().await;

    click_control(&mut fixture, "scm-review-branch");
    let (_, files) = fixture.wait_for_diff_files(1).await;
    assert_eq!(files, vec!["main-only.txt".to_owned()]);
}

#[gpui::test]
async fn test_changes_menu_entries_click(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(
        cx,
        "repo",
        &[
            ("tracked.txt", "base\n"),
            ("src/a.txt", "a\n"),
            ("src/b.txt", "b\n"),
        ],
    )
    .await;
    modify_with_git(&mut fixture, "tracked.txt", "changed\n").await;
    modify_with_git(&mut fixture, "src/a.txt", "changed\n").await;
    fixture.show_panel().await;

    open_menu(&mut fixture, "scm-changes-menu-trigger");
    open_first_submenu(&mut fixture);
    assert!(
        maybe_bounds(&mut fixture, "MENU_ITEM-View as List").is_some(),
        "the View & Sort submenu should open"
    );
    open_first_submenu(&mut fixture);
    click_menu_entry(&mut fixture, "repo");
    cancel_menu(&mut fixture);

    open_menu(&mut fixture, "scm-changes-menu-trigger");
    open_first_submenu(&mut fixture);
    click_menu_entry(&mut fixture, "View as Tree");
    fixture
        .wait_until("the tree view setting", |fixture| {
            fixture
                .cx
                .read(|cx| CodeGitPanelSettings::get_global(cx).tree_view)
        })
        .await;
    assert!(maybe_bounds(&mut fixture, "scm-folder-row-src").is_some());

    open_menu(&mut fixture, "scm-changes-menu-trigger");
    open_first_submenu(&mut fixture);
    click_menu_entry(&mut fixture, "View as List");
    fixture
        .wait_until("the list view setting", |fixture| {
            !fixture
                .cx
                .read(|cx| CodeGitPanelSettings::get_global(cx).tree_view)
        })
        .await;

    open_menu(&mut fixture, "scm-changes-menu-trigger");
    open_first_submenu(&mut fixture);
    click_menu_entry(&mut fixture, "Sort Changes by Name");
    fixture
        .wait_until("the name sort setting", |fixture| {
            fixture
                .cx
                .read(|cx| CodeGitPanelSettings::get_global(cx).sort_by)
                == CodeGitPanelSortBy::Name
        })
        .await;
    open_menu(&mut fixture, "scm-changes-menu-trigger");
    open_first_submenu(&mut fixture);
    click_menu_entry(&mut fixture, "Sort Changes by Path");
    fixture
        .wait_until("the path sort setting", |fixture| {
            fixture
                .cx
                .read(|cx| CodeGitPanelSettings::get_global(cx).sort_by)
                == CodeGitPanelSortBy::Path
        })
        .await;
    open_menu(&mut fixture, "scm-changes-menu-trigger");
    open_first_submenu(&mut fixture);
    click_menu_entry(&mut fixture, "Sort Changes by Status");
    fixture
        .wait_until("the status sort setting", |fixture| {
            fixture
                .cx
                .read(|cx| CodeGitPanelSettings::get_global(cx).sort_by)
                == CodeGitPanelSortBy::Status
        })
        .await;

    let before = scan_id(&fixture);
    open_menu(&mut fixture, "scm-changes-menu-trigger");
    click_menu_entry(&mut fixture, "Refresh All");
    fixture
        .wait_until("the repository scan", move |fixture| {
            scan_id(fixture) > before
        })
        .await;
}

#[gpui::test]
async fn test_changes_menu_fetch_all_clicks(cx: &mut TestAppContext) {
    let mut fixture = setup_remote_repository(cx, &[("tracked.txt", "base\n")]).await;
    fixture.show_panel().await;

    open_menu(&mut fixture, "scm-changes-menu-trigger");
    click_menu_entry(&mut fixture, "Fetch All");
    fixture.wait_for_new_finished_job("fetch").await;
}

#[gpui::test]
async fn test_commit_box_typing_and_cmd_enter(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    stage_with_git(&mut fixture, "tracked.txt", "staged\n").await;
    fixture.show_panel().await;

    load_default_keymap(&mut fixture);
    replace_message(&mut fixture, "typed").await;
    assert_eq!(message_text(&fixture).as_deref(), Some("typed"));

    // Cmd+Enter is the commit keybinding of the commit editor.
    fixture.cx.simulate_keystrokes("cmd-enter");
    fixture
        .wait_until("the typed commit", |fixture| {
            fixture.git(&["log", "-1", "--format=%s"]) == "typed"
        })
        .await;
}

#[gpui::test]
async fn test_commit_button_and_dropdown_entries_click(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    fixture.show_panel().await;

    stage_with_git(&mut fixture, "tracked.txt", "button\n").await;
    replace_message(&mut fixture, "button commit").await;
    click_control(&mut fixture, "scm-commit-button");
    fixture
        .wait_until("the button commit", |fixture| {
            fixture.git(&["log", "-1", "--format=%s"]) == "button commit"
        })
        .await;

    stage_with_git(&mut fixture, "tracked.txt", "menu\n").await;
    replace_message(&mut fixture, "menu commit").await;
    open_menu(&mut fixture, "scm-commit-chevron");
    click_menu_entry(&mut fixture, "Commit");
    fixture
        .wait_until("the menu commit", |fixture| {
            fixture.git(&["log", "-1", "--format=%s"]) == "menu commit"
        })
        .await;

    replace_message(&mut fixture, "amended").await;
    open_menu(&mut fixture, "scm-commit-chevron");
    click_menu_entry(&mut fixture, "Commit (Amend)");
    fixture.wait_for_prompt().await;
    fixture.answer("Amend Commit");
    fixture
        .wait_until("the amended commit", |fixture| {
            fixture.git(&["log", "-1", "--format=%s"]) == "amended"
        })
        .await;
}

#[gpui::test]
async fn test_commit_and_push_entry_clicks(cx: &mut TestAppContext) {
    let mut fixture = setup_remote_repository(cx, &[("tracked.txt", "base\n")]).await;
    fixture.show_panel().await;
    fixture
        .wait_until("the tracked upstream", |fixture| {
            fixture.tracking().is_some()
        })
        .await;

    stage_with_git(&mut fixture, "tracked.txt", "push\n").await;
    fixture.set_message("push commit").await;
    open_menu(&mut fixture, "scm-commit-chevron");
    click_menu_entry(&mut fixture, "Commit & Push");
    fixture
        .wait_until("the pushed commit", |fixture| {
            fixture.git(&["log", "-1", "--format=%s"]) == "push commit"
        })
        .await;
    fixture.wait_for_new_finished_job("push").await;
    let head = fixture.git(&["rev-parse", "HEAD"]);
    let remote = fixture.remote.clone();
    wait_for_control(&mut fixture, "the remote commit", move |_fixture| {
        bare_branch_sha(&remote, "main").as_deref() == Some(head.as_str())
    })
    .await;
}

#[gpui::test]
async fn test_repository_row_controls_click(cx: &mut TestAppContext) {
    let mut fixture = setup_remote_repository(cx, &[("tracked.txt", "base\n")]).await;
    modify_with_git(&mut fixture, "tracked.txt", "changed\n").await;
    fixture.show_panel().await;
    fixture
        .wait_until("the tracked upstream", |fixture| {
            fixture.tracking().is_some()
        })
        .await;
    assert!(maybe_bounds(&mut fixture, "scm-file-row-tracked.txt").is_some());

    click_control(&mut fixture, "scm-repository-toggle");
    assert!(
        maybe_bounds(&mut fixture, "scm-file-row-tracked.txt").is_none(),
        "the repository should collapse"
    );
    click_control(&mut fixture, "scm-repository-toggle");
    assert!(maybe_bounds(&mut fixture, "scm-file-row-tracked.txt").is_some());

    let before_focus = fixture.cx.update(|window, cx| window.focused(cx));
    click_control(&mut fixture, "scm-branch-button");
    draw_frames(&mut fixture, 3);
    let after_focus = fixture.cx.update(|window, cx| window.focused(cx));
    assert_ne!(
        before_focus, after_focus,
        "the branch picker should take focus when it opens"
    );
    cancel_menu(&mut fixture);

    click_control(&mut fixture, "scm-sync");
    fixture.wait_for_new_finished_job("push").await;

    click_control(&mut fixture, "scm-stash");
    fixture.wait_for_prompt().await;
    fixture.answer("Cancel");
    fixture.cx.run_until_parked();
    assert_eq!(
        fixture.cached_status("tracked.txt"),
        Some(FileStatus::worktree(StatusCode::Modified)),
        "Cancel should leave the change alone"
    );
    click_control(&mut fixture, "scm-stash");
    fixture.wait_for_prompt().await;
    fixture.answer("Stash");
    fixture
        .wait_until("the stash", |fixture| fixture.cached_stash_count() == 1)
        .await;

    click_control(&mut fixture, "scm-graph-collapse");
    click_control(&mut fixture, "scm-show-in-graph");
    let id = fixture.id();
    let panel = fixture.panel.clone();
    let (collapsed, picked) = fixture.cx.read(|cx| {
        let panel = panel.read(cx);
        (panel.graph_collapsed, panel.picked_repository)
    });
    assert!(!collapsed, "Show in Graph should expand the graph");
    assert_eq!(picked, Some(id));

    let before = scan_id(&fixture);
    click_control(&mut fixture, "scm-refresh");
    fixture
        .wait_until("the refreshed repository", move |fixture| {
            scan_id(fixture) > before
        })
        .await;

    stage_with_git(&mut fixture, "tracked.txt", "committed\n").await;
    replace_message(&mut fixture, "row commit").await;
    click_control(&mut fixture, "scm-commit-check");
    fixture
        .wait_until("the row commit", |fixture| {
            fixture.git(&["log", "-1", "--format=%s"]) == "row commit"
        })
        .await;
}

#[gpui::test]
async fn test_file_row_controls_click(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    modify_with_git(&mut fixture, "tracked.txt", "changed\n").await;
    fixture.show_panel().await;
    // The rows rebuild runs after a short delay, so the row is not drawn as
    // soon as the status changes.
    wait_for_control(&mut fixture, "the file row", |fixture| {
        maybe_bounds(fixture, "scm-file-row-tracked.txt").is_some()
    })
    .await;

    click_control(&mut fixture, "scm-file-row-tracked.txt");
    fixture
        .wait_until("the diff tab", |fixture| {
            unstaged_diffs(fixture) == 1 && active_is::<UnstagedDiff>(fixture)
        })
        .await;

    let before = editor_count(&fixture);
    click_hover_control(&mut fixture, "scm-open-file-tracked.txt");
    fixture
        .wait_until("the file tab", move |fixture| {
            editor_count(fixture) > before && active_is::<Editor>(fixture)
        })
        .await;

    click_hover_control(&mut fixture, "scm-stage-file-tracked.txt");
    fixture
        .wait_until("the staged file", |fixture| {
            fixture.cached_status("tracked.txt") == Some(FileStatus::index(StatusCode::Modified))
        })
        .await;
    click_hover_control(&mut fixture, "scm-stage-file-tracked.txt");
    fixture
        .wait_until("the unstaged file", |fixture| {
            fixture.cached_status("tracked.txt") == Some(FileStatus::worktree(StatusCode::Modified))
        })
        .await;

    wait_for_control(&mut fixture, "the discard button", |fixture| {
        maybe_bounds(fixture, "scm-discard-file-tracked.txt").is_some()
    })
    .await;
    click_hover_control(&mut fixture, "scm-discard-file-tracked.txt");
    fixture.wait_for_prompt().await;
    fixture.answer("Cancel");
    fixture.cx.run_until_parked();
    assert_eq!(read_file(&fixture.root, "tracked.txt"), "changed\n");
    click_hover_control(&mut fixture, "scm-discard-file-tracked.txt");
    fixture.wait_for_prompt().await;
    fixture.answer("Discard");
    fixture
        .wait_until("the discarded file", |fixture| {
            read_file(&fixture.root, "tracked.txt") == "base\n"
        })
        .await;

    modify_with_git(&mut fixture, "tracked.txt", "changed\n").await;
    wait_for_control(&mut fixture, "the file row", |fixture| {
        maybe_bounds(fixture, "scm-file-row-tracked.txt").is_some()
    })
    .await;
    right_click(&mut fixture, "scm-file-row-tracked.txt");
    click_menu_entry(&mut fixture, "Open File");
    fixture
        .wait_until("the file tab", |fixture| active_is::<Editor>(fixture))
        .await;

    right_click(&mut fixture, "scm-file-row-tracked.txt");
    click_menu_entry(&mut fixture, "Open Diff");
    fixture
        .wait_until("the diff tab", |fixture| active_is::<UnstagedDiff>(fixture))
        .await;

    right_click(&mut fixture, "scm-file-row-tracked.txt");
    click_menu_entry(&mut fixture, "Stage Changes");
    fixture
        .wait_until("the staged file", |fixture| {
            fixture.cached_status("tracked.txt") == Some(FileStatus::index(StatusCode::Modified))
        })
        .await;
    wait_for_control(&mut fixture, "the staged group", |fixture| {
        maybe_bounds(fixture, "scm-stage-all-staged").is_some()
    })
    .await;
    wait_for_control(&mut fixture, "the file row", |fixture| {
        maybe_bounds(fixture, "scm-file-row-tracked.txt").is_some()
    })
    .await;

    right_click(&mut fixture, "scm-file-row-tracked.txt");
    click_menu_entry(&mut fixture, "Unstage Changes");
    fixture
        .wait_until("the unstaged file", |fixture| {
            fixture.cached_status("tracked.txt") == Some(FileStatus::worktree(StatusCode::Modified))
        })
        .await;
    wait_for_control(&mut fixture, "the discard button", |fixture| {
        maybe_bounds(fixture, "scm-discard-file-tracked.txt").is_some()
    })
    .await;

    right_click(&mut fixture, "scm-file-row-tracked.txt");
    click_menu_entry(&mut fixture, "Copy Path");
    let copied = fixture
        .cx
        .read_from_clipboard()
        .and_then(|item| item.text());
    let expected = fixture.root.join("tracked.txt");
    assert_eq!(
        copied,
        Some(expected.to_string_lossy().into_owned()),
        "Copy Path should copy the absolute path"
    );

    right_click(&mut fixture, "scm-file-row-tracked.txt");
    click_menu_entry(&mut fixture, "Discard Changes");
    fixture.wait_for_prompt().await;
    fixture.answer("Discard");
    fixture
        .wait_until("the discarded file", |fixture| {
            read_file(&fixture.root, "tracked.txt") == "base\n"
        })
        .await;
}

#[gpui::test]
async fn test_folder_and_group_controls_click(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(
        cx,
        "repo",
        &[
            ("tracked.txt", "base\n"),
            ("src/a.txt", "a\n"),
            ("src/b.txt", "b\n"),
        ],
    )
    .await;
    modify_with_git(&mut fixture, "tracked.txt", "changed\n").await;
    fixture.wait_for_idle_repository().await;
    fixture.git(&["add", "tracked.txt"]);
    fixture.rescan().await;
    fixture
        .wait_until("the staged tracked file", |fixture| {
            fixture.cached_status("tracked.txt") == Some(FileStatus::index(StatusCode::Modified))
        })
        .await;
    modify_with_git(&mut fixture, "src/a.txt", "changed\n").await;
    modify_with_git(&mut fixture, "src/b.txt", "changed\n").await;
    fixture.show_panel().await;
    set_user_settings(&mut fixture, |settings| {
        settings.code_git_panel.get_or_insert_default().tree_view = Some(true);
    });
    wait_for_control(&mut fixture, "the tree view", |fixture| {
        maybe_bounds(fixture, "scm-folder-row-src").is_some()
    })
    .await;

    click_control(&mut fixture, "scm-folder-row-src");
    wait_for_control(&mut fixture, "the collapsed folder", |fixture| {
        maybe_bounds(fixture, "scm-file-row-src/a.txt").is_none()
    })
    .await;
    click_control(&mut fixture, "scm-folder-row-src");
    wait_for_control(&mut fixture, "the expanded folder", |fixture| {
        maybe_bounds(fixture, "scm-file-row-src/a.txt").is_some()
    })
    .await;

    click_hover_control(&mut fixture, "scm-stage-folder-src");
    let staged = FileStatus::index(StatusCode::Modified);
    fixture
        .wait_until("the staged folder", move |fixture| {
            fixture.cached_status("src/a.txt") == Some(staged)
                && fixture.cached_status("src/b.txt") == Some(staged)
        })
        .await;
    wait_for_control(&mut fixture, "the rebuilt folder rows", |fixture| {
        maybe_bounds(fixture, "scm-stage-all-changes").is_none()
    })
    .await;
    click_hover_control(&mut fixture, "scm-stage-folder-src");
    let unstaged = FileStatus::worktree(StatusCode::Modified);
    fixture
        .wait_until("the unstaged folder", move |fixture| {
            fixture.cached_status("src/a.txt") == Some(unstaged)
                && fixture.cached_status("src/b.txt") == Some(unstaged)
        })
        .await;

    wait_for_control(&mut fixture, "the folder discard button", |fixture| {
        maybe_bounds(fixture, "scm-discard-folder-src").is_some()
    })
    .await;
    click_hover_control(&mut fixture, "scm-discard-folder-src");
    fixture.wait_for_prompt().await;
    fixture.answer("Cancel");
    fixture.cx.run_until_parked();
    assert_eq!(read_file(&fixture.root, "src/a.txt"), "changed\n");
    click_hover_control(&mut fixture, "scm-discard-folder-src");
    fixture.wait_for_prompt().await;
    fixture.answer("Discard");
    fixture
        .wait_until("the discarded folder", |fixture| {
            read_file(&fixture.root, "src/a.txt") == "a\n"
                && read_file(&fixture.root, "src/b.txt") == "b\n"
        })
        .await;

    modify_with_git(&mut fixture, "src/a.txt", "changed\n").await;
    modify_with_git(&mut fixture, "src/b.txt", "changed\n").await;
    wait_for_control(&mut fixture, "the stage all button", |fixture| {
        maybe_bounds(fixture, "scm-stage-all-changes").is_some()
    })
    .await;
    click_control(&mut fixture, "scm-stage-all-changes");
    fixture
        .wait_until("all changes staged", |fixture| {
            fixture.cached_status("src/a.txt") == Some(FileStatus::index(StatusCode::Modified))
                && fixture.cached_status("src/b.txt")
                    == Some(FileStatus::index(StatusCode::Modified))
        })
        .await;
    wait_for_control(&mut fixture, "the unstage all button", |fixture| {
        maybe_bounds(fixture, "scm-stage-all-staged").is_some()
    })
    .await;
    click_control(&mut fixture, "scm-stage-all-staged");
    fixture
        .wait_until("all changes unstaged", |fixture| {
            fixture.cached_status("src/a.txt") == Some(FileStatus::worktree(StatusCode::Modified))
                && fixture.cached_status("src/b.txt")
                    == Some(FileStatus::worktree(StatusCode::Modified))
        })
        .await;

    wait_for_control(&mut fixture, "the discard all button", |fixture| {
        maybe_bounds(fixture, "scm-discard-all-changes").is_some()
    })
    .await;
    click_control(&mut fixture, "scm-discard-all-changes");
    fixture.wait_for_prompt().await;
    fixture.answer("Cancel");
    fixture.cx.run_until_parked();
    assert_eq!(read_file(&fixture.root, "src/a.txt"), "changed\n");
    click_control(&mut fixture, "scm-discard-all-changes");
    fixture.wait_for_prompt().await;
    fixture.answer("Discard");
    fixture
        .wait_until("all changes discarded", |fixture| {
            read_file(&fixture.root, "tracked.txt") == "base\n"
                && read_file(&fixture.root, "src/a.txt") == "a\n"
                && read_file(&fixture.root, "src/b.txt") == "b\n"
        })
        .await;

    set_user_settings(&mut fixture, |settings| {
        settings.code_git_panel.get_or_insert_default().tree_view = Some(false);
    });
}

#[gpui::test]
async fn test_graph_header_controls_click(cx: &mut TestAppContext) {
    let mut fixture = setup_remote_repository(cx, &[("tracked.txt", "base\n")]).await;
    fixture.show_panel().await;
    fixture
        .wait_until("the graph log", |fixture| fixture.graph_has_loaded())
        .await;
    let head = head_oid(&mut fixture);
    let head_selector = leak(format!("scm-graph-commit-{head}"));
    wait_for_control(&mut fixture, "the head row", |fixture| {
        maybe_bounds(fixture, head_selector).is_some()
    })
    .await;

    click_control(&mut fixture, "scm-graph-collapse");
    assert!(
        maybe_bounds(&mut fixture, head_selector).is_none(),
        "collapsing GRAPH should hide its rows"
    );
    click_control(&mut fixture, "scm-graph-collapse");
    wait_for_control(&mut fixture, "the graph row", |fixture| {
        maybe_bounds(fixture, head_selector).is_some()
    })
    .await;

    let id = fixture.id();
    open_menu(&mut fixture, "scm-graph-repository-button");
    click_menu_entry(&mut fixture, "work");
    let picked = fixture
        .cx
        .read(|cx| fixture.panel.read(cx).picked_repository);
    assert_eq!(
        picked,
        Some(id),
        "the repository picker should pick the entry"
    );

    let auto = fixture.cx.read(|cx| {
        fixture
            .panel
            .read(cx)
            .graph_filters
            .values()
            .any(|filter| *filter == GraphFilter::Auto)
    });
    assert!(!auto);
    click_control(&mut fixture, "scm-graph-filter-button");
    click_filter_choice(&mut fixture, "Auto");
    wait_for_control(&mut fixture, "the Auto filter", |fixture| {
        fixture.cx.read(|cx| {
            fixture
                .panel
                .read(cx)
                .graph_filters
                .values()
                .any(|filter| *filter == GraphFilter::Auto)
        })
    })
    .await;
    click_control(&mut fixture, "scm-graph-filter-button");
    click_filter_choice(&mut fixture, "All");
    wait_for_control(&mut fixture, "the All filter", |fixture| {
        fixture.cx.read(|cx| {
            fixture
                .panel
                .read(cx)
                .graph_filters
                .values()
                .any(|filter| *filter == GraphFilter::All)
        })
    })
    .await;

    click_control(&mut fixture, "scm-graph-head");
    wait_for_control(&mut fixture, "the selected HEAD", move |fixture| {
        selected_commit(fixture) == Some(head)
    })
    .await;

    click_control(&mut fixture, "scm-graph-fetch");
    fixture.wait_for_new_finished_job("fetch").await;
    click_control(&mut fixture, "scm-graph-pull");
    fixture.wait_for_new_finished_job("pull").await;
    click_control(&mut fixture, "scm-graph-push");
    fixture.wait_for_new_finished_job("push").await;
    click_control(&mut fixture, "scm-graph-refresh");
    wait_for_control(&mut fixture, "the refreshed graph", |fixture| {
        fixture.graph_has_loaded() && maybe_bounds(fixture, head_selector).is_some()
    })
    .await;
}

#[gpui::test]
async fn test_divider_drag_and_double_click(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    fixture.show_panel().await;
    fixture.draw();

    let before = fixture
        .cx
        .read(|cx| fixture.panel.read(cx).changes_fraction);
    let handle = bounds_of(&mut fixture, "scm-divider-handle").center();
    let below = point(handle.x, handle.y + px(60.));
    let partly = point(handle.x, handle.y + px(30.));
    fixture
        .cx
        .simulate_mouse_down(handle, MouseButton::Left, Modifiers::default());
    fixture
        .cx
        .simulate_mouse_move(partly, Some(MouseButton::Left), Modifiers::default());
    fixture
        .cx
        .simulate_mouse_move(below, Some(MouseButton::Left), Modifiers::default());
    fixture
        .cx
        .simulate_mouse_up(below, MouseButton::Left, Modifiers::default());
    draw_frames(&mut fixture, 2);
    let dragged = fixture
        .cx
        .read(|cx| fixture.panel.read(cx).changes_fraction);
    assert!(
        dragged > before,
        "dragging the divider down should grow CHANGES: {before} -> {dragged}"
    );

    double_click_control(&mut fixture, "scm-divider-handle");
    let reset = fixture
        .cx
        .read(|cx| fixture.panel.read(cx).changes_fraction);
    assert!(
        (reset - super::super::DEFAULT_CHANGES_FRACTION).abs() < 0.001,
        "double-clicking the divider should reset the split: {reset}"
    );
}

#[gpui::test]
async fn test_graph_row_click_double_click_and_context_menu(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    fixture.show_panel().await;
    fixture
        .wait_until("the graph log", |fixture| fixture.graph_has_loaded())
        .await;
    let head = head_oid(&mut fixture);
    let head_text = head.to_string();
    let row = leak(format!("scm-graph-commit-{head_text}"));
    wait_for_control(&mut fixture, "the head row", |fixture| {
        maybe_bounds(fixture, row).is_some()
    })
    .await;
    click_graph_row(&mut fixture, &head_text);
    wait_for_control(&mut fixture, "the selected HEAD", move |fixture| {
        selected_commit(fixture) == Some(head)
    })
    .await;

    double_click_control(&mut fixture, row);
    fixture
        .wait_until("the commit view", |fixture| {
            active_is::<CommitView>(fixture)
        })
        .await;

    right_click(&mut fixture, row);
    click_menu_entry(&mut fixture, "Copy SHA");
    let copied = fixture
        .cx
        .read_from_clipboard()
        .and_then(|item| item.text());
    assert_eq!(
        copied,
        Some(head_text.clone()),
        "the row menu should copy the commit SHA"
    );
}

#[gpui::test]
async fn test_graph_hover_card_controls_click(cx: &mut TestAppContext) {
    let mut fixture = setup_remote_repository(cx, &[("tracked.txt", "base\n")]).await;
    fixture.wait_for_idle_repository().await;
    fixture.git(&[
        "remote",
        "set-url",
        "origin",
        "https://github.com/test/repo.git",
    ]);
    fixture.rescan().await;
    register_github_provider(&mut fixture);
    fixture.show_panel().await;
    fixture
        .wait_until("the graph log", |fixture| fixture.graph_has_loaded())
        .await;
    wait_for_control(&mut fixture, "the GitHub remote", |fixture| {
        fixture.cx.read(|cx| {
            fixture
                .repository
                .read(cx)
                .default_remote_url()
                .is_some_and(|url| url.contains("github.com"))
        })
    })
    .await;
    let head = head_oid(&mut fixture);
    let row = leak(format!("scm-graph-commit-{head}"));
    wait_for_control(&mut fixture, "the head row", |fixture| {
        maybe_bounds(fixture, row).is_some()
    })
    .await;

    show_graph_hover_card(&mut fixture, row).await;
    assert!(
        maybe_bounds(&mut fixture, "scm-graph-hover-copy-sha").is_some(),
        "resting on a row should show its card"
    );

    click_hover_control(&mut fixture, "scm-graph-hover-copy-sha");
    let copied = fixture
        .cx
        .read_from_clipboard()
        .and_then(|item| item.text());
    assert_eq!(
        copied,
        Some(head.to_string()),
        "the card copies the full SHA"
    );
}

#[gpui::test]
async fn test_graph_hover_card_open_on_host_clicks(cx: &mut TestAppContext) {
    let mut fixture = setup_remote_repository(cx, &[("tracked.txt", "base\n")]).await;
    fixture.wait_for_idle_repository().await;
    fixture.git(&[
        "remote",
        "set-url",
        "origin",
        "https://github.com/test/repo.git",
    ]);
    fixture.rescan().await;
    register_github_provider(&mut fixture);
    fixture.show_panel().await;
    fixture
        .wait_until("the graph log", |fixture| fixture.graph_has_loaded())
        .await;
    wait_for_control(&mut fixture, "the GitHub remote", |fixture| {
        fixture.cx.read(|cx| {
            fixture
                .repository
                .read(cx)
                .default_remote_url()
                .is_some_and(|url| url.contains("github.com"))
        })
    })
    .await;
    let head = head_oid(&mut fixture);
    let row = leak(format!("scm-graph-commit-{head}"));
    wait_for_control(&mut fixture, "the head row", |fixture| {
        maybe_bounds(fixture, row).is_some()
    })
    .await;

    for _ in 0..2 {
        show_graph_hover_card(&mut fixture, row).await;
        click_hover_control(&mut fixture, "scm-graph-hover-open-on-host");
        if fixture.cx.opened_url().is_some() {
            break;
        }
    }
    let opened = fixture.cx.opened_url();
    assert!(
        opened
            .as_deref()
            .is_some_and(|url| url.contains(&head.to_string())),
        "Open on GitHub should open the commit URL, got {opened:?}"
    );
}

#[gpui::test]
async fn test_panel_settings_change_the_panel(cx: &mut TestAppContext) {
    let mut fixture =
        setup_real_repository(cx, "repo", &[("tracked.txt", "base\n"), ("x/z.txt", "z\n")]).await;
    fixture.wait_for_idle_repository().await;
    write_file(&fixture.root, "y/a.txt", "a\n");
    std::fs::remove_file(fixture.root.join("x/z.txt")).expect("the test should delete the file");
    modify_with_git(&mut fixture, "tracked.txt", "changed\n").await;
    fixture.rescan().await;
    fixture
        .wait_until("the untracked file", |fixture| {
            fixture
                .cached_status("y/a.txt")
                .is_some_and(|status| status.is_untracked())
        })
        .await;
    fixture.show_panel().await;
    fixture.draw();

    let panel = fixture.panel.clone();
    let icon = fixture
        .cx
        .update(|window, cx| panel.read(cx).icon(window, cx));
    assert!(icon.is_some(), "the panel button is on by default");
    set_user_settings(&mut fixture, |settings| {
        settings.code_git_panel.get_or_insert_default().button = Some(false);
    });
    let icon = fixture
        .cx
        .update(|window, cx| panel.read(cx).icon(window, cx));
    assert!(icon.is_none(), "the button setting should hide the icon");
    set_user_settings(&mut fixture, |settings| {
        settings.code_git_panel.get_or_insert_default().button = Some(true);
    });

    let starts_open = fixture
        .cx
        .update(|window, cx| panel.read(cx).starts_open(window, cx));
    assert!(!starts_open);
    set_user_settings(&mut fixture, |settings| {
        settings.code_git_panel.get_or_insert_default().starts_open = Some(true);
    });
    assert!(
        fixture
            .cx
            .update(|window, cx| panel.read(cx).starts_open(window, cx))
    );

    let default_width = fixture
        .cx
        .update(|window, cx| panel.read(cx).default_size(window, cx));
    assert_eq!(default_width, px(360.));
    set_user_settings(&mut fixture, |settings| {
        settings
            .code_git_panel
            .get_or_insert_default()
            .default_width = Some(PixelSetting(420.0));
    });
    let default_width = fixture
        .cx
        .update(|window, cx| panel.read(cx).default_size(window, cx));
    assert_eq!(default_width, px(420.));

    set_user_settings(&mut fixture, |settings| {
        settings.code_git_panel.get_or_insert_default().dock =
            Some(::settings::DockPosition::Right);
    });
    let position = fixture
        .cx
        .update(|window, cx| panel.read(cx).position(window, cx));
    assert_eq!(position, workspace::dock::DockPosition::Right);

    set_user_settings(&mut fixture, |settings| {
        settings.code_git_panel.get_or_insert_default().status_style = Some(StatusStyle::Icon);
    });
    wait_for_control(&mut fixture, "the status icon", |fixture| {
        maybe_bounds(fixture, "scm-status-icon-tracked.txt").is_some()
            && maybe_bounds(fixture, "scm-status-label-tracked.txt").is_none()
    })
    .await;
    set_user_settings(&mut fixture, |settings| {
        settings.code_git_panel.get_or_insert_default().status_style =
            Some(StatusStyle::LabelColor);
    });
    wait_for_control(&mut fixture, "the status label", |fixture| {
        maybe_bounds(fixture, "scm-status-label-tracked.txt").is_some()
            && maybe_bounds(fixture, "scm-status-icon-tracked.txt").is_none()
    })
    .await;

    set_user_settings(&mut fixture, |settings| {
        settings.code_git_panel.get_or_insert_default().tree_view = Some(true);
    });
    wait_for_control(&mut fixture, "the tree view", |fixture| {
        maybe_bounds(fixture, "scm-folder-row-x").is_some()
    })
    .await;
    set_user_settings(&mut fixture, |settings| {
        settings.code_git_panel.get_or_insert_default().tree_view = Some(false);
    });
    wait_for_control(&mut fixture, "the list view", |fixture| {
        maybe_bounds(fixture, "scm-folder-row-x").is_none()
    })
    .await;

    wait_for_control(&mut fixture, "both sorted rows", |fixture| {
        maybe_bounds(fixture, "scm-file-row-y/a.txt").is_some()
            && maybe_bounds(fixture, "scm-file-row-x/z.txt").is_some()
    })
    .await;
    set_user_settings(&mut fixture, |settings| {
        settings.code_git_panel.get_or_insert_default().sort_by = Some(CodeGitPanelSortBy::Name);
    });
    wait_for_control(&mut fixture, "the name order", |fixture| {
        match (
            maybe_bounds(fixture, "scm-file-row-y/a.txt"),
            maybe_bounds(fixture, "scm-file-row-x/z.txt"),
        ) {
            (Some(first), Some(second)) => first.origin.y < second.origin.y,
            _ => false,
        }
    })
    .await;
    set_user_settings(&mut fixture, |settings| {
        settings.code_git_panel.get_or_insert_default().sort_by = Some(CodeGitPanelSortBy::Path);
    });
    wait_for_control(&mut fixture, "the path order", |fixture| {
        match (
            maybe_bounds(fixture, "scm-file-row-x/z.txt"),
            maybe_bounds(fixture, "scm-file-row-y/a.txt"),
        ) {
            (Some(first), Some(second)) => first.origin.y < second.origin.y,
            _ => false,
        }
    })
    .await;
    set_user_settings(&mut fixture, |settings| {
        settings.code_git_panel.get_or_insert_default().sort_by = Some(CodeGitPanelSortBy::Status);
    });
    wait_for_control(&mut fixture, "the status order", |fixture| {
        match (
            maybe_bounds(fixture, "scm-file-row-x/z.txt"),
            maybe_bounds(fixture, "scm-file-row-y/a.txt"),
        ) {
            (Some(first), Some(second)) => first.origin.y < second.origin.y,
            _ => false,
        }
    })
    .await;
}

#[gpui::test]
async fn test_repository_menu_top_level_entries_click(cx: &mut TestAppContext) {
    let mut fixture = setup_remote_repository(cx, &[("tracked.txt", "base\n")]).await;
    fixture.show_panel().await;
    fixture
        .wait_until("the tracked upstream", |fixture| {
            fixture.tracking().is_some()
        })
        .await;

    open_repository_menu(&mut fixture);
    click_menu_entry(&mut fixture, "Pull");
    fixture.wait_for_new_finished_job("pull").await;

    open_repository_menu(&mut fixture);
    click_menu_entry(&mut fixture, "Push");
    fixture.wait_for_new_finished_job("push").await;

    open_repository_menu(&mut fixture);
    click_menu_entry(&mut fixture, "Fetch");
    fixture.wait_for_new_finished_job("fetch").await;

    open_repository_menu(&mut fixture);
    click_menu_entry(&mut fixture, "Clone");
    fixture.wait_for_modal().await;
    cancel_modal(&mut fixture).await;

    fixture.wait_for_idle_repository().await;
    fixture.git(&["branch", "feature"]);
    fixture.rescan().await;
    fixture
        .wait_until("the feature branch", |fixture| {
            fixture.branch_listed("refs/heads/feature")
        })
        .await;
    open_repository_menu(&mut fixture);
    click_menu_entry(&mut fixture, "Checkout to...");
    fixture.wait_for_git_picker().await;
    cancel_modal(&mut fixture).await;
    assert_eq!(
        fixture.git(&["symbolic-ref", "--short", "HEAD"]),
        "main",
        "Escape should leave the checked out branch alone"
    );

    open_repository_menu(&mut fixture);
    click_menu_entry(&mut fixture, "Checkout to...");
    fixture.wait_for_git_picker().await;
    for _ in 0..10 {
        fixture.cx.background_executor.timer(WAIT_INTERVAL).await;
        fixture.cx.run_until_parked();
        fixture.draw();
    }
    fixture.cx.simulate_input("feature");
    fixture.cx.run_until_parked();
    fixture.draw();
    fixture.cx.dispatch_action(menu::Confirm);
    fixture
        .wait_until("the switched branch", |fixture| {
            fixture.git(&["symbolic-ref", "--short", "HEAD"]) == "feature"
        })
        .await;

    open_repository_menu(&mut fixture);
    click_menu_entry(&mut fixture, "Show Commit Graph");
    fixture
        .wait_until("the commit graph tab", |fixture| {
            graph_item_count(fixture) > 0
        })
        .await;
}

#[gpui::test]
async fn test_repository_menu_commit_entries_click(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    fixture.show_panel().await;

    stage_with_git(&mut fixture, "tracked.txt", "staged\n").await;
    fixture.set_message("staged commit").await;
    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Commit");
    click_menu_entry(&mut fixture, "Commit Staged");
    fixture
        .wait_until("the staged commit", |fixture| {
            fixture.git(&["log", "-1", "--format=%s"]) == "staged commit"
        })
        .await;
    fixture.wait_for_message("").await;

    modify_with_git(&mut fixture, "tracked.txt", "all\n").await;
    fixture.set_message("all commit").await;
    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Commit");
    click_menu_entry(&mut fixture, "Commit All");
    fixture
        .wait_until("the commit of all changes", |fixture| {
            fixture.git(&["log", "-1", "--format=%s"]) == "all commit"
        })
        .await;
    fixture.wait_for_message("").await;

    // Cancel leaves the last commit alone; the second click amends it.
    stage_with_git(&mut fixture, "tracked.txt", "amended\n").await;
    fixture.set_message("amended").await;
    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Commit");
    click_menu_entry(&mut fixture, "Commit (Amend)");
    cancel_question(&mut fixture).await;
    assert_eq!(
        fixture.git(&["log", "-1", "--format=%s"]),
        "all commit",
        "Cancel should not amend"
    );
    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Commit");
    click_menu_entry(&mut fixture, "Commit (Amend)");
    answer_question(&mut fixture, "Amend Commit").await;
    fixture
        .wait_until("the amended commit", |fixture| {
            fixture.git(&["log", "-1", "--format=%s"]) == "amended"
        })
        .await;
    assert_eq!(fixture.git(&["rev-list", "--count", "HEAD"]), "3");
    fixture.wait_for_message("").await;

    stage_with_git(&mut fixture, "tracked.txt", "staged amend\n").await;
    fixture.set_message("staged amended").await;
    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Commit");
    click_menu_entry(&mut fixture, "Commit Staged (Amend)");
    answer_question(&mut fixture, "Amend Commit").await;
    fixture
        .wait_until("the staged amend", |fixture| {
            fixture.git(&["log", "-1", "--format=%s"]) == "staged amended"
        })
        .await;
    assert_eq!(fixture.git(&["rev-list", "--count", "HEAD"]), "3");
    fixture.wait_for_message("").await;

    modify_with_git(&mut fixture, "tracked.txt", "all amend\n").await;
    fixture.set_message("all amended").await;
    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Commit");
    click_menu_entry(&mut fixture, "Commit All (Amend)");
    answer_question(&mut fixture, "Amend Commit").await;
    fixture
        .wait_until("the amend of all changes", |fixture| {
            fixture.git(&["log", "-1", "--format=%s"]) == "all amended"
        })
        .await;
    assert_eq!(fixture.git(&["rev-list", "--count", "HEAD"]), "3");
    fixture.wait_for_message("").await;

    stage_with_git(&mut fixture, "tracked.txt", "signed\n").await;
    fixture.set_message("signed staged").await;
    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Commit");
    click_menu_entry(&mut fixture, "Commit (Signed Off)");
    fixture
        .wait_until("the signed off commit", |fixture| {
            fixture.git(&["log", "-1", "--format=%s"]) == "signed staged"
        })
        .await;
    let body = fixture.git(&["log", "-1", "--format=%B"]);
    assert!(
        body.contains("Signed-off-by: Test User <test@example.com>"),
        "the commit should be signed off: {body}"
    );
    fixture.wait_for_message("").await;

    stage_with_git(&mut fixture, "tracked.txt", "staged signed\n").await;
    fixture.set_message("staged signed").await;
    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Commit");
    click_menu_entry(&mut fixture, "Commit Staged (Signed Off)");
    fixture
        .wait_until("the staged signed off commit", |fixture| {
            fixture.git(&["log", "-1", "--format=%s"]) == "staged signed"
        })
        .await;
    let body = fixture.git(&["log", "-1", "--format=%B"]);
    assert!(
        body.contains("Signed-off-by: Test User <test@example.com>"),
        "the commit should be signed off: {body}"
    );
    fixture.wait_for_message("").await;

    modify_with_git(&mut fixture, "tracked.txt", "all signed\n").await;
    fixture.set_message("all signed").await;
    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Commit");
    click_menu_entry(&mut fixture, "Commit All (Signed Off)");
    fixture
        .wait_until("the signed off commit of all changes", |fixture| {
            fixture.git(&["log", "-1", "--format=%s"]) == "all signed"
        })
        .await;
    let body = fixture.git(&["log", "-1", "--format=%B"]);
    assert!(
        body.contains("Signed-off-by: Test User <test@example.com>"),
        "the commit should be signed off: {body}"
    );
    fixture.wait_for_message("").await;

    // With nothing staged, Commit asks first. Cancel keeps the files as they
    // are; the confirming button stages everything and commits.
    modify_with_git(&mut fixture, "tracked.txt", "plain\n").await;
    fixture.set_message("plain commit").await;
    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Commit");
    click_menu_entry(&mut fixture, "Commit");
    fixture.wait_for_prompt().await;
    let (title, _) = fixture.prompt();
    assert!(title.contains("There are no staged changes"), "{title}");
    fixture.answer("Cancel");
    fixture.cx.run_until_parked();
    assert_eq!(
        fixture.git(&["log", "-1", "--format=%s"]),
        "all signed",
        "Cancel should not commit"
    );
    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Commit");
    click_menu_entry(&mut fixture, "Commit");
    answer_question(&mut fixture, "Stage All and Commit").await;
    fixture
        .wait_until("the plain commit", |fixture| {
            fixture.git(&["log", "-1", "--format=%s"]) == "plain commit"
        })
        .await;
    assert_eq!(fixture.git(&["rev-list", "--count", "HEAD"]), "7");
    fixture.wait_for_message("").await;
}

#[gpui::test]
async fn test_repository_menu_undo_and_abort_entries_click(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("conflict.txt", "base\n")]).await;
    fixture.show_panel().await;
    fixture.wait_for_idle_repository().await;
    let initial_head = fixture.git(&["rev-parse", "HEAD"]);

    // Abort Rebase is disabled without a rebase; clicking it must do nothing.
    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Commit");
    click_menu_entry(&mut fixture, "Abort Rebase");
    fixture.cx.run_until_parked();
    fixture.draw();
    assert!(
        !fixture.cx.has_pending_prompt(),
        "a disabled Abort Rebase should not ask anything"
    );
    assert_eq!(fixture.git(&["rev-parse", "HEAD"]), initial_head);
    cancel_menu(&mut fixture);

    // Undo Last Commit asks first; Cancel keeps the commit.
    fixture.wait_for_idle_repository().await;
    write_file(&fixture.root, "conflict.txt", "second\n");
    fixture.git(&["add", "conflict.txt"]);
    fixture.git(&["commit", "--quiet", "-m", "second commit"]);
    fixture.rescan().await;
    let second_head = fixture.git(&["rev-parse", "HEAD"]);
    let expected_second = second_head.clone();
    fixture
        .wait_until("the second commit", move |fixture| {
            fixture.head_sha().as_deref() == Some(expected_second.as_str())
        })
        .await;

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Commit");
    click_menu_entry(&mut fixture, "Undo Last Commit");
    cancel_question(&mut fixture).await;
    assert_eq!(
        fixture.git(&["rev-parse", "HEAD"]),
        second_head,
        "Cancel should keep the commit"
    );

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Commit");
    click_menu_entry(&mut fixture, "Undo Last Commit");
    answer_question(&mut fixture, "Undo Commit").await;
    fixture
        .wait_until("the undone commit", |fixture| {
            fixture.git(&["log", "-1", "--format=%s"]) == "initial commit"
        })
        .await;
    assert_eq!(fixture.git(&["rev-list", "--count", "HEAD"]), "1");
    assert_eq!(fixture.git(&["status", "--porcelain"]), "M  conflict.txt");

    // Leave a conflicted rebase behind the panel's back, then abort it from the menu.
    fixture.wait_for_idle_repository().await;
    fixture.git(&["switch", "--quiet", "-c", "feature"]);
    write_file(&fixture.root, "conflict.txt", "feature\n");
    fixture.git(&["commit", "--quiet", "-am", "feature side"]);
    let feature_head = fixture.git(&["rev-parse", "HEAD"]);
    fixture.git(&["switch", "--quiet", "main"]);
    write_file(&fixture.root, "conflict.txt", "main\n");
    fixture.git(&["commit", "--quiet", "-am", "main side"]);
    fixture.git(&["switch", "--quiet", "feature"]);
    fixture.rescan().await;
    fixture
        .wait_until("the feature checkout", {
            let feature_head = feature_head.clone();
            move |fixture| {
                fixture.branch_ref().as_deref() == Some("refs/heads/feature")
                    && fixture.head_sha().as_deref() == Some(feature_head.as_str())
            }
        })
        .await;
    let rebase = git_output_allowing_failure(&fixture.root, &["rebase", "main"]);
    assert!(
        !rebase.status.success(),
        "the test rebase should stop at the conflict"
    );
    assert!(fixture.root.join(".git/rebase-merge").exists());
    fixture.rescan().await;

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Commit");
    click_menu_entry(&mut fixture, "Abort Rebase");
    fixture.wait_for_prompt().await;
    let (title, _) = fixture.prompt();
    assert!(title.contains("Abort the rebase"), "{title}");
    fixture.answer("Cancel");
    fixture.cx.run_until_parked();
    assert!(
        fixture.root.join(".git/rebase-merge").exists(),
        "Cancel should keep the rebase"
    );

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Commit");
    click_menu_entry(&mut fixture, "Abort Rebase");
    answer_question(&mut fixture, "Abort Rebase").await;
    fixture.wait_for_new_finished_job("abort rebase").await;
    let expected = feature_head.clone();
    fixture
        .wait_until("the aborted rebase", move |fixture| {
            !fixture.root.join(".git/rebase-merge").exists()
                && fixture.git(&["rev-parse", "HEAD"]) == expected
                && fixture.git(&["status", "--porcelain"]).is_empty()
        })
        .await;
}

#[gpui::test]
async fn test_repository_menu_changes_entries_click(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(
        cx,
        "repo",
        &[("tracked.txt", "base\n"), ("src/a.txt", "a\n")],
    )
    .await;
    modify_with_git(&mut fixture, "tracked.txt", "changed\n").await;
    modify_with_git(&mut fixture, "src/a.txt", "changed\n").await;
    fixture.show_panel().await;

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Changes");
    click_menu_entry(&mut fixture, "Stage All Changes");
    fixture
        .wait_until("all changes staged", |fixture| {
            fixture.cached_status("tracked.txt") == Some(FileStatus::index(StatusCode::Modified))
                && fixture.cached_status("src/a.txt")
                    == Some(FileStatus::index(StatusCode::Modified))
        })
        .await;

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Changes");
    click_menu_entry(&mut fixture, "Unstage All Changes");
    fixture
        .wait_until("all changes unstaged", |fixture| {
            fixture.cached_status("tracked.txt") == Some(FileStatus::worktree(StatusCode::Modified))
                && fixture.cached_status("src/a.txt")
                    == Some(FileStatus::worktree(StatusCode::Modified))
        })
        .await;

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Changes");
    click_menu_entry(&mut fixture, "Discard All Changes");
    cancel_question(&mut fixture).await;
    assert_eq!(read_file(&fixture.root, "tracked.txt"), "changed\n");
    assert_eq!(read_file(&fixture.root, "src/a.txt"), "changed\n");

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Changes");
    click_menu_entry(&mut fixture, "Discard All Changes");
    answer_question(&mut fixture, "Discard All").await;
    fixture
        .wait_until("all changes discarded", |fixture| {
            read_file(&fixture.root, "tracked.txt") == "base\n"
                && read_file(&fixture.root, "src/a.txt") == "a\n"
        })
        .await;

    modify_with_git(&mut fixture, "tracked.txt", "changed\n").await;
    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Changes");
    click_menu_entry(&mut fixture, "Copy Changes (Patch)");
    fixture
        .wait_until("the copied patch", |fixture| {
            clipboard_text(fixture)
                .is_some_and(|patch| patch.contains("diff --git") && patch.contains("tracked.txt"))
        })
        .await;
}

#[gpui::test]
async fn test_repository_menu_merge_entry_click(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    fixture.wait_for_idle_repository().await;
    fixture.git(&["switch", "--quiet", "-c", "feature"]);
    write_file(&fixture.root, "feature.txt", "feature\n");
    fixture.git(&["add", "-A"]);
    fixture.git(&["commit", "--quiet", "-m", "feature work"]);
    let feature_head = fixture.git(&["rev-parse", "HEAD"]);
    // A second branch keeps the picker open instead of being auto-selected.
    fixture.git(&["branch", "other"]);
    fixture.git(&["switch", "--quiet", "main"]);
    fixture.rescan().await;
    fixture
        .wait_until("the main checkout", |fixture| {
            fixture.branch_ref().as_deref() == Some("refs/heads/main")
        })
        .await;
    fixture.show_panel().await;
    let main_head = fixture.git(&["rev-parse", "HEAD"]);

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Branch");
    click_menu_entry(&mut fixture, "Merge...");
    fixture.wait_for_picker().await;
    cancel_modal(&mut fixture).await;
    assert_eq!(
        fixture.git(&["rev-parse", "HEAD"]),
        main_head,
        "Escape should not merge"
    );

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Branch");
    click_menu_entry(&mut fixture, "Merge...");
    fixture.pick("feature").await;
    fixture.wait_for_prompt().await;
    let (title, _) = fixture.prompt();
    assert!(title.contains("Merge \"feature\" into \"main\""), "{title}");
    fixture.answer("Cancel");
    fixture.cx.run_until_parked();
    assert_eq!(
        fixture.git(&["rev-parse", "HEAD"]),
        main_head,
        "Cancel should not merge"
    );

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Branch");
    click_menu_entry(&mut fixture, "Merge...");
    fixture.pick("feature").await;
    answer_question(&mut fixture, "Merge").await;
    fixture.wait_for_new_finished_job("merge").await;
    let expected = feature_head.clone();
    fixture
        .wait_until("the merged feature", move |fixture| {
            fixture.git(&["rev-parse", "HEAD"]) == expected
        })
        .await;
    assert_eq!(fixture.git(&["rev-list", "--count", "HEAD"]), "2");
}

#[gpui::test]
async fn test_repository_menu_rebase_entry_click(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    fixture.wait_for_idle_repository().await;
    fixture.git(&["switch", "--quiet", "-c", "feature"]);
    write_file(&fixture.root, "feature.txt", "feature\n");
    fixture.git(&["add", "-A"]);
    fixture.git(&["commit", "--quiet", "-m", "feature work"]);
    let feature_head = fixture.git(&["rev-parse", "HEAD"]);
    fixture.git(&["switch", "--quiet", "main"]);
    write_file(&fixture.root, "main.txt", "main\n");
    fixture.git(&["add", "-A"]);
    fixture.git(&["commit", "--quiet", "-m", "main work"]);
    let main_head = fixture.git(&["rev-parse", "HEAD"]);
    // A second other branch keeps the picker open instead of being auto-selected.
    fixture.git(&["branch", "other"]);
    fixture.git(&["switch", "--quiet", "feature"]);
    fixture.rescan().await;
    fixture
        .wait_until("the feature checkout", {
            let feature_head = feature_head.clone();
            move |fixture| {
                fixture.branch_ref().as_deref() == Some("refs/heads/feature")
                    && fixture.head_sha().as_deref() == Some(feature_head.as_str())
            }
        })
        .await;
    fixture.show_panel().await;

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Branch");
    click_menu_entry(&mut fixture, "Rebase Branch...");
    fixture.wait_for_picker().await;
    cancel_modal(&mut fixture).await;
    assert_eq!(
        fixture.git(&["rev-parse", "HEAD"]),
        feature_head,
        "Escape should not rebase"
    );

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Branch");
    click_menu_entry(&mut fixture, "Rebase Branch...");
    fixture.pick("main").await;
    fixture.wait_for_prompt().await;
    let (title, _) = fixture.prompt();
    assert!(
        title.contains("Rebase \"feature\" onto \"main\""),
        "{title}"
    );
    fixture.answer("Cancel");
    fixture.cx.run_until_parked();
    assert_eq!(
        fixture.git(&["rev-parse", "HEAD"]),
        feature_head,
        "Cancel should not rebase"
    );

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Branch");
    click_menu_entry(&mut fixture, "Rebase Branch...");
    fixture.pick("main").await;
    answer_question(&mut fixture, "Rebase").await;
    fixture.wait_for_new_finished_job("rebase").await;
    let expected = main_head.clone();
    fixture
        .wait_until("the rebased feature", move |fixture| {
            fixture.git(&["rev-parse", "HEAD^"]) == expected
                && fixture.git(&["log", "-1", "--format=%s"]) == "feature work"
        })
        .await;
    assert!(fixture.git(&["status", "--porcelain"]).is_empty());
}

#[gpui::test]
async fn test_repository_menu_create_and_rename_branch_entries_click(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    fixture.show_panel().await;

    // Escape leaves no branch behind.
    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Branch");
    click_menu_entry(&mut fixture, "Create Branch...");
    fixture.wait_for_modal().await;
    fixture.cx.simulate_input("ignored");
    fixture.cx.run_until_parked();
    cancel_modal(&mut fixture).await;
    assert!(
        !fixture.ref_exists("refs/heads/ignored"),
        "Escape should not create a branch"
    );

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Branch");
    click_menu_entry(&mut fixture, "Create Branch...");
    fixture.answer_text_prompt("created").await;
    fixture
        .wait_until("the created branch", |fixture| {
            fixture.git(&["symbolic-ref", "--short", "HEAD"]) == "created"
        })
        .await;
    fixture.wait_for_idle_repository().await;
    assert!(fixture.ref_exists("refs/heads/created"));

    // Create Branch From asks for a base branch, then for the name. Escape at
    // the list leaves no branch behind.
    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Branch");
    click_menu_entry(&mut fixture, "Create Branch From...");
    fixture.wait_for_picker().await;
    cancel_modal(&mut fixture).await;
    assert!(
        !fixture.ref_exists("refs/heads/ignored-from-main"),
        "Escape should not create a branch"
    );

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Branch");
    click_menu_entry(&mut fixture, "Create Branch From...");
    fixture.pick("main").await;
    fixture.answer_text_prompt("from-main").await;
    let main_head = fixture.git(&["rev-parse", "refs/heads/main"]);
    fixture
        .wait_until("the created branch from main", {
            let main_head = main_head.clone();
            move |fixture| {
                fixture.git(&["symbolic-ref", "--short", "HEAD"]) == "from-main"
                    && fixture.git(&["rev-parse", "HEAD"]) == main_head
            }
        })
        .await;
    fixture.wait_for_idle_repository().await;
    fixture
        .wait_until("the cached from-main branch", |fixture| {
            fixture.branch_ref().as_deref() == Some("refs/heads/from-main")
        })
        .await;

    // Rename: Escape keeps the name, the confirming button renames.
    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Branch");
    click_menu_entry(&mut fixture, "Rename Branch...");
    fixture.wait_for_modal().await;
    fixture.cx.simulate_input("ignored-rename");
    fixture.cx.run_until_parked();
    cancel_modal(&mut fixture).await;
    assert_eq!(
        fixture.git(&["symbolic-ref", "--short", "HEAD"]),
        "from-main",
        "Escape should not rename the branch"
    );

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Branch");
    click_menu_entry(&mut fixture, "Rename Branch...");
    fixture.answer_text_prompt("renamed").await;
    fixture
        .wait_until("the renamed branch", |fixture| {
            fixture.git(&["symbolic-ref", "--short", "HEAD"]) == "renamed"
        })
        .await;
    assert!(fixture.ref_exists("refs/heads/renamed"));
    assert!(!fixture.ref_exists("refs/heads/from-main"));
}

#[gpui::test]
async fn test_repository_menu_delete_branch_entry_click(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    fixture.wait_for_idle_repository().await;
    fixture.git(&["branch", "feature"]);
    // A second branch keeps the picker open instead of being auto-selected.
    fixture.git(&["branch", "kept"]);
    fixture.rescan().await;
    fixture
        .wait_until("the feature branch", |fixture| {
            fixture.branch_listed("refs/heads/feature") && fixture.branch_listed("refs/heads/kept")
        })
        .await;
    fixture.show_panel().await;

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Branch");
    click_menu_entry(&mut fixture, "Delete Branch...");
    fixture.wait_for_picker().await;
    cancel_modal(&mut fixture).await;
    assert!(
        fixture.ref_exists("refs/heads/feature") && fixture.ref_exists("refs/heads/kept"),
        "Escape should keep every branch"
    );

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Branch");
    click_menu_entry(&mut fixture, "Delete Branch...");
    fixture.pick("feature").await;
    fixture.wait_for_prompt().await;
    let (title, _) = fixture.prompt();
    assert!(title.contains("Delete branch \"feature\""), "{title}");
    fixture.answer("Cancel");
    fixture.cx.run_until_parked();
    assert!(
        fixture.ref_exists("refs/heads/feature"),
        "Cancel should keep the branch"
    );

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Branch");
    click_menu_entry(&mut fixture, "Delete Branch...");
    fixture.pick("feature").await;
    answer_question(&mut fixture, "Delete Branch").await;
    fixture
        .wait_until("the deleted branch", |fixture| {
            !fixture.ref_exists("refs/heads/feature")
        })
        .await;
}

#[gpui::test]
async fn test_repository_menu_remote_branch_entries_click(cx: &mut TestAppContext) {
    let mut fixture = setup_remote_repository(cx, &[("tracked.txt", "base\n")]).await;
    fixture.wait_for_idle_repository().await;
    git_output(&fixture.seed, &["switch", "--quiet", "-c", "feature"]);
    write_file(&fixture.seed, "feature.txt", "feature\n");
    git_output(&fixture.seed, &["add", "-A"]);
    git_output(&fixture.seed, &["commit", "--quiet", "-m", "feature work"]);
    git_output(
        &fixture.seed,
        &["push", "--quiet", "-u", "origin", "feature"],
    );
    git_output(&fixture.seed, &["switch", "--quiet", "main"]);
    fixture.git(&["fetch", "--quiet", "origin"]);
    fixture.rescan().await;
    fixture
        .wait_until("the remote feature branch", |fixture| {
            fixture.ref_exists("refs/remotes/origin/feature")
        })
        .await;
    fixture.show_panel().await;

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Branch");
    click_menu_entry(&mut fixture, "Delete Remote Branch...");
    fixture.wait_for_picker().await;
    cancel_modal(&mut fixture).await;
    assert!(
        fixture.ref_exists("refs/remotes/origin/feature"),
        "Escape should keep the remote branch"
    );

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Branch");
    click_menu_entry(&mut fixture, "Delete Remote Branch...");
    fixture.pick("origin/feature").await;
    fixture.wait_for_prompt().await;
    let (title, _) = fixture.prompt();
    assert!(title.contains("from \"origin\""), "{title}");
    fixture.answer("Cancel");
    fixture.cx.run_until_parked();
    assert!(
        fixture
            .remote_command(&["branch", "--list", "feature"])
            .contains("feature"),
        "Cancel should keep the remote branch"
    );

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Branch");
    click_menu_entry(&mut fixture, "Delete Remote Branch...");
    fixture.pick("origin/feature").await;
    answer_question(&mut fixture, "Delete Remote Branch").await;
    fixture.wait_for_new_finished_job("push").await;
    assert!(
        !fixture
            .remote_command(&["branch", "--list", "feature"])
            .contains("feature"),
        "the remote branch should be deleted"
    );

    // Publish: the only branch without an upstream is selected without a picker.
    fixture.wait_for_idle_repository().await;
    fixture.git(&["switch", "--quiet", "-c", "topic"]);
    fixture.rescan().await;
    fixture
        .wait_until("the topic checkout", |fixture| {
            fixture.branch_ref().as_deref() == Some("refs/heads/topic")
        })
        .await;
    // A second unpublished branch keeps the picker open.
    fixture.wait_for_idle_repository().await;
    fixture.git(&["branch", "another"]);
    let topic_head = fixture.local_sha();
    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Branch");
    click_menu_entry(&mut fixture, "Publish Branch...");
    fixture.wait_for_picker().await;
    cancel_modal(&mut fixture).await;
    assert_eq!(
        bare_branch_sha(&fixture.remote, "topic"),
        None,
        "Escape should not publish the branch"
    );

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Branch");
    click_menu_entry(&mut fixture, "Publish Branch...");
    fixture.pick("topic").await;
    fixture.wait_for_new_finished_job("push").await;
    let remote = fixture.remote.clone();
    let expected = topic_head.clone();
    fixture
        .wait_until("the published branch", move |_fixture| {
            bare_branch_sha(&remote, "topic").as_deref() == Some(expected.as_str())
        })
        .await;
    assert_eq!(
        fixture.git(&["rev-parse", "--abbrev-ref", "topic@{upstream}"]),
        "origin/topic"
    );
}

#[gpui::test]
async fn test_repository_menu_remote_entries_click(cx: &mut TestAppContext) {
    let mut fixture = setup_remote_repository(cx, &[("tracked.txt", "base\n")]).await;
    fixture.wait_for_idle_repository().await;
    let second = fixture.temp_path("second.git");
    let second_text = second.to_string_lossy().into_owned();
    git_output(
        &fixture.root,
        &["init", "--quiet", "--bare", "-b", "main", &second_text],
    );
    fixture.show_panel().await;

    // Escape at the name prompt adds nothing.
    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Remote");
    click_menu_entry(&mut fixture, "Add Remote...");
    fixture.wait_for_modal().await;
    fixture.cx.simulate_input("ignored");
    fixture.cx.run_until_parked();
    cancel_modal(&mut fixture).await;
    assert!(
        !fixture
            .git(&["remote"])
            .lines()
            .any(|name| name == "ignored")
    );

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Remote");
    click_menu_entry(&mut fixture, "Add Remote...");
    let created_jobs = fixture.finished_jobs("create_remote");
    fixture.answer_text_prompt("fork").await;
    fixture.answer_text_prompt(&second_text).await;
    fixture
        .wait_for_jobs_at_least("create_remote", created_jobs + 1)
        .await;
    assert_eq!(fixture.git(&["remote", "get-url", "fork"]), second_text);

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Remote");
    click_menu_entry(&mut fixture, "Remove Remote");
    fixture.wait_for_picker().await;
    cancel_modal(&mut fixture).await;
    assert_eq!(fixture.git(&["remote", "get-url", "fork"]), second_text);

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Remote");
    click_menu_entry(&mut fixture, "Remove Remote");
    fixture.pick("fork").await;
    fixture.wait_for_prompt().await;
    let (title, _) = fixture.prompt();
    assert!(title.contains("Remove remote \"fork\""), "{title}");
    fixture.answer("Cancel");
    fixture.cx.run_until_parked();
    assert_eq!(fixture.git(&["remote", "get-url", "fork"]), second_text);

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Remote");
    click_menu_entry(&mut fixture, "Remove Remote");
    let removed_jobs = fixture.finished_jobs("remove_remote");
    fixture.pick("fork").await;
    answer_question(&mut fixture, "Remove Remote").await;
    fixture
        .wait_for_jobs_at_least("remove_remote", removed_jobs + 1)
        .await;
    assert!(
        !fixture.git(&["remote"]).lines().any(|name| name == "fork"),
        "the remote should be removed"
    );
}

#[gpui::test]
async fn test_repository_menu_stash_creation_entries_click(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    modify_with_git(&mut fixture, "tracked.txt", "changed\n").await;
    fixture.show_panel().await;

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Stash");
    click_menu_entry(&mut fixture, "Stash");
    cancel_question(&mut fixture).await;
    assert_eq!(read_file(&fixture.root, "tracked.txt"), "changed\n");
    assert!(
        fixture.stash_entries().is_empty(),
        "Cancel should not stash"
    );

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Stash");
    click_menu_entry(&mut fixture, "Stash");
    answer_question(&mut fixture, "Stash").await;
    fixture
        .wait_until("the stashed change", |fixture| {
            read_file_if_present(&fixture.root, "tracked.txt").as_deref() == Some("base\n")
                && fixture.stash_entries().len() == 1
                && fixture.repository_is_idle()
        })
        .await;

    write_file(&fixture.root, "untracked.txt", "untracked\n");
    modify_with_git(&mut fixture, "tracked.txt", "changed\n").await;
    fixture
        .wait_until("the untracked file", |fixture| {
            fixture
                .cached_status("untracked.txt")
                .is_some_and(|status| status.is_untracked())
        })
        .await;
    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Stash");
    click_menu_entry(&mut fixture, "Stash (Include Untracked)");
    cancel_question(&mut fixture).await;
    assert_eq!(read_file(&fixture.root, "untracked.txt"), "untracked\n");
    assert_eq!(fixture.stash_entries().len(), 1);

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Stash");
    click_menu_entry(&mut fixture, "Stash (Include Untracked)");
    answer_question(&mut fixture, "Stash").await;
    fixture
        .wait_until("the stashed untracked file", |fixture| {
            read_file_if_present(&fixture.root, "untracked.txt").is_none()
                && read_file_if_present(&fixture.root, "tracked.txt").as_deref() == Some("base\n")
                && fixture.stash_entries().len() == 2
                && fixture.repository_is_idle()
        })
        .await;

    fixture.wait_for_idle_repository().await;
    write_file(&fixture.root, "tracked.txt", "staged\n");
    fixture.git(&["add", "tracked.txt"]);
    fixture.rescan().await;
    fixture
        .wait_until("the staged change", |fixture| {
            fixture.cached_status("tracked.txt") == Some(FileStatus::index(StatusCode::Modified))
        })
        .await;
    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Stash");
    click_menu_entry(&mut fixture, "Stash Staged");
    cancel_question(&mut fixture).await;
    assert_eq!(
        fixture.cached_status("tracked.txt"),
        Some(FileStatus::index(StatusCode::Modified)),
        "Cancel should keep the change staged"
    );
    assert_eq!(fixture.stash_entries().len(), 2);

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Stash");
    click_menu_entry(&mut fixture, "Stash Staged");
    answer_question(&mut fixture, "Stash").await;
    fixture
        .wait_until("the stashed index", |fixture| {
            fixture.git(&["status", "--porcelain"]).is_empty()
                && fixture.stash_entries().len() == 3
                && fixture.repository_is_idle()
        })
        .await;
}

#[gpui::test]
async fn test_repository_menu_stash_choose_entries_click(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    fixture
        .stash_with_git("tracked.txt", "one\n", "one work")
        .await;
    fixture
        .stash_with_git("tracked.txt", "two\n", "two work")
        .await;
    fixture
        .wait_until("both stashes", |fixture| fixture.cached_stash_count() == 2)
        .await;
    fixture.show_panel().await;

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Stash");
    click_menu_entry(&mut fixture, "Apply Latest Stash");
    cancel_question(&mut fixture).await;
    assert_eq!(read_file(&fixture.root, "tracked.txt"), "base\n");
    assert_eq!(fixture.stash_entries().len(), 2);

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Stash");
    click_menu_entry(&mut fixture, "Apply Latest Stash");
    answer_question(&mut fixture, "Apply Stash").await;
    fixture
        .wait_until("the applied latest stash", |fixture| {
            read_file_if_present(&fixture.root, "tracked.txt").as_deref() == Some("two\n")
                && fixture.stash_entries().len() == 2
                && fixture.repository_is_idle()
        })
        .await;
    reset_tracked_file(&mut fixture, "tracked.txt").await;

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Stash");
    click_menu_entry(&mut fixture, "Pop Latest Stash");
    cancel_question(&mut fixture).await;
    assert_eq!(read_file(&fixture.root, "tracked.txt"), "base\n");
    assert_eq!(fixture.stash_entries().len(), 2);

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Stash");
    click_menu_entry(&mut fixture, "Pop Latest Stash");
    answer_question(&mut fixture, "Pop Stash").await;
    fixture
        .wait_until("the popped latest stash", |fixture| {
            read_file_if_present(&fixture.root, "tracked.txt").as_deref() == Some("two\n")
                && fixture.stash_entries().len() == 1
                && fixture.repository_is_idle()
        })
        .await;
    reset_tracked_file(&mut fixture, "tracked.txt").await;

    fixture
        .stash_with_git("tracked.txt", "three\n", "three work")
        .await;
    fixture
        .wait_until("two stashes again", |fixture| {
            fixture.cached_stash_count() == 2
        })
        .await;

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Stash");
    click_menu_entry(&mut fixture, "Apply Stash...");
    fixture.wait_for_picker().await;
    cancel_modal(&mut fixture).await;
    assert_eq!(read_file(&fixture.root, "tracked.txt"), "base\n");
    assert_eq!(fixture.stash_entries().len(), 2);

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Stash");
    click_menu_entry(&mut fixture, "Apply Stash...");
    fixture.pick("one work").await;
    cancel_question(&mut fixture).await;
    assert_eq!(read_file(&fixture.root, "tracked.txt"), "base\n");
    assert_eq!(fixture.stash_entries().len(), 2);

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Stash");
    click_menu_entry(&mut fixture, "Apply Stash...");
    fixture.pick("one work").await;
    answer_question(&mut fixture, "Apply Stash").await;
    fixture
        .wait_until("the applied stash", |fixture| {
            read_file_if_present(&fixture.root, "tracked.txt").as_deref() == Some("one\n")
                && fixture.stash_entries().len() == 2
                && fixture.repository_is_idle()
        })
        .await;
    reset_tracked_file(&mut fixture, "tracked.txt").await;

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Stash");
    click_menu_entry(&mut fixture, "Pop Stash...");
    fixture.wait_for_picker().await;
    cancel_modal(&mut fixture).await;
    assert_eq!(read_file(&fixture.root, "tracked.txt"), "base\n");
    assert_eq!(fixture.stash_entries().len(), 2);

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Stash");
    click_menu_entry(&mut fixture, "Pop Stash...");
    fixture.pick("one work").await;
    cancel_question(&mut fixture).await;
    assert_eq!(read_file(&fixture.root, "tracked.txt"), "base\n");
    assert_eq!(fixture.stash_entries().len(), 2);

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Stash");
    click_menu_entry(&mut fixture, "Pop Stash...");
    fixture.pick("one work").await;
    answer_question(&mut fixture, "Pop Stash").await;
    fixture
        .wait_until("the popped stash", |fixture| {
            read_file_if_present(&fixture.root, "tracked.txt").as_deref() == Some("one\n")
                && fixture.stash_entries().len() == 1
                && fixture.repository_is_idle()
        })
        .await;
    reset_tracked_file(&mut fixture, "tracked.txt").await;

    fixture
        .stash_with_git("tracked.txt", "four\n", "four work")
        .await;
    fixture
        .wait_until("two stashes for a drop", |fixture| {
            fixture.cached_stash_count() == 2
        })
        .await;
    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Stash");
    click_menu_entry(&mut fixture, "Drop Stash...");
    fixture.wait_for_picker().await;
    cancel_modal(&mut fixture).await;
    assert_eq!(fixture.stash_entries().len(), 2);

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Stash");
    click_menu_entry(&mut fixture, "Drop Stash...");
    fixture.pick("three work").await;
    cancel_question(&mut fixture).await;
    assert_eq!(fixture.stash_entries().len(), 2);

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Stash");
    click_menu_entry(&mut fixture, "Drop Stash...");
    fixture.pick("three work").await;
    answer_question(&mut fixture, "Drop Stash").await;
    fixture
        .wait_until("the dropped stash", |fixture| {
            fixture.stash_entries().len() == 1 && fixture.repository_is_idle()
        })
        .await;

    fixture
        .stash_with_git("tracked.txt", "five\n", "five work")
        .await;
    fixture
        .wait_until("two stashes for a view", |fixture| {
            fixture.cached_stash_count() == 2
        })
        .await;
    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Stash");
    click_menu_entry(&mut fixture, "View Stash...");
    fixture.wait_for_picker().await;
    cancel_modal(&mut fixture).await;
    let workspace = fixture.workspace();
    let views = fixture
        .cx
        .read(|cx| workspace.read(cx).items_of_type::<CommitView>(cx).count());
    assert_eq!(views, 0, "Escape should not open a stash view");

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Stash");
    click_menu_entry(&mut fixture, "View Stash...");
    fixture.pick("four work").await;
    fixture
        .wait_until("the stash commit view", |fixture| {
            active_is::<CommitView>(fixture)
        })
        .await;

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Stash");
    click_menu_entry(&mut fixture, "Drop All Stashes...");
    cancel_question(&mut fixture).await;
    assert_eq!(fixture.stash_entries().len(), 2);

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Stash");
    click_menu_entry(&mut fixture, "Drop All Stashes...");
    answer_question(&mut fixture, "Drop All Stashes").await;
    fixture
        .wait_until("no stashes left", |fixture| {
            fixture.stash_entries().is_empty() && fixture.repository_is_idle()
        })
        .await;
}

#[gpui::test]
async fn test_repository_menu_tags_entries_click(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    fixture.show_panel().await;

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Tags");
    click_menu_entry(&mut fixture, "Create Tag...");
    fixture.wait_for_modal().await;
    fixture.cx.simulate_input("ignored");
    fixture.cx.run_until_parked();
    cancel_modal(&mut fixture).await;
    assert!(!fixture.ref_exists("refs/tags/ignored"));

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Tags");
    click_menu_entry(&mut fixture, "Create Tag...");
    fixture.answer_text_prompt("v1").await;
    fixture.wait_for_new_finished_job("create_ref").await;
    assert_eq!(
        fixture.git(&["rev-parse", "v1"]),
        fixture.git(&["rev-parse", "HEAD"])
    );

    fixture.wait_for_idle_repository().await;
    fixture.git(&["tag", "v2"]);
    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Tags");
    click_menu_entry(&mut fixture, "Delete Tag...");
    fixture.wait_for_picker().await;
    cancel_modal(&mut fixture).await;
    assert!(
        fixture.ref_exists("refs/tags/v2"),
        "Escape should keep the tag"
    );

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Tags");
    click_menu_entry(&mut fixture, "Delete Tag...");
    fixture.pick("v2").await;
    fixture.wait_for_prompt().await;
    let (title, _) = fixture.prompt();
    assert!(title.contains("Delete tag \"v2\""), "{title}");
    fixture.answer("Cancel");
    fixture.cx.run_until_parked();
    assert!(
        fixture.ref_exists("refs/tags/v2"),
        "Cancel should keep the tag"
    );

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Tags");
    click_menu_entry(&mut fixture, "Delete Tag...");
    fixture.pick("v2").await;
    answer_question(&mut fixture, "Delete Tag").await;
    fixture.wait_for_new_finished_job("edit_ref").await;
    assert!(fixture.ref_exists("refs/tags/v1"));
    assert!(
        !fixture.ref_exists("refs/tags/v2"),
        "the deleted tag should be gone"
    );
}

#[gpui::test]
async fn test_repository_menu_remote_tag_entry_click(cx: &mut TestAppContext) {
    let mut fixture = setup_remote_repository(cx, &[("tracked.txt", "base\n")]).await;
    fixture.wait_for_idle_repository().await;
    fixture.git(&["tag", "v1"]);
    fixture.git(&["tag", "v2"]);
    fixture.git(&["push", "--quiet", "origin", "v1", "v2"]);
    fixture.show_panel().await;

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Tags");
    click_menu_entry(&mut fixture, "Delete Remote Tag...");
    fixture.wait_for_picker().await;
    cancel_modal(&mut fixture).await;
    assert_eq!(fixture.remote_command(&["tag", "--list"]), "v1\nv2");

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Tags");
    click_menu_entry(&mut fixture, "Delete Remote Tag...");
    fixture.pick("v1").await;
    fixture.wait_for_prompt().await;
    let (title, _) = fixture.prompt();
    assert!(
        title.contains("Delete tag \"v1\" from \"origin\""),
        "{title}"
    );
    fixture.answer("Cancel");
    fixture.cx.run_until_parked();
    assert_eq!(fixture.remote_command(&["tag", "--list"]), "v1\nv2");

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Tags");
    click_menu_entry(&mut fixture, "Delete Remote Tag...");
    fixture.pick("v1").await;
    answer_question(&mut fixture, "Delete Remote Tag").await;
    fixture.wait_for_new_finished_job("push").await;
    assert_eq!(fixture.remote_command(&["tag", "--list"]), "v2");
    assert!(
        fixture.ref_exists("refs/tags/v1") && fixture.ref_exists("refs/tags/v2"),
        "the local tags should stay"
    );
}

#[gpui::test]
async fn test_repository_menu_worktree_entry_click(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    fixture.wait_for_idle_repository().await;
    let first = fixture.temp_path("wt-a");
    let first_text = first.to_string_lossy().into_owned();
    fixture.git(&[
        "worktree",
        "add",
        "--quiet",
        "-b",
        "wt-a-branch",
        &first_text,
        "main",
    ]);
    let second = fixture.temp_path("wt-b");
    let second_text = second.to_string_lossy().into_owned();
    fixture.git(&[
        "worktree",
        "add",
        "--quiet",
        "-b",
        "wt-b-branch",
        &second_text,
        "main",
    ]);
    fixture.show_panel().await;

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Worktrees");
    click_menu_entry(&mut fixture, "Delete Worktree");
    fixture.wait_for_picker().await;
    cancel_modal(&mut fixture).await;
    assert!(
        first.exists() && second.exists(),
        "Escape should keep both worktrees"
    );

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Worktrees");
    click_menu_entry(&mut fixture, "Delete Worktree");
    fixture.pick("wt-a").await;
    fixture.wait_for_prompt().await;
    let (title, _) = fixture.prompt();
    assert!(title.contains("Delete worktree"), "{title}");
    fixture.answer("Cancel");
    fixture.cx.run_until_parked();
    assert!(
        first.exists() && second.exists(),
        "Cancel should keep both worktrees"
    );
    assert!(fixture.git(&["worktree", "list"]).contains("wt-a"));
}

/// Moving the worktree to the real Trash cannot be undone, so this test is
/// ignored and runs once by name.
#[gpui::test]
#[ignore]
async fn test_repository_menu_worktree_confirm_click_trashes_it(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(cx, "repo", &[("tracked.txt", "base\n")]).await;
    fixture.wait_for_idle_repository().await;
    let worktree = fixture.temp_path("scm-panel-click-test");
    let worktree_text = worktree.to_string_lossy().into_owned();
    fixture.git(&[
        "worktree",
        "add",
        "--quiet",
        "-b",
        "wt-branch",
        &worktree_text,
        "main",
    ]);
    fixture.show_panel().await;

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Worktrees");
    click_menu_entry(&mut fixture, "Delete Worktree");
    answer_question(&mut fixture, "Delete Worktree").await;
    fixture.wait_for_new_finished_job("delete worktree").await;
    fixture
        .wait_until("the trashed worktree", |fixture| {
            !worktree.exists()
                && !fixture
                    .git(&["worktree", "list"])
                    .contains("scm-panel-click-test")
        })
        .await;
}

#[gpui::test]
async fn test_repository_menu_pull_push_entries_click(cx: &mut TestAppContext) {
    let mut fixture = setup_remote_repository(cx, &[("tracked.txt", "base\n")]).await;
    fixture.show_panel().await;
    fixture
        .wait_until("the tracked upstream", |fixture| {
            fixture.tracking().is_some()
        })
        .await;

    // Sync asks before publishing a branch without an upstream.
    fixture.wait_for_idle_repository().await;
    fixture.git(&["switch", "--quiet", "-c", "topic"]);
    fixture.rescan().await;
    fixture
        .wait_until("the topic checkout", |fixture| {
            fixture.branch_ref().as_deref() == Some("refs/heads/topic")
        })
        .await;
    let topic_head = fixture.local_sha();
    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Pull, Push");
    click_menu_entry(&mut fixture, "Sync");
    cancel_question(&mut fixture).await;
    assert_eq!(
        bare_branch_sha(&fixture.remote, "topic"),
        None,
        "Cancel should not publish the branch"
    );

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Pull, Push");
    click_menu_entry(&mut fixture, "Sync");
    answer_question(&mut fixture, "Sync").await;
    fixture.wait_for_new_finished_job("push").await;
    let remote = fixture.remote.clone();
    let expected = topic_head.clone();
    fixture
        .wait_until("the published topic", move |_fixture| {
            bare_branch_sha(&remote, "topic").as_deref() == Some(expected.as_str())
        })
        .await;

    fixture.wait_for_idle_repository().await;
    fixture.git(&["switch", "--quiet", "main"]);
    fixture.rescan().await;
    fixture
        .wait_until("the main checkout", |fixture| {
            fixture.branch_ref().as_deref() == Some("refs/heads/main")
        })
        .await;

    let pulled = fixture.commit_and_push_in_seed("remote.txt", "remote\n", "remote work");
    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Pull, Push");
    click_menu_entry(&mut fixture, "Pull");
    fixture.wait_for_new_finished_job("pull").await;
    let expected = pulled.clone();
    fixture
        .wait_until("the pulled commit", move |fixture| {
            fixture.git(&["rev-parse", "HEAD"]) == expected
        })
        .await;

    // Pull from a picked remote fast-forwards from the fork.
    let fork = fixture.temp_path("fork.git");
    let fork_text = fork.to_string_lossy().into_owned();
    git_output(
        &fixture.root,
        &["init", "--quiet", "--bare", "-b", "main", &fork_text],
    );
    fixture.wait_for_idle_repository().await;
    fixture.git(&["remote", "add", "fork", &fork_text]);
    git_output(&fixture.seed, &["remote", "add", "fork", &fork_text]);
    write_file(&fixture.seed, "fork.txt", "fork\n");
    git_output(&fixture.seed, &["add", "-A"]);
    git_output(&fixture.seed, &["commit", "--quiet", "-m", "fork work"]);
    git_output(&fixture.seed, &["push", "--quiet", "fork", "main"]);
    let fork_head = git_output(&fixture.seed, &["rev-parse", "HEAD"]);
    fixture.rescan().await;

    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Pull, Push");
    click_menu_entry(&mut fixture, "Pull from...");
    fixture.pick("fork").await;
    fixture.wait_for_new_finished_job("pull").await;
    let expected = fork_head.clone();
    fixture
        .wait_until("the pulled fork commit", move |fixture| {
            fixture.git(&["rev-parse", "HEAD"]) == expected
        })
        .await;

    // Pull (Rebase) replays the local commit on top of the upstream.
    let remote_head = fixture.commit_and_push_in_seed("remote2.txt", "remote2\n", "remote work 2");
    commit_with_git(&mut fixture, "local.txt", "local\n", "local work").await;
    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Pull, Push");
    click_menu_entry(&mut fixture, "Pull (Rebase)");
    fixture.wait_for_new_finished_job("pull").await;
    let expected = remote_head.clone();
    fixture
        .wait_until("the rebased local commit", move |fixture| {
            fixture.git(&["log", "-1", "--format=%s"]) == "local work"
                && fixture.git(&["rev-parse", "HEAD^"]) == expected
        })
        .await;

    let pushed = commit_with_git(&mut fixture, "push.txt", "push\n", "push work").await;
    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Pull, Push");
    click_menu_entry(&mut fixture, "Push");
    fixture.wait_for_new_finished_job("push").await;
    let remote = fixture.remote.clone();
    let expected = pushed.clone();
    fixture
        .wait_until("the pushed commit", move |_fixture| {
            bare_branch_sha(&remote, "main").as_deref() == Some(expected.as_str())
        })
        .await;

    // Push to a picked remote updates the fork and leaves the upstream alone.
    let fork_before = bare_branch_sha(&fork, "main");
    let pushed_to_fork =
        commit_with_git(&mut fixture, "push-to.txt", "push\n", "push to fork").await;
    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Pull, Push");
    click_menu_entry(&mut fixture, "Push to...");
    fixture.pick("fork").await;
    fixture.wait_for_new_finished_job("push").await;
    let expected = pushed_to_fork.clone();
    let fork_for_wait = fork.clone();
    fixture
        .wait_until("the fork's commit", move |_fixture| {
            bare_branch_sha(&fork_for_wait, "main").as_deref() == Some(expected.as_str())
        })
        .await;
    assert_eq!(
        bare_branch_sha(&fixture.remote, "main").as_deref(),
        Some(pushed.as_str()),
        "pushing to the fork should not update the original remote"
    );
    assert_ne!(fork_before.as_deref(), Some(pushed_to_fork.as_str()));

    // Escape at the remote picker pushes nothing.
    commit_with_git(&mut fixture, "escape-push.txt", "push\n", "escape push").await;
    let fork_now = bare_branch_sha(&fork, "main");
    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Pull, Push");
    click_menu_entry(&mut fixture, "Push to...");
    fixture.wait_for_picker().await;
    cancel_modal(&mut fixture).await;
    assert_eq!(bare_branch_sha(&fork, "main"), fork_now);
    assert_eq!(
        bare_branch_sha(&fixture.remote, "main").as_deref(),
        Some(pushed.as_str())
    );
}

#[gpui::test]
async fn test_repository_menu_fetch_entries_click(cx: &mut TestAppContext) {
    let mut fixture = setup_remote_repository(cx, &[("tracked.txt", "base\n")]).await;
    fixture.show_panel().await;

    let remote_head = fixture.commit_and_push_in_seed("remote.txt", "remote\n", "remote work");
    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Pull, Push");
    click_menu_entry(&mut fixture, "Fetch");
    fixture.wait_for_new_finished_job("fetch").await;
    let expected = remote_head.clone();
    fixture
        .wait_until("the fetched remote branch", move |fixture| {
            fixture.git(&["rev-parse", "refs/remotes/origin/main"]) == expected
        })
        .await;

    // Fetch (Prune) drops the remote branch deleted on the server.
    git_output(&fixture.seed, &["switch", "--quiet", "-c", "gone"]);
    write_file(&fixture.seed, "gone.txt", "gone\n");
    git_output(&fixture.seed, &["add", "-A"]);
    git_output(&fixture.seed, &["commit", "--quiet", "-m", "gone work"]);
    git_output(&fixture.seed, &["push", "--quiet", "-u", "origin", "gone"]);
    git_output(&fixture.seed, &["switch", "--quiet", "main"]);
    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Pull, Push");
    click_menu_entry(&mut fixture, "Fetch");
    fixture.wait_for_new_finished_job("fetch").await;
    fixture
        .wait_until("the fetched gone branch", |fixture| {
            fixture.ref_exists("refs/remotes/origin/gone")
        })
        .await;

    git_output(
        &fixture.seed,
        &["push", "--quiet", "origin", "--delete", "gone"],
    );
    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Pull, Push");
    click_menu_entry(&mut fixture, "Fetch (Prune)");
    fixture.wait_for_new_finished_job("fetch").await;
    fixture
        .wait_until("the pruned branch", |fixture| {
            !fixture.ref_exists("refs/remotes/origin/gone")
        })
        .await;

    // Fetch From All Remotes updates a second remote too.
    let fork = fixture.temp_path("fork.git");
    let fork_text = fork.to_string_lossy().into_owned();
    git_output(
        &fixture.root,
        &["init", "--quiet", "--bare", "-b", "main", &fork_text],
    );
    fixture.wait_for_idle_repository().await;
    fixture.git(&["remote", "add", "fork", &fork_text]);
    git_output(&fixture.seed, &["remote", "add", "fork", &fork_text]);
    write_file(&fixture.seed, "fork.txt", "fork\n");
    git_output(&fixture.seed, &["add", "-A"]);
    git_output(&fixture.seed, &["commit", "--quiet", "-m", "fork work"]);
    git_output(&fixture.seed, &["push", "--quiet", "fork", "main"]);
    let fork_head = git_output(&fixture.seed, &["rev-parse", "HEAD"]);
    open_repository_menu(&mut fixture);
    open_repository_submenu(&mut fixture, "scm-repository-submenu-Pull, Push");
    click_menu_entry(&mut fixture, "Fetch From All Remotes");
    fixture.wait_for_new_finished_job("fetch").await;
    let expected = fork_head.clone();
    fixture
        .wait_until("the fetched fork branch", move |fixture| {
            fixture.git(&["rev-parse", "refs/remotes/fork/main"]) == expected
        })
        .await;
}

fn set_panel_width(fixture: &mut RealGitFixture, width: f32) {
    let workspace = fixture.workspace();
    workspace.update_in(&mut fixture.cx, |workspace, window, cx| {
        workspace.set_panel_size_state::<ScmPanel>(
            PanelSizeState {
                size: Some(px(width)),
                flex: None,
            },
            window,
            cx,
        );
    });
    fixture.cx.run_until_parked();
    draw_frames(fixture, 2);
}

fn assert_controls_fit_and_do_not_overlap(fixture: &mut RealGitFixture, controls: &[&'static str]) {
    let panel = bounds_of(fixture, "scm-panel");
    let mut seen = Vec::new();
    for selector in controls {
        let Some(bounds) = maybe_bounds(fixture, selector) else {
            continue;
        };
        assert!(
            bounds.origin.x >= panel.origin.x - px(0.5)
                && bounds.right() <= panel.right() + px(0.5)
                && bounds.origin.y >= panel.origin.y - px(0.5)
                && bounds.bottom() <= panel.bottom() + px(0.5),
            "{selector} at {bounds:?} lies outside the panel {panel:?}"
        );
        seen.push((*selector, bounds));
    }
    for (index, (left_name, left)) in seen.iter().enumerate() {
        for (right_name, right) in seen.iter().skip(index + 1) {
            // The commit chevron sits inside the split commit button.
            if (*left_name == "scm-commit-button" && *right_name == "scm-commit-chevron")
                || (*left_name == "scm-commit-chevron" && *right_name == "scm-commit-button")
            {
                continue;
            }
            if left_name.starts_with("scm-file-row-")
                || right_name.starts_with("scm-file-row-")
                || left_name.starts_with("scm-folder-row-")
                || right_name.starts_with("scm-folder-row-")
                || *left_name == "scm-divider-handle"
                || *right_name == "scm-divider-handle"
            {
                continue;
            }
            let overlap_x = left.right().min(right.right()) - left.left().max(right.left());
            let overlap_y = left.bottom().min(right.bottom()) - left.top().max(right.top());
            assert!(
                overlap_x <= px(0.) || overlap_y <= px(0.),
                "{left_name} overlaps {right_name}"
            );
        }
    }
}

#[gpui::test]
async fn test_panel_layout_has_no_overlaps_or_overflow(cx: &mut TestAppContext) {
    let mut fixture = setup_real_repository(
        cx,
        "repo",
        &[
            ("tracked.txt", "base\n"),
            ("src/a.txt", "a\n"),
            ("src/b.txt", "b\n"),
        ],
    )
    .await;
    modify_with_git(&mut fixture, "tracked.txt", "changed\n").await;
    modify_with_git(&mut fixture, "src/a.txt", "changed\n").await;
    fixture.show_panel().await;
    fixture.draw();

    let controls = [
        "scm-changes-collapse",
        "scm-view-toggle",
        "scm-review-branch",
        "scm-collapse-all",
        "scm-changes-menu-trigger",
        "scm-repository-toggle",
        "scm-branch-button",
        "scm-sync",
        "scm-stash",
        "scm-show-in-graph",
        "scm-commit-check",
        "scm-refresh",
        "scm-commit-message",
        "scm-commit-button",
        "scm-commit-chevron",
        "scm-repository-menu-trigger",
        "scm-stage-all-changes",
        "scm-discard-all-changes",
        "scm-file-row-tracked.txt",
        "scm-open-file-tracked.txt",
        "scm-discard-file-tracked.txt",
        "scm-stage-file-tracked.txt",
        "scm-status-label-tracked.txt",
        "scm-graph-collapse",
        "scm-graph-head",
        "scm-graph-fetch",
        "scm-graph-pull",
        "scm-graph-push",
        "scm-graph-refresh",
        "scm-divider-handle",
    ];

    set_panel_width(&mut fixture, 360.);
    let panel = bounds_of(&mut fixture, "scm-panel");
    assert!(
        (panel.size.width - px(360.)).abs() <= px(2.),
        "the panel should be 360px wide, got {panel:?}"
    );
    assert_controls_fit_and_do_not_overlap(&mut fixture, &controls);

    set_panel_width(&mut fixture, 240.);
    let panel = bounds_of(&mut fixture, "scm-panel");
    assert!(
        (panel.size.width - px(240.)).abs() <= px(2.),
        "the panel should be 240px wide, got {panel:?}"
    );
    assert_controls_fit_and_do_not_overlap(&mut fixture, &controls);
}

#[test]
fn every_control_has_a_click_test() {
    let source = include_str!("click_tests.rs");
    for selector in ALL_CONTROLS {
        assert!(
            has_click_call(source, selector),
            "control {selector} has no click test"
        );
    }
}

fn has_click_call(source: &str, selector: &str) -> bool {
    // A submenu trigger has no debug selector in the ui crate, which is outside
    // the files this task may change, so it is opened with the keyboard.
    if selector == "MENU_ITEM-View & Sort" || selector == "MENU_ITEM-Repositories" {
        return source.contains("open_first_submenu(&mut fixture)");
    }
    for helper in [
        "click_control",
        "click_hover_control",
        "click_at",
        "open_menu",
        "right_click",
        "double_click_control",
        "open_repository_submenu",
    ] {
        if source.contains(&format!("{helper}(&mut fixture, \"{selector}\""))
            || source.contains(&format!("{helper}(fixture, \"{selector}\""))
        {
            return true;
        }
    }
    if let Some(label) = selector.strip_prefix("MENU_ITEM-") {
        return source.contains(&format!("click_menu_entry(&mut fixture, \"{label}\")"));
    }
    if let Some(label) = selector.strip_prefix("scm-graph-filter-choice-") {
        return source.contains(&format!("click_filter_choice(&mut fixture, \"{label}\")"));
    }
    if selector.starts_with("scm-graph-commit-") {
        return source.contains("click_graph_row(&mut fixture, &");
    }
    false
}

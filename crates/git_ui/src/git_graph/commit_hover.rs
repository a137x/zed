//! The card shown when the mouse rests on a commit row in the Source Control panel.

use super::sidebar::RefKind;
use super::*;
use crate::commit_tooltip::CommitAvatar;
use editor::hover_markdown_style;
use git::repository::CommitData;
use std::cell::RefCell;
use std::rc::Rc;
use time_format::TimestampFormat;
use ui::tooltip_container;

/// The file counts of one commit, computed once and reused by every card that shows it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct DiffStats {
    files: usize,
    insertions: usize,
    deletions: usize,
}

/// Reads `git show --shortstat`'s summary line, for example
/// " 3 files changed, 10 insertions(+), 2 deletions(-)".
pub(super) fn parse_shortstat(output: &str) -> Option<DiffStats> {
    let mut files = None;
    let mut insertions = 0;
    let mut deletions = 0;
    for part in output.split(',') {
        let mut fields = part.split_whitespace();
        let Some(count) = fields.next().and_then(|count| count.parse::<usize>().ok()) else {
            continue;
        };
        match fields.next() {
            Some("file" | "files") => files = Some(count),
            Some("insertion(+)" | "insertions(+)") => insertions = count,
            Some("deletion(-)" | "deletions(-)") => deletions = count,
            _ => {}
        }
    }
    files.map(|files| DiffStats {
        files,
        insertions,
        deletions,
    })
}

pub(super) type DiffStatsCache = Rc<RefCell<HashMap<Oid, DiffStats>>>;

pub struct CommitHoverCard {
    full_sha: SharedString,
    short_sha: SharedString,
    author_name: SharedString,
    author_email: SharedString,
    commit_timestamp: Option<i64>,
    loaded: bool,
    markdown: Entity<Markdown>,
    message_scroll_handle: ScrollHandle,
    refs: Vec<(RefKind, SharedString)>,
    color: Hsla,
    remote: Option<GitRemote>,
    stats: Option<DiffStats>,
    /// Kept so closing the card drops the wait for the stat command.
    _stats_task: Option<Task<()>>,
}

impl CommitHoverCard {
    pub fn new(
        sha: Oid,
        refs: Vec<(RefKind, SharedString)>,
        color: Hsla,
        repository: Entity<Repository>,
        stats_cache: DiffStatsCache,
        cx: &mut Context<Self>,
    ) -> Self {
        let full_sha: SharedString = sha.to_string().into();
        let short_sha: SharedString = sha.display_short().into();
        let remote = repository.update(cx, |repository, cx| {
            let remote_url = repository.default_remote_url()?;
            let provider_registry = GitHostingProviderRegistry::default_global(cx);
            let (provider, parsed) = parse_git_remote_url(provider_registry, &remote_url)?;
            Some(GitRemote {
                host: provider,
                owner: parsed.owner.into(),
                repo: parsed.repo.into(),
            })
        });
        let stats = stats_cache.borrow().get(&sha).copied();
        let markdown = cx.new(|cx| Markdown::new(SharedString::default(), None, None, cx));

        let mut card = Self {
            full_sha,
            short_sha,
            author_name: SharedString::default(),
            author_email: SharedString::default(),
            commit_timestamp: None,
            loaded: false,
            markdown,
            message_scroll_handle: ScrollHandle::new(),
            refs,
            color,
            remote,
            stats,
            _stats_task: None,
        };

        match repository.update(cx, |repository, cx| {
            repository.fetch_commit_data(sha, true, cx).clone()
        }) {
            CommitDataState::Loaded(data) => card.set_commit_data(&data, cx),
            CommitDataState::Loading(Some(receiver)) => {
                cx.spawn(async move |this, cx| {
                    if let Ok(data) = receiver.await {
                        this.update(cx, |this, cx| {
                            this.set_commit_data(&data, cx);
                            cx.notify();
                        })
                        .log_err();
                    }
                })
                .detach();
            }
            CommitDataState::Loading(None) => {}
        }

        let is_local = repository
            .read(cx)
            .git_store()
            .is_some_and(|git_store| git_store.read(cx).is_local());
        if card.stats.is_none() && is_local {
            let stats_task = repository.update(cx, |repository, _| {
                repository.run_git_command(
                    "commit stats",
                    vec![
                        "show".to_owned(),
                        "--shortstat".to_owned(),
                        "--format=".to_owned(),
                        sha.to_string(),
                    ],
                )
            });
            card._stats_task = Some(cx.spawn(async move |this, cx| {
                let output = match stats_task.await {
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
                let Some(stats) = parse_shortstat(&output) else {
                    return;
                };
                stats_cache.borrow_mut().insert(sha, stats);
                this.update(cx, |this, cx| {
                    this.stats = Some(stats);
                    cx.notify();
                })
                .log_err();
            }));
        }

        card
    }

    fn set_commit_data(&mut self, data: &CommitData, cx: &mut Context<Self>) {
        self.author_name = data.author_name.clone();
        self.author_email = data.author_email.clone();
        self.commit_timestamp = Some(data.commit_timestamp);
        self.loaded = true;
        self.markdown
            .update(cx, |markdown, cx| markdown.reset(data.message.clone(), cx));
    }
}

impl Render for CommitHoverCard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ghost_element_hover = cx.theme().colors().ghost_element_hover;
        let panel_background = cx.theme().colors().panel_background;
        let author_name = if self.loaded {
            self.author_name.clone()
        } else {
            SharedString::from("Loading…")
        };
        let author_email = (!self.author_email.is_empty()).then(|| self.author_email.clone());
        let avatar = CommitAvatar::new(&self.full_sha, author_email, self.remote.as_ref())
            .size(px(20.))
            .render(window, cx);
        let timestamp = self.commit_timestamp.and_then(|timestamp| {
            let datetime = OffsetDateTime::from_unix_timestamp(timestamp).ok()?;
            let offset = UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC);
            let now = OffsetDateTime::now_utc().to_offset(offset);
            let datetime = datetime.to_offset(offset);
            let relative =
                time_format::format_local_timestamp(datetime, now, TimestampFormat::Relative);
            let absolute = format!(
                "{} at {}",
                time_format::format_date_medium(datetime, now, false),
                time_format::format_time(datetime)
            );
            Some(format!("{relative} ({absolute})"))
        });

        let header = h_flex()
            .gap_1p5()
            .pb_1()
            .child(avatar)
            .child(
                Label::new(author_name)
                    .size(LabelSize::Small)
                    .color(Color::Accent),
            )
            .when_some(timestamp, |this, timestamp| {
                this.child(
                    Icon::new(IconName::Clock)
                        .size(IconSize::XSmall)
                        .color(Color::Muted),
                )
                .child(
                    Label::new(timestamp)
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
            });

        let message_style = hover_markdown_style(window, cx);
        let message_scroll_handle = self.message_scroll_handle.clone();
        let message = div()
            .id("scm-graph-hover-message")
            .py_1()
            .max_h(window.line_height() * 12.)
            .overflow_y_scroll()
            .track_scroll(&message_scroll_handle)
            .child(MarkdownElement::new(self.markdown.clone(), message_style));

        let stats = self.stats.map(|stats| {
            let plural = |count: usize| if count == 1 { "" } else { "s" };
            h_flex()
                .py_1()
                .gap_1()
                .child(
                    Label::new(format!(
                        "{} file{} changed,",
                        stats.files,
                        plural(stats.files)
                    ))
                    .size(LabelSize::Small)
                    .color(Color::Muted),
                )
                .child(
                    Label::new(format!(
                        "{} insertion{}(+),",
                        stats.insertions,
                        plural(stats.insertions)
                    ))
                    .size(LabelSize::Small)
                    .color(Color::VersionControlAdded),
                )
                .child(
                    Label::new(format!(
                        "{} deletion{}(-)",
                        stats.deletions,
                        plural(stats.deletions)
                    ))
                    .size(LabelSize::Small)
                    .color(Color::VersionControlDeleted),
                )
                .into_any_element()
        });

        let foreground = panel_background;
        let refs: Vec<AnyElement> = self
            .refs
            .iter()
            .enumerate()
            .map(|(index, (kind, name))| {
                render_ref_pill(index, *kind, name.clone(), self.color, foreground)
            })
            .collect();
        let has_refs = !refs.is_empty();

        let full_sha = self.full_sha.clone();
        let short_sha = self.short_sha.clone();
        let copy_sha = h_flex()
            .id("scm-graph-hover-copy-sha")
            .debug_selector(|| "scm-graph-hover-copy-sha".into())
            .flex_none()
            .gap_1()
            .px_1()
            .py_0p5()
            .rounded_sm()
            .cursor_pointer()
            .hover(|style| style.bg(ghost_element_hover))
            .child(
                Icon::new(IconName::Copy)
                    .size(IconSize::XSmall)
                    .color(Color::Muted),
            )
            .child(
                Label::new(short_sha)
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.stop_propagation();
                cx.write_to_clipboard(ClipboardItem::new_string(full_sha.to_string()));
            }));

        let open_on_host = self.remote.as_ref().map(|remote| {
            let provider_name = remote.host.name();
            let icon = ui::git_hosting_provider_icon(provider_name.as_str());
            let parsed_remote = ParsedGitRemote {
                owner: remote.owner.as_ref().into(),
                repo: remote.repo.as_ref().into(),
            };
            let url = remote
                .host
                .build_commit_permalink(
                    &parsed_remote,
                    BuildCommitPermalinkParams {
                        sha: self.full_sha.as_ref(),
                    },
                )
                .to_string();

            div()
                .debug_selector(|| "scm-graph-hover-open-on-host".into())
                .child(
                    Button::new(
                        "scm-graph-hover-open-on-host",
                        format!("Open on {provider_name}"),
                    )
                    .label_size(LabelSize::Small)
                    .color(Color::Muted)
                    .start_icon(Icon::new(icon).size(IconSize::Small).color(Color::Muted))
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        cx.open_url(&url);
                    }),
                )
        });

        tooltip_container(cx, move |this, _cx| {
            this.occlude()
                .on_mouse_move(|_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    v_flex()
                        .w(rems(32.))
                        .child(header)
                        .child(message)
                        .child(Divider::horizontal())
                        .when_some(stats, |this, stats| {
                            this.child(stats).child(Divider::horizontal())
                        })
                        .when(has_refs, |this| {
                            this.child(h_flex().py_1().flex_wrap().gap_1().children(refs))
                                .child(Divider::horizontal())
                        })
                        .child(
                            h_flex()
                                .w_full()
                                .py_1()
                                .justify_between()
                                .gap_2()
                                .child(copy_sha)
                                .when_some(open_on_host, |this, button| this.child(button)),
                        ),
                )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fs::FakeFs;
    use gpui::TestAppContext;
    use project::Project;
    use serde_json::json;
    use std::path::Path;

    fn init_test(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = ::settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
            language_model::init(cx);
            crate::init(cx);
        });
    }

    #[gpui::test]
    async fn a_hover_card_asks_for_a_shortstat_not_the_commit_diff(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            Path::new("/project"),
            json!({
                ".git": {},
                "file.txt": "content",
            }),
        )
        .await;

        let sha = Oid::from_bytes(&[7; 20]).expect("test oid should be valid");
        fs.set_commit_data(
            Path::new("/project/.git"),
            [(
                CommitData {
                    sha,
                    parents: [].into_iter().collect(),
                    author_name: "Author".into(),
                    author_email: "author@example.com".into(),
                    commit_timestamp: 0,
                    subject: "Subject".into(),
                    message: "Message".into(),
                },
                false,
            )],
        );

        let project = Project::test(fs.clone(), [Path::new("/project")], cx).await;
        cx.run_until_parked();
        let repository = project.read_with(cx, |project, cx| {
            project
                .active_repository(cx)
                .expect("the project should have a repository")
        });

        let card = cx.update(|cx| {
            cx.new(|cx| {
                CommitHoverCard::new(
                    sha,
                    Vec::new(),
                    Hsla {
                        h: 0.,
                        s: 0.,
                        l: 0.,
                        a: 1.,
                    },
                    repository.clone(),
                    DiffStatsCache::default(),
                    cx,
                )
            })
        });
        cx.run_until_parked();

        let descriptions: Vec<String> = cx.read(|cx| {
            repository.read(cx).job_debug_queue().to_debug_value()["entries"]
                .as_array()
                .map(|entries| {
                    entries
                        .iter()
                        .filter_map(|entry| entry["description"].as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default()
        });
        assert!(
            descriptions
                .iter()
                .any(|description| description == "commit stats"),
            "the card should ask git for a shortstat, got: {descriptions:?}"
        );
        drop(card);
    }

    #[test]
    fn a_shortstat_line_is_read_without_loading_the_commit() {
        assert_eq!(
            parse_shortstat(" 3 files changed, 10 insertions(+), 2 deletions(-)"),
            Some(DiffStats {
                files: 3,
                insertions: 10,
                deletions: 2,
            })
        );
        assert_eq!(
            parse_shortstat(" 1 file changed, 1 insertion(+)"),
            Some(DiffStats {
                files: 1,
                insertions: 1,
                deletions: 0,
            })
        );
        assert_eq!(
            parse_shortstat(" 2 files changed, 5 deletions(-)"),
            Some(DiffStats {
                files: 2,
                insertions: 0,
                deletions: 5,
            })
        );
        assert_eq!(parse_shortstat(""), None);
    }
}

fn render_ref_pill(
    index: usize,
    kind: RefKind,
    name: SharedString,
    color: Hsla,
    foreground: Hsla,
) -> AnyElement {
    let icon = match kind {
        RefKind::Head => IconName::Crosshair,
        RefKind::Local => IconName::GitBranch,
        RefKind::Remote => IconName::CloudDownload,
        RefKind::Tag => IconName::GitCommit,
    };
    h_flex()
        .id(SharedString::from(format!(
            "scm-graph-hover-ref-{index}-{name}"
        )))
        .flex_none()
        .h(px(18.))
        .px_1()
        .gap_0p5()
        .rounded_full()
        .bg(color)
        .child(
            Icon::new(icon)
                .size(IconSize::XSmall)
                .color(Color::Custom(foreground)),
        )
        .child(
            Label::new(name)
                .size(LabelSize::Small)
                .color(Color::Custom(foreground)),
        )
        .into_any_element()
}

//! A small one-line text prompt shared by the repository menu's actions.

use editor::Editor;
use futures::channel::oneshot;
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, SharedString, Task,
    WeakEntity, Window, rems,
};
use ui::prelude::*;
use util::ResultExt as _;
use workspace::{ModalView, Workspace};

/// Asks for a single line of text. `None` when the prompt is dismissed.
pub(super) fn prompt(
    title: impl Into<SharedString>,
    placeholder: impl Into<SharedString>,
    workspace: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Task<Option<SharedString>> {
    let title = title.into();
    let placeholder = placeholder.into();
    window.spawn(cx, async move |cx| {
        let (tx, rx) = oneshot::channel();
        workspace
            .update_in(cx, |workspace, window, cx| {
                workspace.toggle_modal(window, cx, |window, cx| {
                    TextPrompt::new(title, placeholder, tx, window, cx)
                });
            })
            .log_err();
        rx.await.ok()
    })
}

struct TextPrompt {
    title: SharedString,
    editor: Entity<Editor>,
    tx: Option<oneshot::Sender<SharedString>>,
}

impl TextPrompt {
    fn new(
        title: SharedString,
        placeholder: SharedString,
        tx: oneshot::Sender<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text(&placeholder, window, cx);
            editor
        });
        Self {
            title,
            editor,
            tx: Some(tx),
        }
    }

    fn cancel(&mut self, _: &menu::Cancel, _window: &mut Window, cx: &mut Context<Self>) {
        self.tx = None;
        cx.emit(DismissEvent);
    }

    fn confirm(&mut self, _: &menu::Confirm, _window: &mut Window, cx: &mut Context<Self>) {
        let text = SharedString::from(self.editor.read(cx).text(cx).trim().to_owned());
        if let Some(tx) = self.tx.take() {
            tx.send(text).log_err();
        }
        cx.emit(DismissEvent);
    }
}

impl EventEmitter<DismissEvent> for TextPrompt {}
impl ModalView for TextPrompt {}

impl Focusable for TextPrompt {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl Render for TextPrompt {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("ScmTextPrompt")
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .elevation_2(cx)
            .w(rems(34.))
            .child(
                h_flex()
                    .px_3()
                    .pt_2()
                    .pb_1()
                    .w_full()
                    .gap_1p5()
                    .child(Icon::new(IconName::GitBranch).size(IconSize::XSmall))
                    .child(Headline::new(self.title.clone()).size(HeadlineSize::XSmall)),
            )
            .child(div().px_3().pb_3().w_full().child(self.editor.clone()))
    }
}

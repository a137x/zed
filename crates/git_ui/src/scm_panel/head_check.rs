use gpui::SharedString;
use project::git_store::Repository;

/// The checked-out branch and HEAD commit at the time a question was shown.
///
/// Actions that ask before rewriting history capture this, then compare it
/// with the repository right after the answer.
#[derive(Clone)]
pub(super) struct HeadCheck {
    branch: Option<SharedString>,
    head_commit: Option<SharedString>,
}

impl HeadCheck {
    pub(super) fn capture(repository: &Repository) -> Self {
        Self {
            branch: repository
                .branch
                .as_ref()
                .map(|branch| branch.ref_name.clone()),
            head_commit: repository
                .head_commit
                .as_ref()
                .map(|commit| commit.sha.clone()),
        }
    }

    pub(super) fn is_unchanged(&self, repository: &Repository) -> bool {
        let branch = repository
            .branch
            .as_ref()
            .map(|branch| branch.ref_name.as_ref());
        let head_commit = repository
            .head_commit
            .as_ref()
            .map(|commit| commit.sha.as_ref());
        self.branch.as_deref() == branch && self.head_commit.as_deref() == head_commit
    }
}

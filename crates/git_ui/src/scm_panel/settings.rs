use ::settings::{CodeGitPanelSortBy, IntoGpui, RegisterSetting, Settings, StatusStyle};
use gpui::{Pixels, px};
use workspace::dock::DockPosition;

#[derive(Debug, Clone, PartialEq, RegisterSetting)]
pub(super) struct CodeGitPanelSettings {
    pub button: bool,
    pub dock: DockPosition,
    pub starts_open: bool,
    pub default_width: Pixels,
    pub status_style: StatusStyle,
    pub sort_by: CodeGitPanelSortBy,
    pub tree_view: bool,
}

impl Settings for CodeGitPanelSettings {
    fn from_settings(content: &::settings::SettingsContent) -> Self {
        let code_git_panel = content.code_git_panel.clone().unwrap_or_default();
        Self {
            button: code_git_panel.button.unwrap_or(true),
            dock: code_git_panel
                .dock
                .map(Into::into)
                .unwrap_or(DockPosition::Left),
            starts_open: code_git_panel.starts_open.unwrap_or(false),
            default_width: code_git_panel
                .default_width
                .map(|width| width.into_gpui())
                .unwrap_or(px(360.)),
            status_style: code_git_panel
                .status_style
                .unwrap_or(StatusStyle::LabelColor),
            sort_by: code_git_panel.sort_by.unwrap_or_default(),
            tree_view: code_git_panel.tree_view.unwrap_or(false),
        }
    }
}

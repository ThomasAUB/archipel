//! The project's Conventional Commits settings (spec §5), set from the
//! action palette and saved in the project definition, so a project file
//! carries them for the whole team. Each user can still show or hide the
//! helper in a repo's commit box, a choice kept in the private UI state.

use archipel_model::RepoId;
use archipel_model::project::ConventionalCommits;

use super::{App, AppError, AppEvent, lock};
use crate::message::parse_types;

impl App {
    /// The personal choice to show (`Some(true)`) or hide the helper in
    /// `repo`'s commit box (`None`: as the project says).
    #[must_use]
    pub fn conventional_override(&self, repo: RepoId) -> Option<bool> {
        lock(&self.session)
            .as_ref()
            .and_then(|s| s.ui.conventional_override(repo))
    }

    /// Sets when the staging panel's Conventional Commits helper shows.
    pub(super) fn set_conventional_commits(
        &self,
        mode: ConventionalCommits,
    ) -> Result<(), AppError> {
        self.edit_definition(|s| {
            s.def.settings.conventional_commits = mode;
            Some(())
        })?;
        self.emit(AppEvent::UiStateChanged);
        Ok(())
    }

    /// Sets the Conventional Commits types typed by the user (blank: the
    /// default list).
    pub(super) fn set_conventional_types(&self, types: Option<String>) -> Result<(), AppError> {
        let types = parse_types(&types.unwrap_or_default()).map_err(AppError::InvalidInput)?;
        self.edit_definition(|s| {
            s.def.settings.conventional_types = types;
            Some(())
        })?;
        self.emit(AppEvent::UiStateChanged);
        Ok(())
    }

    /// Adds or stops adding the emoji of the Conventional Commits type to
    /// commit messages.
    pub(super) fn toggle_conventional_emoji(&self) -> Result<(), AppError> {
        self.edit_definition(|s| {
            let on = &mut s.def.settings.conventional_emoji;
            *on = !*on;
            Some(())
        })?;
        self.emit(AppEvent::UiStateChanged);
        Ok(())
    }
}

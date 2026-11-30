//! The project's Conventional Commits settings (spec §5), set from the
//! action palette and saved in the project definition, so a project file
//! carries them for the whole team.

use archipel_model::project::ConventionalCommits;

use super::{App, AppError, AppEvent};
use crate::message::parse_types;

impl App {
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
}

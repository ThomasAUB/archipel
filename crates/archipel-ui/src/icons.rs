//! The app's assets: gpui-kit's default icon bundle, plus the Lucide icons
//! of the repo actions that bundle leaves out (embedding the whole catalog
//! would add some 1800 icons for a dozen).

use std::borrow::Cow;

use gpui_kit::{AssetSource, Result, SharedString};

gpui_kit::assets::icon_assets!(
    ExtraIcons,
    [
        Archive,
        ArchiveRestore,
        ArrowDownToLine,
        ArrowUpFromLine,
        CloudDownload,
        FolderTree,
        GitBranchPlus,
        GitPullRequest,
        GitPullRequestCreate,
        Tag,
    ]
);

/// The default bundle and [`ExtraIcons`].
pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        match ExtraIcons.load(path)? {
            Some(bytes) => Ok(Some(bytes)),
            None => gpui_kit::assets::Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = gpui_kit::assets::Assets.list(path)?;
        paths.extend(ExtraIcons.list(path)?);
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::assets::IconName;

    use super::*;

    #[test]
    fn repo_action_icons_load() {
        for icon in [
            IconName::Archive,
            IconName::ArchiveRestore,
            IconName::ArrowDownToLine,
            IconName::ArrowUpFromLine,
            IconName::CloudDownload,
            IconName::FolderTree,
            IconName::GitBranchPlus,
            IconName::GitPullRequest,
            IconName::GitPullRequestCreate,
            IconName::Tag,
            IconName::Undo2,
            IconName::Redo2,
        ] {
            let path = icon.path();
            assert!(AppAssets.load(&path).unwrap().is_some(), "{path}");
        }
    }

    /// Every `IconName::X` written in the UI's sources loads: a missing one
    /// draws nothing and logs an error on each frame it is drawn.
    #[test]
    fn every_icon_the_ui_uses_loads() {
        fn sources(dir: &std::path::Path, out: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    sources(&path, out);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    out.push(std::fs::read_to_string(&path).unwrap());
                }
            }
        }
        let mut texts = Vec::new();
        sources(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut texts,
        );
        let mut used: Vec<&str> = texts
            .iter()
            .flat_map(|t| t.split("IconName::").skip(1))
            .map(|rest| {
                let end = rest
                    .find(|c: char| !c.is_ascii_alphanumeric())
                    .unwrap_or(rest.len());
                &rest[..end]
            })
            // Variants only (`Tag`), not the constants (`ALL`).
            .filter(|name| {
                name.starts_with(|c: char| c.is_ascii_uppercase())
                    && name.contains(|c: char| c.is_ascii_lowercase())
            })
            .collect();
        used.sort_unstable();
        used.dedup();
        assert!(used.contains(&"Tag"), "the scan finds the icons");
        for name in used {
            let icon = IconName::ALL
                .iter()
                .find(|i| format!("{i:?}") == name)
                .unwrap_or_else(|| panic!("IconName::{name} does not exist"));
            let path = icon.path();
            assert!(
                AppAssets.load(&path).unwrap().is_some(),
                "IconName::{name} ({path}) is not bundled: add it to ExtraIcons"
            );
        }
    }
}

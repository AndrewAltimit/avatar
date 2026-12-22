//! The docs site's **Project checker**: `avatar lint` + `avatar stats` over a dropped
//! `.unitypackage` or Unity project folder, entirely in the browser.
//!
//! JS feeds files in one at a time ([`ProjectChecker::add_file`] / [`add_package`]), so it never has
//! to hold a whole project in JS memory as well, then calls [`ProjectChecker::analyze`]. The rules
//! are the CLI's own, reading through [`MemorySource`] instead of the disk.
//!
//! [`add_package`]: ProjectChecker::add_package

use std::path::Path;

use anyhow::{Result, bail};
use avatar_lint::LintReport;
use avatar_stats::PerfReport;
use avatar_unity_yaml::MemorySource;
use avatar_unitypackage::UnityPackage;
use avatar_vpm::UnityProject;
use serde::Serialize;
use wasm_bindgen::prelude::*;

/// Top-level folders of a Unity project that hold anything the rules read.
const PROJECT_DIRS: [&str; 3] = ["Assets", "Packages", "ProjectSettings"];

/// The page's report: the CLI's `lint --json` and `stats --json` side by side.
#[derive(Serialize)]
pub struct ProjectReport {
    pub files: usize,
    pub errors: usize,
    pub warnings: usize,
    pub lint: LintReport,
    pub avatars: Vec<PerfReport>,
    /// Package entries left out because their path escapes the project (`../`, `C:/…`).
    pub skipped_unsafe: Vec<String>,
}

/// Collects dropped files, then checks them as one project.
#[wasm_bindgen]
#[derive(Default)]
pub struct ProjectChecker {
    source: MemorySource,
    skipped_unsafe: Vec<String>,
}

/// Map a dropped path to a project-relative one. Dropping a project folder yields
/// `MyProject/Assets/…`, so anything above the first known project directory goes; a loose folder
/// from inside the project has no such directory and is placed under `Assets/`.
fn project_path(dropped: &str) -> String {
    let normalized = dropped.replace('\\', "/");
    let segments: Vec<&str> = normalized.split('/').filter(|s| !s.is_empty()).collect();
    match segments.iter().position(|s| PROJECT_DIRS.contains(s)) {
        // The last segment is the file itself; a file merely *named* `Assets` is not a root.
        Some(i) if i + 1 < segments.len() => segments[i..].join("/"),
        _ => format!("Assets/{}", segments.join("/")),
    }
}

impl ProjectChecker {
    pub fn read_package(&mut self, bytes: &[u8]) -> Result<()> {
        let (source, skipped) = UnityPackage::read(bytes)?.into_source();
        self.source.merge(source);
        self.skipped_unsafe.extend(skipped);
        Ok(())
    }

    pub fn check(&self, label: &str) -> Result<ProjectReport> {
        if self.source.is_empty() {
            bail!("no Unity project files found in what was dropped");
        }
        let lint = avatar_lint::run_loose(&self.source, label)?;
        let project = UnityProject::load(&self.source, Path::new(""))?;
        Ok(ProjectReport {
            files: self.source.len(),
            errors: lint.error_count(),
            warnings: lint.warn_count(),
            avatars: avatar_stats::analyze_project_in(&self.source, &project)?,
            lint,
            skipped_unsafe: self.skipped_unsafe.clone(),
        })
    }
}

fn js_err(e: anyhow::Error) -> JsError {
    JsError::new(&format!("{e:#}"))
}

#[wasm_bindgen]
impl ProjectChecker {
    #[wasm_bindgen(constructor)]
    pub fn new() -> Self {
        Self::default()
    }

    /// Add one file by its dropped path. Returns `false` if the path is unusable.
    pub fn add_file(&mut self, path: &str, bytes: Vec<u8>) -> bool {
        self.source.insert(&project_path(path), bytes)
    }

    /// Add the contents of a `.unitypackage`.
    pub fn add_package(&mut self, bytes: &[u8]) -> Result<(), JsError> {
        self.read_package(bytes).map_err(js_err)
    }

    /// Add the built-in sample: a small avatar project with deliberate mistakes.
    pub fn add_sample(&mut self) {
        macro_rules! sample {
            ($($path:literal),* $(,)?) => {
                $(self.source.insert(
                    $path,
                    include_bytes!(concat!("../../../fixtures/projects/AvatarProject/", $path)).to_vec(),
                );)*
            };
        }
        sample!(
            "Assets/Avatar/Avatar.prefab",
            "Assets/Avatar/Hands.controller",
            "Assets/Avatar/Hands.controller.meta",
            "Assets/Avatar/Menu.asset",
            "Assets/Avatar/Menu.asset.meta",
            "Assets/Avatar/Parameters.asset",
            "Assets/Avatar/Parameters.asset.meta",
            "Packages/vpm-manifest.json",
            "ProjectSettings/ProjectVersion.txt",
        );
    }

    /// Run lint + stats over everything added; the [`ProjectReport`] as JSON.
    pub fn analyze(&self, label: &str) -> Result<String, JsError> {
        let report = self.check(label).map_err(js_err)?;
        serde_json::to_string(&report).map_err(|e| JsError::new(&e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropped_paths_are_rooted_at_the_project() {
        for (dropped, expected) in [
            ("My Proj/Assets/A/x.prefab", "Assets/A/x.prefab"),
            ("Assets/x.prefab", "Assets/x.prefab"),
            ("Assets/Old/Packages/x.asset", "Assets/Old/Packages/x.asset"),
            (
                "P\\ProjectSettings\\ProjectVersion.txt",
                "ProjectSettings/ProjectVersion.txt",
            ),
            ("Avatar/FX.controller", "Assets/Avatar/FX.controller"),
            ("Assets", "Assets/Assets"),
        ] {
            assert_eq!(project_path(dropped), expected, "{dropped}");
        }
    }

    #[test]
    fn sample_reports_problems_and_an_avatar() {
        let mut checker = ProjectChecker::new();
        checker.add_sample();
        let report = checker.check("sample").unwrap();
        assert_eq!(report.avatars.len(), 1);
        assert!(!report.lint.diagnostics.is_empty());
        assert_eq!(report.lint.project_root, "sample");
    }

    #[test]
    fn nothing_dropped_is_an_error() {
        assert!(ProjectChecker::new().check("x").is_err());
        assert!(ProjectChecker::new().read_package(b"not gzip").is_err());
    }
}

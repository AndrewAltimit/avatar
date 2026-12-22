//! What `lint` / `stats` / `describe` (and their MCP tools) accept as a project: a Unity project
//! directory, or a `.unitypackage`, which is read in memory without extracting it.

use std::path::Path;

use anyhow::{Context, Result};
use avatar_lint::LintReport;
use avatar_stats::PerfReport;
use avatar_unity_yaml::MemorySource;
use avatar_unitypackage::UnityPackage;
use avatar_vpm::UnityProject;

/// `true` for an existing `.unitypackage` file.
fn is_package(path: &Path) -> bool {
    path.is_file()
        && path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("unitypackage"))
}

fn load_package(path: &Path) -> Result<MemorySource> {
    let (source, _skipped) = UnityPackage::open(path)?.into_source();
    Ok(source)
}

fn lint_package(path: &Path, source: &MemorySource) -> Result<LintReport> {
    avatar_lint::run_loose(source, &path.display().to_string())
}

fn stats_package(source: &MemorySource) -> Result<Vec<PerfReport>> {
    avatar_stats::analyze_project_in(source, &UnityProject::load(source, Path::new(""))?)
}

pub fn lint(path: &Path) -> Result<LintReport> {
    if is_package(path) {
        lint_package(path, &load_package(path)?)
    } else {
        avatar_lint::run(path)
    }
    .with_context(|| format!("linting {}", path.display()))
}

pub fn stats(path: &Path) -> Result<Vec<PerfReport>> {
    if is_package(path) {
        stats_package(&load_package(path)?)
    } else {
        avatar_stats::analyze_project(path)
    }
    .with_context(|| format!("analyzing {}", path.display()))
}

/// Both reports, opening a package only once.
pub fn lint_and_stats(path: &Path) -> Result<(LintReport, Vec<PerfReport>)> {
    if is_package(path) {
        let source = load_package(path)?;
        Ok((lint_package(path, &source)?, stats_package(&source)?))
    } else {
        Ok((lint(path)?, stats(path)?))
    }
}

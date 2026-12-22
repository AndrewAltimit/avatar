//! The rules must not care where files come from: linting a fixture from memory (how a
//! `.unitypackage` and the site's inspector are read) reports exactly what linting it on disk does.

use std::path::Path;

use avatar_testkit::corpus;
use avatar_unity_yaml::{MemorySource, walk_assets};

fn load(root: &Path) -> MemorySource {
    let mut source = MemorySource::default();
    for path in walk_assets(root) {
        let rel = avatar_unity_yaml::relative(root, &path);
        assert!(source.insert(&rel, std::fs::read(&path).unwrap()), "{rel}");
    }
    source
}

#[test]
fn memory_and_disk_reports_match() {
    for project in [
        "SampleProject",
        "AvatarProject",
        "DynamicsProject",
        "ClipProject",
        "QuestProject",
    ] {
        let root = corpus(format!("projects/{project}"));
        let mut disk = avatar_lint::run(&root).unwrap();
        let source = load(&root);
        let unity = avatar_vpm::UnityProject::load(&source, Path::new("")).unwrap();
        let mut memory = avatar_lint::run_in(&source, &unity).unwrap();
        memory.project_root = "label".into();
        assert!(!disk.diagnostics.is_empty(), "{project} exercises rules");
        disk.project_root = "label".into();
        assert_eq!(
            serde_json::to_value(&disk).unwrap(),
            serde_json::to_value(&memory).unwrap(),
            "{project}"
        );
    }
}

#[test]
fn loose_files_without_a_manifest_do_not_warn_about_the_sdk() {
    let mut source = MemorySource::default();
    source.insert("Assets/empty.txt", vec![]);
    let report = avatar_lint::run_loose(&source, "pkg").unwrap();
    assert!(report.diagnostics.is_empty(), "{:?}", report.diagnostics);
}

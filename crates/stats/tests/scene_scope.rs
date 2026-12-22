//! A scene's avatar is charged for its own objects only, and each avatar in it gets a report.

use std::path::Path;

use avatar_stats::{Metric, analyze_project_in};
use avatar_unity_yaml::MemorySource;

/// A root GameObject `id` holding a descriptor and one capsule collider.
fn avatar(id: u32, name: &str) -> String {
    format!(
        "--- !u!1 &{id}0\nGameObject:\n  m_Name: {name}\n\
         --- !u!4 &{id}1\nTransform:\n  m_GameObject: {{fileID: {id}0}}\n  m_Children: []\n  m_Father: {{fileID: 0}}\n\
         --- !u!136 &{id}2\nCapsuleCollider:\n  m_GameObject: {{fileID: {id}0}}\n\
         --- !u!114 &{id}3\nMonoBehaviour:\n  m_GameObject: {{fileID: {id}0}}\n  ViewPosition: {{x: 0, y: 1, z: 0}}\n  baseAnimationLayers: []\n"
    )
}

#[test]
fn a_scene_light_is_not_the_avatars() {
    let sun = "--- !u!1 &10\nGameObject:\n  m_Name: Sun\n\
               --- !u!4 &11\nTransform:\n  m_GameObject: {fileID: 10}\n  m_Children: []\n  m_Father: {fileID: 0}\n\
               --- !u!108 &12\nLight:\n  m_GameObject: {fileID: 10}\n";
    let scene = format!("%YAML 1.1\n{sun}{}{}", avatar(2, "Miku"), avatar(3, "Rin"));
    let mut source = MemorySource::default();
    source.insert("Assets/Scene.unity", scene.into_bytes());
    let project = avatar_vpm::UnityProject::load(&source, Path::new("")).unwrap();
    let reports = analyze_project_in(&source, &project).unwrap();

    let sources: Vec<&str> = reports.iter().map(|r| r.source.as_str()).collect();
    assert_eq!(
        sources,
        ["Assets/Scene.unity (Miku)", "Assets/Scene.unity (Rin)"]
    );
    for report in &reports {
        let value = |metric| {
            report
                .stats
                .iter()
                .find(|s| s.metric == metric)
                .unwrap()
                .value
        };
        assert_eq!(value(Metric::Lights), 0);
        assert_eq!(value(Metric::PhysicsColliders), 1);
    }
}

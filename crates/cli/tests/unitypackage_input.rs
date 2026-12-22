//! `avatar lint|stats|describe <file.unitypackage>` reads the archive directly and reports the same
//! asset problems as the project it was exported from.

use std::path::{Path, PathBuf};
use std::process::Command;

use avatar_testkit::corpus;
use serde_json::Value;

/// Export a fixture project's `Assets/` as a `.unitypackage`.
fn export(project: &str) -> PathBuf {
    let root = corpus(format!("projects/{project}"));
    let gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut tar = tar::Builder::new(gz);
    let mut add = |name: String, data: &[u8]| {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, name, data).unwrap();
    };
    for (i, path) in avatar_unity_yaml::walk_assets(&root.join("Assets"))
        .into_iter()
        .enumerate()
    {
        if path.extension().is_some_and(|e| e == "meta") {
            continue;
        }
        // Some fixture assets ship without a `.meta`; give those a made-up archive guid.
        let meta = std::fs::read(avatar_unity_yaml::meta_path(&path)).ok();
        let guid = meta
            .as_deref()
            .and_then(|m| avatar_unity_yaml::meta_guid(std::str::from_utf8(m).ok()?))
            .unwrap_or_else(|| format!("f{i:031x}"));
        let rel = avatar_unity_yaml::relative(&root, &path);
        add(format!("{guid}/pathname"), rel.as_bytes());
        add(format!("{guid}/asset"), &std::fs::read(&path).unwrap());
        if let Some(meta) = meta {
            add(format!("{guid}/asset.meta"), &meta);
        }
    }
    let bytes = tar.into_inner().unwrap().finish().unwrap();
    let out = std::env::temp_dir().join(format!("{project}-{}.unitypackage", std::process::id()));
    std::fs::write(&out, bytes).unwrap();
    out
}

fn json(verb: &str, path: &Path) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_avatar"))
        .args([verb, "--json"])
        .arg(path)
        .output()
        .unwrap();
    serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("{verb}: {e}\n{}", String::from_utf8_lossy(&out.stderr)))
}

#[test]
fn package_reports_match_the_project() {
    let project = corpus("projects/AvatarProject");
    let package = export("AvatarProject");

    assert_eq!(json("stats", &project), json("stats", &package));

    let on_disk = json("lint", &project);
    let packed = json("lint", &package);
    assert_eq!(packed["descriptors"], on_disk["descriptors"]);
    // The same findings, except that an asset missing from the project is only a note here: the
    // package may count on another one being installed.
    let on_disk = on_disk["diagnostics"].as_array().unwrap();
    let packed = packed["diagnostics"].as_array().unwrap();
    assert_eq!(packed.len(), on_disk.len());
    let mut absent = 0;
    for (packed, on_disk) in packed.iter().zip(on_disk) {
        if on_disk["message"]
            .as_str()
            .unwrap()
            .contains("missing from the project")
        {
            assert_eq!(packed["code"], on_disk["code"]);
            assert_eq!(packed["severity"], "Info");
            absent += 1;
        } else {
            assert_eq!(packed, on_disk);
        }
    }
    assert!(absent > 0);
    assert_eq!(json("describe", &package)["target"], "project");

    std::fs::remove_file(package).unwrap();
}

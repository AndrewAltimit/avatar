//! The fast loaders skip bulk arrays; they must still agree with fully decoding the file.
//!
//! Runs on the synthetic avatars, and on a real file when `AVATAR_SAMPLE_FBX` names one.

use std::io::Cursor;

use avatar_fbx::{FbxDocument, FbxScene, count_triangles};

fn assert_agrees(bytes: &[u8]) -> u64 {
    let document = FbxDocument::from_bytes(bytes).unwrap();
    let scene = FbxScene::from_bytes(bytes).unwrap();
    // Not `assert_eq!`: a mismatch in a real file would print megabytes.
    assert!(
        format!("{:?}", document.scene()) == format!("{scene:?}"),
        "the skimmed scene differs from the decoded one"
    );
    let meshes = document.meshes().unwrap();
    let decoded: u64 = meshes.iter().map(|m| (m.indices.len() / 3) as u64).sum();
    assert_eq!(
        count_triangles(Cursor::new(bytes), "test").unwrap(),
        decoded
    );
    decoded
}

#[test]
fn synthetic_avatars() {
    assert_agrees(&avatar_testkit::fbx::humanoid_skeleton());
    assert!(assert_agrees(&avatar_testkit::fbx::humanoid_skinned()) > 0);
}

#[test]
fn sample_file() {
    let Ok(path) = std::env::var("AVATAR_SAMPLE_FBX") else {
        eprintln!("skip: AVATAR_SAMPLE_FBX not set");
        return;
    };
    assert_agrees(&std::fs::read(path).unwrap());
}

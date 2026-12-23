//! Emit a non-standard (Mixamo-named) humanoid skeleton as a binary FBX, for the Unity
//! acceptance workflow. We never commit an FBX (`.gitignore` blocks `*.fbx`), so CI generates
//! the fixture, runs `avatar armature fix` over it, and feeds the *repaired* file to Unity.
//!
//! ```sh
//! cargo run -p avatar-fbx --example emit_broken_rig -- /tmp/broken.fbx
//! ```
//!
//! The rig carries the full required humanoid bone set under `mixamorig:` names, so after
//! `armature fix` renames them to canonical Unity names the result is humanoid-ready. It is a
//! skeleton only (no mesh), standing in a T-pose: humanoid avatar configuration in Unity keys on
//! the transform hierarchy, so this is the minimal fixture that exercises the rename + writer
//! round-trip. Unlike the fixtures of the unit tests it has the header, definitions and footer code
//! Autodesk's FBX SDK insists on; without them the SDK reports a corrupt or an empty file. If a real
//! Unity run rejects a mesh-less skeleton, the follow-up is to add a one-triangle skinned mesh here
//! — see docs/reference/armature-repair.md.

use std::io::Cursor;

use fbxcel::low::FbxVersion;
use fbxcel::tree::v7400::Tree;
use fbxcel::tree_v7400;
use fbxcel::writer::v7400::binary::{FbxFooter, Writer};

/// `FileId`, `CreationTime` and the footer code go together: without a matching set the FBX SDK calls
/// the file corrupted. These are the constants Blender's exporter uses.
const FILE_ID: [u8; 16] = [
    0x28, 0xb3, 0x2a, 0xeb, 0xb6, 0x24, 0xcc, 0xc2, 0xbf, 0xc8, 0xb0, 0x2a, 0xa9, 0x2b, 0xfc, 0xf1,
];
const CREATION_TIME: &str = "1970-01-01 10:00:00:000";
const FOOTER_CODE: [u8; 16] = [
    0xfa, 0xbc, 0xab, 0x09, 0xd0, 0xc8, 0xd4, 0x66, 0xb1, 0x76, 0xfb, 0x83, 0x1c, 0xf7, 0x26, 0x7e,
];

/// Name, parent (an index into this table, 1-based; 0 is the scene) and offset from it in cm, Y up.
const BONES: [(&str, i64, [f64; 3]); 15] = [
    ("Hips", 0, [0.0, 100.0, 0.0]),
    ("Spine", 1, [0.0, 15.0, 0.0]),
    ("Head", 2, [0.0, 45.0, 0.0]),
    ("LeftArm", 2, [18.0, 32.0, 0.0]),
    ("LeftForeArm", 4, [26.0, 0.0, 0.0]),
    ("LeftHand", 5, [25.0, 0.0, 0.0]),
    ("RightArm", 2, [-18.0, 32.0, 0.0]),
    ("RightForeArm", 7, [-26.0, 0.0, 0.0]),
    ("RightHand", 8, [-25.0, 0.0, 0.0]),
    ("LeftUpLeg", 1, [9.0, -6.0, 0.0]),
    ("LeftLeg", 10, [0.0, -43.0, 0.0]),
    ("LeftFoot", 11, [0.0, -43.0, 0.0]),
    ("RightUpLeg", 1, [-9.0, -6.0, 0.0]),
    ("RightLeg", 13, [0.0, -43.0, 0.0]),
    ("RightFoot", 14, [0.0, -43.0, 0.0]),
];

fn broken_rig() -> Tree {
    let count = BONES.len() as i32;
    let mut tree = tree_v7400! {
        FBXHeaderExtension: {
            FBXHeaderVersion: [1003i32] {},
            FBXVersion: [7400i32] {},
        },
        FileId: [&FILE_ID[..]] {},
        CreationTime: [CREATION_TIME] {},
        Definitions: {
            Version: [100i32] {},
            Count: [count] {},
            ObjectType: ["Model"] {
                Count: [count] {},
            },
        },
    };
    let root = tree.root().node_id();
    let objects = tree.append_new(root, "Objects");
    let connections = tree.append_new(root, "Connections");
    for (id, (name, parent, [x, y, z])) in (1i64..).zip(BONES) {
        let model = tree.append_new(objects, "Model");
        tree.append_attribute(model, id);
        tree.append_attribute(model, format!("mixamorig:{name}\u{0}\u{1}Model"));
        tree.append_attribute(model, "LimbNode");
        let properties = tree.append_new(model, "Properties70");
        let p = tree.append_new(properties, "P");
        for text in ["Lcl Translation", "Lcl Translation", "", "A"] {
            tree.append_attribute(p, text);
        }
        for offset in [x, y, z] {
            tree.append_attribute(p, offset);
        }
        let connection = tree.append_new(connections, "C");
        tree.append_attribute(connection, "OO");
        tree.append_attribute(connection, id);
        tree.append_attribute(connection, parent);
    }
    tree
}

fn main() {
    let out = match std::env::args().nth(1) {
        Some(p) => p,
        None => {
            eprintln!("usage: emit_broken_rig <output.fbx>");
            std::process::exit(2);
        }
    };

    let mut w = Writer::new(Cursor::new(Vec::new()), FbxVersion::V7_4).expect("create writer");
    w.write_tree(&broken_rig()).expect("write tree");
    let bytes = w
        .finalize_and_flush(&FbxFooter {
            unknown1: Some(&FOOTER_CODE),
            ..Default::default()
        })
        .expect("finalize")
        .into_inner();

    std::fs::write(&out, bytes).expect("write fbx file");
    eprintln!("wrote {out}");
}

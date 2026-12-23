//! Writing an FBX back changes the edited attributes and nothing else.

use std::io::Cursor;

use avatar_fbx::FbxDocument;
use fbxcel::low::{FbxVersion, v7400::ArrayAttributeEncoding};
use fbxcel::tree::v7400::Tree;
use fbxcel::tree_v7400;
use fbxcel::writer::v7400::binary::{FbxFooter, Writer};

const BLENDER_CODE: [u8; 16] = [
    0xfa, 0xbc, 0xab, 0x09, 0xd0, 0xc8, 0xd4, 0x66, 0xb1, 0x76, 0xfb, 0x83, 0x1c, 0xf7, 0x26, 0x7e,
];

/// A mesh whose material layer is `materials`, under a model called `name`.
fn tree(name: &str, mapping: &str, reference: &str, materials: Vec<i32>, unit: f64) -> Tree {
    let model = format!("{name}\u{0}\u{1}Model");
    tree_v7400! {
        CreationTime: ["1970-01-01 10:00:00:000"] {},
        GlobalSettings: {
            Properties70: {
                P: ["UnitScaleFactor", "double", "Number", "", unit] {},
            },
        },
        Objects: {
            Geometry: [20i64, "Body\u{0}\u{1}Geometry", "Mesh"] {
                Vertices: [vec![0.0f64; 18]] {},
                PolygonVertexIndex: [vec![0i32, 1, -3, 3, 4, -6]] {},
                LayerElementMaterial: [0i32] {
                    MappingInformationType: [mapping] {},
                    ReferenceInformationType: [reference] {},
                    Materials: [materials] {},
                },
            },
            Model: [10i64, model, "Mesh"] {
                Shading: [true] {},
            },
        },
        Connections: {
            C: ["OO", 10i64, 0i64] {},
            C: ["OO", 20i64, 10i64] {},
        },
        Takes: {},
    }
}

fn serialize(tree: &Tree, version: FbxVersion, footer: &FbxFooter) -> Vec<u8> {
    let mut w = Writer::new(Cursor::new(Vec::new()), version).unwrap();
    w.write_tree(tree).unwrap();
    w.finalize_and_flush(footer).unwrap().into_inner()
}

/// Patching must arrive at what serializing the edited tree from scratch gives, for a source that
/// was serialized the same way: every offset, length and the footer's alignment included.
#[test]
fn edits_match_a_full_serialization() {
    let footer = FbxFooter {
        unknown1: Some(&BLENDER_CODE),
        ..Default::default()
    };
    for version in [FbxVersion::V7_4, FbxVersion::V7_5] {
        let before = tree("Body", "AllSame", "Direct", vec![0], 1.0);
        let source = serialize(&before, version, &footer);
        let doc = FbxDocument::from_bytes(&source).unwrap();
        assert_eq!(doc.to_bytes().unwrap(), source, "unedited, {version:?}");

        // Every length of name, so every alignment of the footer.
        for len in 0..40 {
            let name = "n".repeat(len);
            let mut doc = doc.clone();
            doc.rename_object(10, &name).unwrap();
            doc.set_polygon_materials(10, &[(1, 3)]).unwrap();
            doc.set_global_setting_f64("UnitScaleFactor", 100.0)
                .unwrap();
            let after = tree(&name, "ByPolygon", "IndexToDirect", vec![0, 3], 100.0);
            let expected = serialize(&after, version, &footer);
            assert_eq!(doc.to_bytes().unwrap(), expected, "{len}, {version:?}");
        }
    }
}

#[test]
fn setting_the_same_value_changes_nothing() {
    let source = serialize(
        &tree("Body", "ByPolygon", "IndexToDirect", vec![0, 1], 1.0),
        FbxVersion::V7_4,
        &FbxFooter {
            unknown1: Some(&BLENDER_CODE),
            ..Default::default()
        },
    );
    let mut doc = FbxDocument::from_bytes(&source).unwrap();
    doc.rename_object(10, "Body").unwrap();
    doc.set_polygon_materials(10, &[(0, 0)]).unwrap();
    doc.set_global_setting_f64("UnitScaleFactor", 1.0).unwrap();
    assert_eq!(doc.to_bytes().unwrap(), source);
}

/// What the node tree doesn't hold survives an edit, and an edited array stays compressed.
#[test]
fn encoding_details_survive_an_edit() {
    let zlib = Some(ArrayAttributeEncoding::Zlib);
    let polygons = 1000;
    let mut w = Writer::new(Cursor::new(Vec::new()), FbxVersion::V7_4).unwrap();
    w.new_node("Objects").unwrap();
    {
        let mut a = w.new_node("Geometry").unwrap();
        a.append_i64(20).unwrap();
        a.append_string_direct("Body\u{0}\u{1}Geometry").unwrap();
        a.append_string_direct("Mesh").unwrap();
    }
    w.new_node("PolygonVertexIndex")
        .unwrap()
        .append_arr_i32_from_iter(zlib, (0..polygons).flat_map(|_| [0, 1, -3]))
        .unwrap();
    w.close_node().unwrap();
    w.new_node("LayerElementMaterial").unwrap();
    w.new_node("MappingInformationType")
        .unwrap()
        .append_string_direct("ByPolygon")
        .unwrap();
    w.close_node().unwrap();
    w.new_node("Materials")
        .unwrap()
        .append_arr_i32_from_iter(zlib, (0..polygons).map(|_| 0))
        .unwrap();
    w.close_node().unwrap();
    w.close_node().unwrap();
    w.close_node().unwrap();
    {
        let mut a = w.new_node("Model").unwrap();
        a.append_i64(10).unwrap();
        a.append_string_direct("Body\u{0}\u{1}Model").unwrap();
        a.append_string_direct("Mesh").unwrap();
    }
    w.new_node("Shading").unwrap().append_bool(true).unwrap();
    w.close_node().unwrap();
    w.close_node().unwrap();
    w.close_node().unwrap();
    w.new_node("Connections").unwrap();
    {
        let mut a = w.new_node("C").unwrap();
        a.append_string_direct("OO").unwrap();
        a.append_i64(20).unwrap();
        a.append_i64(10).unwrap();
    }
    w.close_node().unwrap();
    w.close_node().unwrap();
    let mut source = w
        .finalize_and_flush(&FbxFooter::default())
        .unwrap()
        .into_inner();
    // Blender writes `C` attributes as 0/1 where fbxcel writes a letter.
    let shading = find(&source, b"ShadingCY").unwrap() + 8;
    source[shading] = 1;

    let mut doc = FbxDocument::from_bytes(&source).unwrap();
    assert_eq!(doc.to_bytes().unwrap(), source);
    doc.set_polygon_materials(10, &[(5, 2)]).unwrap();
    let written = doc.to_bytes().unwrap();
    assert!(find(&written, b"ShadingC\x01").is_some());
    assert!(
        written.len() < source.len() + 64,
        "{} from {}: array decompressed",
        written.len(),
        source.len()
    );
    let mut again = FbxDocument::from_bytes(&written).unwrap();
    assert_eq!(again.set_polygon_materials(10, &[(5, 2)]).unwrap(), 0);
}

/// Files written before the footer was preserved are corrupt to the FBX SDK; saving heals them.
#[test]
fn placeholder_footer_code_is_replaced() {
    let tree = tree("Body", "AllSame", "Direct", vec![0], 1.0);
    let damaged = serialize(&tree, FbxVersion::V7_4, &FbxFooter::default());
    let healthy = serialize(
        &tree,
        FbxVersion::V7_4,
        &FbxFooter {
            unknown1: Some(&BLENDER_CODE),
            ..Default::default()
        },
    );
    assert_ne!(damaged, healthy);
    let doc = FbxDocument::from_bytes(&damaged).unwrap();
    assert_eq!(doc.to_bytes().unwrap(), healthy);
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

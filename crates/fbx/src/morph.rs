//! Morph-target (blendshape) extraction: the sparse control-point deltas behind each
//! `BlendShapeChannel`, wired `Geometry(Shape) → BlendShapeChannel → BlendShape → Geometry(Mesh)
//! → Model`.
//!
//! Array contents come from untrusted files, so nothing here assumes `Indexes` and `Vertices`
//! agree with each other or with the mesh: unusable entries are dropped, never indexed blindly.

use std::collections::HashMap;

use fbxcel::low::v7400::AttributeValue;
use fbxcel::tree::v7400::{NodeHandle, Tree};

use crate::mesh::{first_attr, node_f64_array, node_i32_array, object_node_index};
use crate::{BlendshapeChannel, FbxScene};

/// One blendshape channel with the deltas of its full-weight shape — see
/// [`FbxDocument::morph_targets`](crate::FbxDocument::morph_targets).
#[derive(Debug, Clone)]
pub struct MorphTarget {
    /// The channel name — the blendshape name Unity imports.
    pub name: String,
    /// The mesh `Geometry` the channel deforms, when the deformer chain resolves.
    pub geometry_id: Option<i64>,
    /// The `Model` owning that geometry (matches `RawMesh::model_id`), when resolvable.
    pub model_id: Option<i64>,
    /// The name of that `Model`, when resolvable.
    pub mesh_model_name: Option<String>,
    /// Control points the shape moves, parallel to `deltas`. File order; every index is in range
    /// for the owning geometry (when that resolves). A malformed file may repeat an index.
    pub indexes: Vec<u32>,
    /// Offset of each control point at 100% weight, in the geometry's raw control-point space.
    /// Always finite and non-zero.
    pub deltas: Vec<[f32; 3]>,
}

/// Every channel's morph target, in [`FbxScene::blendshape_channels`] order (one entry each).
pub(crate) fn extract_morph_targets(tree: &Tree, scene: &FbxScene) -> Vec<MorphTarget> {
    let id_to_node = object_node_index(&tree.root());
    let node = |id: i64| id_to_node.get(&id).map(|n| n.to_handle(tree));
    // Many channels share one geometry; look its control-point count up once.
    let mut point_counts: HashMap<i64, Option<usize>> = HashMap::new();

    scene
        .blendshape_channels()
        .into_iter()
        .map(|channel| {
            let BlendshapeChannel {
                id,
                name,
                geometry_id,
                mesh_model_name,
            } = channel;
            let point_count = geometry_id.and_then(|g| {
                *point_counts
                    .entry(g)
                    .or_insert_with(|| node(g).and_then(|n| control_point_count(&n)))
            });
            let shapes: Vec<NodeHandle> = scene
                .children_of(id)
                .into_iter()
                .filter(|&c| scene.object(c).is_some_and(|o| o.subclass == "Shape"))
                .filter_map(node)
                .collect();
            let full_weights = node(id).and_then(|n| node_f64_array(&n, "FullWeights"));
            let (indexes, deltas) = full_weight_shape(shapes.len(), full_weights.as_deref())
                .map(|i| read_shape(&shapes[i], point_count))
                .unwrap_or_default();
            MorphTarget {
                name,
                geometry_id,
                model_id: geometry_id
                    .and_then(|g| scene.parent_of(g))
                    .filter(|&m| scene.object(m).is_some_and(|o| o.is_model())),
                mesh_model_name,
                indexes,
                deltas,
            }
        })
        .collect()
}

/// Which of a channel's shapes is the full-weight target. A progressive channel has several
/// in-between shapes with one `FullWeights` entry each; the greatest is the end of the slider.
/// Without a usable weight for any shape, the last one is taken (exporters write them ascending).
/// `FullWeights` is ignored for a single shape: Blender stores per-vertex group weights there.
fn full_weight_shape(shapes: usize, full_weights: Option<&[f64]>) -> Option<usize> {
    let last = shapes.checked_sub(1)?;
    if last == 0 {
        return Some(0);
    }
    full_weights
        .unwrap_or_default()
        .iter()
        .take(shapes)
        .enumerate()
        .filter(|(_, w)| w.is_finite())
        .max_by(|a, b| a.1.total_cmp(b.1))
        .map(|(i, _)| i)
        .or(Some(last))
}

/// Read a `Shape` geometry's `Indexes` + `Vertices` (offsets). A shape without `Indexes` gives
/// nothing: there is no way to tell which control points its offsets belong to.
fn read_shape(shape: &NodeHandle, point_count: Option<usize>) -> (Vec<u32>, Vec<[f32; 3]>) {
    let indexes = node_i32_array(shape, "Indexes").unwrap_or_default();
    let vertices = node_f64_array(shape, "Vertices").unwrap_or_default();
    indexes
        .iter()
        .zip(vertices.as_chunks::<3>().0)
        .filter_map(|(&i, v)| {
            let i = u32::try_from(i).ok()?;
            let in_range = point_count.is_none_or(|n| (i as usize) < n);
            let d = v.map(|c| c as f32);
            (in_range && d.iter().all(|c| c.is_finite()) && d != [0.0; 3]).then_some((i, d))
        })
        .unzip()
}

fn control_point_count(geometry: &NodeHandle) -> Option<usize> {
    match first_attr(geometry, "Vertices")? {
        AttributeValue::ArrF64(a) => Some(a.len() / 3),
        AttributeValue::ArrF32(a) => Some(a.len() / 3),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FbxDocument;
    use fbxcel::tree_v7400;

    /// A 4-point quad with one channel per malformed/ordinary shape layout.
    fn targets() -> Vec<MorphTarget> {
        let tree = tree_v7400! {
            Objects: {
                Model: [10i64, "Face\u{0}\u{1}Model", "Mesh"] {},
                Geometry: [20i64, "Face\u{0}\u{1}Geometry", "Mesh"] {
                    Vertices: [vec![0.0f64, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 1.0, 0.0]] {},
                    PolygonVertexIndex: [vec![0i32, 1, 2, -4]] {},
                },
                Deformer: [30i64, "Shapes\u{0}\u{1}Deformer", "BlendShape"] {},
                Deformer: [41i64, "plain\u{0}\u{1}SubDeformer", "BlendShapeChannel"] {
                    // Blender: one entry per moved vertex, not per shape.
                    FullWeights: [vec![100.0f64, 50.0, 100.0]] {},
                },
                Geometry: [51i64, "plain\u{0}\u{1}Geometry", "Shape"] {
                    Indexes: [vec![1i32, 3, 2]] {},
                    Vertices: [vec![0.0f64, 0.0, 0.5, 0.0, 0.0, 0.0, -1.0, 0.0, 0.0]] {},
                },
                Deformer: [42i64, "progressive\u{0}\u{1}SubDeformer", "BlendShapeChannel"] {
                    FullWeights: [vec![100.0f64, 50.0]] {},
                },
                Geometry: [52i64, "full\u{0}\u{1}Geometry", "Shape"] {
                    Indexes: [vec![0i32]] {},
                    Vertices: [vec![0.0f32, 2.0, 0.0]] {},
                },
                Geometry: [53i64, "half\u{0}\u{1}Geometry", "Shape"] {
                    Indexes: [vec![0i32]] {},
                    Vertices: [vec![0.0f64, 1.0, 0.0]] {},
                },
                Deformer: [43i64, "hostile\u{0}\u{1}SubDeformer", "BlendShapeChannel"] {},
                Geometry: [54i64, "hostile\u{0}\u{1}Geometry", "Shape"] {
                    // Negative, out-of-range, NaN, f32-overflowing, fine, then no vertices left
                    // (and a trailing partial triple).
                    Indexes: [vec![-1i32, 4, 0, 1, 2, 3, i32::MAX]] {},
                    Vertices: [vec![
                        1.0f64, 1.0, 1.0,  1.0, 1.0, 1.0,  f64::NAN, 0.0, 0.0,
                        1e300, 0.0, 0.0,  0.0, 0.0, 3.0,  9.0, 9.0,
                    ]] {},
                },
                Deformer: [44i64, "no_indexes\u{0}\u{1}SubDeformer", "BlendShapeChannel"] {},
                Geometry: [55i64, "no_indexes\u{0}\u{1}Geometry", "Shape"] {
                    Vertices: [vec![1.0f64, 1.0, 1.0]] {},
                },
                Deformer: [45i64, "wrong_types\u{0}\u{1}SubDeformer", "BlendShapeChannel"] {
                    FullWeights: ["nope"] {},
                },
                Geometry: [56i64, "wrong_types\u{0}\u{1}Geometry", "Shape"] {
                    Indexes: [vec![1.0f64]] {},
                    Vertices: ["nope"] {},
                },
                Deformer: [46i64, "no_shape\u{0}\u{1}SubDeformer", "BlendShapeChannel"] {},
                Deformer: [47i64, "orphan\u{0}\u{1}SubDeformer", "BlendShapeChannel"] {},
            },
            Connections: {
                C: ["OO", 20i64, 10i64] {},
                C: ["OO", 30i64, 20i64] {},
                C: ["OO", 41i64, 30i64] {},
                C: ["OO", 42i64, 30i64] {},
                C: ["OO", 43i64, 30i64] {},
                C: ["OO", 44i64, 30i64] {},
                C: ["OO", 45i64, 30i64] {},
                C: ["OO", 46i64, 30i64] {},
                C: ["OO", 51i64, 41i64] {},
                C: ["OO", 52i64, 42i64] {},
                C: ["OO", 53i64, 42i64] {},
                C: ["OO", 54i64, 43i64] {},
                C: ["OO", 55i64, 44i64] {},
                C: ["OO", 56i64, 45i64] {},
            },
        };
        let version = fbxcel::low::FbxVersion::V7_4;
        FbxDocument { version, tree }.morph_targets()
    }

    fn target(name: &str) -> MorphTarget {
        targets().into_iter().find(|t| t.name == name).unwrap()
    }

    #[test]
    fn reads_sparse_deltas_and_owner() {
        let t = target("plain");
        assert_eq!(t.geometry_id, Some(20));
        assert_eq!(t.model_id, Some(10));
        assert_eq!(t.mesh_model_name.as_deref(), Some("Face"));
        // Control point 3 doesn't move, so it isn't listed.
        assert_eq!(t.indexes, [1, 2]);
        assert_eq!(t.deltas, [[0.0, 0.0, 0.5], [-1.0, 0.0, 0.0]]);
    }

    #[test]
    fn progressive_channel_uses_the_full_weight_shape() {
        assert_eq!(target("progressive").deltas, [[0.0, 2.0, 0.0]]);
        assert_eq!(full_weight_shape(0, None), None);
        assert_eq!(full_weight_shape(3, None), Some(2));
        assert_eq!(full_weight_shape(3, Some(&[f64::NAN])), Some(2));
        assert_eq!(full_weight_shape(2, Some(&[50.0, 100.0, 900.0])), Some(1));
    }

    #[test]
    fn malformed_arrays_drop_only_the_bad_entries() {
        let t = target("hostile");
        assert_eq!(t.indexes, [2]);
        assert_eq!(t.deltas, [[0.0, 0.0, 3.0]]);
        for name in ["no_indexes", "wrong_types", "no_shape", "orphan"] {
            let t = target(name);
            assert!(t.indexes.is_empty() && t.deltas.is_empty(), "{name}");
        }
        assert_eq!(target("orphan").geometry_id, None);
    }

    #[test]
    fn order_matches_blendshape_channels() {
        let names: Vec<String> = targets().into_iter().map(|t| t.name).collect();
        assert_eq!(
            names,
            [
                "plain",
                "progressive",
                "hostile",
                "no_indexes",
                "wrong_types",
                "no_shape",
                "orphan"
            ]
        );
    }
}

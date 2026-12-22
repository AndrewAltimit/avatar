//! Loading an FBX without decoding its bulk data.
//!
//! Nearly all of an avatar FBX is compressed arrays (positions, normals, weights, blendshape deltas)
//! and embedded textures, and decoding them is nearly all of the load time. The read view
//! ([`FbxScene`]) needs none of it, so [`skim_tree`] seeks past every payload the caller didn't ask
//! for: a 176 MB file goes from seconds to milliseconds.

use std::io::{Read, Seek};

use anyhow::{Context, Result, bail};
use fbxcel::low::FbxVersion;
use fbxcel::low::v7400::AttributeValue;
use fbxcel::pull_parser::any::AnyParser;
use fbxcel::pull_parser::v7400::{Event, LoadAttribute};
use fbxcel::pull_parser::{Result as PullResult, v7400::attribute::loaders::DirectLoader};
use fbxcel::tree::v7400::Tree;

use crate::mesh::{first_attr, node_i32_array, object_node_index};
use crate::{FbxScene, MAX_NODE_DEPTH, UNSUPPORTED_VERSION};

/// Reads scalars and strings; drops arrays and blobs, unless this is a node to `keep`.
#[derive(Debug, Clone, Copy)]
struct Skim {
    keep: bool,
}

impl LoadAttribute for Skim {
    type Output = AttributeValue;

    fn expecting(&self) -> String {
        "any type".into()
    }
    fn load_bool(self, v: bool) -> PullResult<AttributeValue> {
        Ok(AttributeValue::Bool(v))
    }
    fn load_i16(self, v: i16) -> PullResult<AttributeValue> {
        Ok(AttributeValue::I16(v))
    }
    fn load_i32(self, v: i32) -> PullResult<AttributeValue> {
        Ok(AttributeValue::I32(v))
    }
    fn load_i64(self, v: i64) -> PullResult<AttributeValue> {
        Ok(AttributeValue::I64(v))
    }
    fn load_f32(self, v: f32) -> PullResult<AttributeValue> {
        Ok(AttributeValue::F32(v))
    }
    fn load_f64(self, v: f64) -> PullResult<AttributeValue> {
        Ok(AttributeValue::F64(v))
    }
    fn load_seq_bool(
        self,
        _: impl Iterator<Item = PullResult<bool>>,
        _: usize,
    ) -> PullResult<AttributeValue> {
        Ok(AttributeValue::ArrBool(Vec::new()))
    }
    fn load_seq_i32(
        self,
        iter: impl Iterator<Item = PullResult<i32>>,
        _: usize,
    ) -> PullResult<AttributeValue> {
        Ok(AttributeValue::ArrI32(if self.keep {
            iter.collect::<PullResult<_>>()?
        } else {
            Vec::new()
        }))
    }
    fn load_seq_i64(
        self,
        iter: impl Iterator<Item = PullResult<i64>>,
        _: usize,
    ) -> PullResult<AttributeValue> {
        Ok(AttributeValue::ArrI64(if self.keep {
            iter.collect::<PullResult<_>>()?
        } else {
            Vec::new()
        }))
    }
    /// Float arrays leave their element count behind, as an `I64`: counting triangles needs to know
    /// how many positions there are, not what they are.
    fn load_seq_f32(
        self,
        _: impl Iterator<Item = PullResult<f32>>,
        len: usize,
    ) -> PullResult<AttributeValue> {
        Ok(AttributeValue::I64(len as i64))
    }
    fn load_seq_f64(
        self,
        _: impl Iterator<Item = PullResult<f64>>,
        len: usize,
    ) -> PullResult<AttributeValue> {
        Ok(AttributeValue::I64(len as i64))
    }
    fn load_binary(self, _: impl Read, _: u64) -> PullResult<AttributeValue> {
        Ok(AttributeValue::Binary(Vec::new()))
    }
    fn load_string(self, reader: impl Read, len: u64) -> PullResult<AttributeValue> {
        DirectLoader.load_string(reader, len)
    }
}

/// The node tree with array and blob payloads left out, except integer arrays of nodes in `keep`.
fn skim_tree<R: Read + Seek>(reader: R, src: &str, keep: &[&str]) -> Result<(FbxVersion, Tree)> {
    let parsing = || format!("parsing FBX {src}");
    let AnyParser::V7400(mut parser) =
        AnyParser::from_seekable_reader(reader).with_context(parsing)?
    else {
        bail!(UNSUPPORTED_VERSION);
    };
    let version = parser.fbx_version();
    let mut tree = Tree::default();
    let mut open = vec![tree.root().node_id()];
    loop {
        match parser.next_event().with_context(parsing)? {
            Event::StartNode(start) => {
                let Some(&parent) = open.last() else {
                    bail!("malformed FBX {src}: unbalanced nodes");
                };
                let node = tree.append_new(parent, start.name());
                let loader = Skim {
                    keep: keep.contains(&start.name()),
                };
                let attributes = start
                    .attributes()
                    .into_iter(std::iter::repeat(loader))
                    .collect::<PullResult<Vec<_>>>()
                    .with_context(parsing)?;
                tree.set_attributes_vec(node, attributes);
                open.push(node);
                if open.len() > MAX_NODE_DEPTH + 1 {
                    bail!(
                        "FBX {src} exceeds the maximum supported node nesting depth \
                         ({MAX_NODE_DEPTH}); refusing to process a pathologically nested file"
                    );
                }
            }
            Event::EndNode => {
                open.pop();
            }
            Event::EndFbx(_) => return Ok((version, tree)),
        }
    }
}

impl FbxScene {
    /// Parse a binary FBX scene from any seekable reader. Array payloads are skipped, not checked:
    /// a file whose geometry is corrupt still yields its objects and connections.
    pub fn from_reader<R: Read + Seek>(reader: R, src: &str) -> Result<Self> {
        let (version, tree) = skim_tree(reader, src, &[])?;
        Ok(Self::from_tree_ref(
            &tree,
            crate::fbx_version_to_u32(version),
        ))
    }
}

/// Triangles in the file: what summing [`FbxDocument::meshes`](crate::FbxDocument::meshes) gives,
/// without decoding positions, normals, UVs, skin weights or blendshapes.
pub fn count_triangles<R: Read + Seek>(reader: R, src: &str) -> Result<u64> {
    let (version, tree) = skim_tree(reader, src, &["PolygonVertexIndex"])?;
    let scene = FbxScene::from_tree_ref(&tree, crate::fbx_version_to_u32(version));
    let nodes = object_node_index(&tree.root());
    let count = |geometry_id: i64| {
        let node = nodes.get(&geometry_id)?.to_handle(&tree);
        let &AttributeValue::I64(coordinates) = first_attr(&node, "Vertices")? else {
            return None;
        };
        let polygon_vertices = node_i32_array(&node, "PolygonVertexIndex")?;
        Some(triangles_in(&polygon_vertices, coordinates))
    };
    Ok(scene
        .objects
        .iter()
        .filter(|o| o.node_name == "Geometry")
        .filter_map(|o| count(o.id))
        .sum())
}

/// The triangle count `mesh::triangulate` arrives at: a fan per polygon (ended by a negative index),
/// with corners pointing past the last control point dropped.
fn triangles_in(polygon_vertices: &[i32], coordinates: i64) -> u64 {
    let control_points = coordinates / 3;
    let valid = |raw: i32| u64::from(i64::from(if raw < 0 { !raw } else { raw }) < control_points);
    let corners: u64 = polygon_vertices
        .split_inclusive(|&raw| raw < 0)
        .filter(|polygon| polygon.last().is_some_and(|&raw| raw < 0))
        .map(|polygon| {
            polygon
                .get(1..)
                .unwrap_or_default()
                .windows(2)
                .map(|edge| valid(polygon[0]) + valid(edge[0]) + valid(edge[1]))
                .sum::<u64>()
        })
        .sum();
    corners / 3
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_fans_and_drops_what_triangulate_drops() {
        for (indices, control_points) in [
            (vec![0, 1, -3], 3),                         // a triangle
            (vec![0, 1, 2, -4, 0, 1, 2, 3, -5], 5),      // a quad and a pentagon
            (vec![0, -2, -1], 3),                        // an edge and a point: no area
            (vec![0, 1, 2], 3),                          // never closed
            (vec![0, 1, -10, 0, 1, -3], 3),              // a corner past the end
            (vec![0, 1, 9, -4, 9, 9, -10, 0, 1, -3], 4), // several of them
            (vec![], 0),
        ] {
            let vertices = vec![0.0; control_points * 3];
            assert_eq!(
                triangles_in(&indices, vertices.len() as i64),
                (crate::mesh::triangulate(&vertices, &indices).indices.len() / 3) as u64,
                "{indices:?}"
            );
        }
    }
}

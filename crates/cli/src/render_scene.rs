//! Glue between the importers (FBX/glTF) and the `avatar-render` GPU layer: load an avatar's
//! geometry at rest pose into a renderable [`Scene`]. World-scene loading is added alongside this.

use std::path::Path;

use anyhow::{Context, Result, bail};
use avatar_armature::{HumanBone, Skeleton};
use avatar_mesh::RawMesh;
use avatar_render::{Camera, Light, RenderMesh, Scene, Texture};
use glam::{Mat4, Quat, Vec3};

use crate::project_materials::ProjectMaterials;
use crate::texture::{SlotStyle, TextureSet, split_by_material};

/// A chain-length preview: scale the offsets of every bone *below* the bones matching `hinge`
/// (a name, `*` wildcards allowed — `Skirt_0_*`) by `factor`, and let the skinned mesh follow.
/// This is exactly the edit `avatar physbone stretch` makes to a prefab, previewed on the FBX
/// before any Unity round trip.
#[derive(Debug, Clone, PartialEq)]
pub struct BoneStretch {
    pub hinge: String,
    pub factor: f32,
}

impl BoneStretch {
    /// Parse `HINGE:FACTOR` (e.g. `Skirt_0_*:1.5`).
    pub fn parse(s: &str) -> Result<Self> {
        let Some((h, f)) = s.rsplit_once(':') else {
            bail!("--stretch '{s}' is not HINGE:FACTOR (e.g. 'Skirt_0_*:1.5')");
        };
        let factor: f32 = f
            .trim()
            .parse()
            .map_err(|_| anyhow::anyhow!("--stretch factor '{f}' is not a number"))?;
        if !(factor.is_finite() && factor > 0.0) {
            bail!("--stretch factor must be > 0 (got {factor})");
        }
        let hinge = h.trim().to_string();
        if hinge.is_empty() {
            bail!("--stretch '{s}' names no bone");
        }
        Ok(BoneStretch { hinge, factor })
    }

    fn matches(&self, name: &str) -> bool {
        glob_match(&self.hinge, name)
    }
}

/// A blendshape to show: every channel matching `name` (`*` wildcards) at `weight` percent.
#[derive(Debug, Clone, PartialEq)]
pub struct BlendshapeWeight {
    pub name: String,
    pub weight: f32,
}

impl BlendshapeWeight {
    /// Parse `NAME:WEIGHT`, or `NAME` alone for 100.
    pub fn parse(s: &str) -> Result<Self> {
        let (name, weight) = match s.rsplit_once(':') {
            Some((name, w)) => match w.trim().parse::<f32>() {
                Ok(weight) => (name, weight),
                Err(_) => bail!("--blendshape weight '{w}' is not a number"),
            },
            None => (s, 100.0),
        };
        if name.trim().is_empty() || !weight.is_finite() {
            bail!("--blendshape '{s}' is not NAME:WEIGHT (e.g. 'vrc.v_aa:100')");
        }
        Ok(BlendshapeWeight {
            name: name.trim().to_string(),
            weight,
        })
    }
}

/// Move the control points of `meshes` by the blendshapes asked for. Returns how many channels that
/// were; a name that matches none is an error.
fn apply_blendshapes(
    doc: &avatar_fbx::FbxDocument,
    meshes: &mut [RawMesh],
    shapes: &[BlendshapeWeight],
) -> Result<usize> {
    let targets = doc.morph_targets();
    let mut applied = 0;
    let mut before: Vec<Option<Vec<Vec3>>> = vec![None; meshes.len()];
    for shape in shapes {
        let matching = targets.iter().filter(|t| glob_match(&shape.name, &t.name));
        let mut found = 0;
        for target in matching {
            found += 1;
            let mut offsets: std::collections::HashMap<u32, Vec3> = Default::default();
            for (&cp, d) in target.indexes.iter().zip(&target.deltas) {
                offsets.insert(cp, Vec3::from(*d) * (shape.weight / 100.0));
            }
            let owned = |m: &RawMesh| target.model_id == Some(m.model_id);
            for (i, m) in meshes.iter_mut().enumerate().filter(|(_, m)| owned(m)) {
                before[i].get_or_insert_with(|| point_normals(m));
                for (p, cp) in m.positions.iter_mut().zip(&m.control_point_of_vertex) {
                    if let Some(d) = offsets.get(cp) {
                        *p = (Vec3::from(*p) + *d).into();
                    }
                }
            }
        }
        if found == 0 {
            let name = shape.name.to_lowercase();
            let mut names: Vec<&str> = targets.iter().map(|t| t.name.as_str()).collect();
            names.sort_by_key(|n| !n.to_lowercase().contains(name.trim_matches('*')));
            names.truncate(8);
            bail!(
                "no blendshape matches '{}' (of {}: {}{})",
                shape.name,
                targets.len(),
                names.join(", "),
                if targets.len() > 8 { ", ..." } else { "" }
            );
        }
        applied += found;
    }
    // Turn the file's normals the way the surface under them turned.
    for (m, before) in meshes.iter_mut().zip(before) {
        let Some(before) = before else { continue };
        let after = point_normals(m);
        let Some(normals) = &mut m.normals else {
            continue;
        };
        for (n, &cp) in normals.iter_mut().zip(&m.control_point_of_vertex) {
            let (from, to) = (before[cp as usize], after[cp as usize]);
            if from != to && from != Vec3::ZERO && to != Vec3::ZERO {
                *n = (Quat::from_rotation_arc(from, to) * Vec3::from(*n)).into();
            }
        }
    }
    Ok(applied)
}

/// Smooth normal of every control point, whatever vertices it was split into.
fn point_normals(m: &RawMesh) -> Vec<Vec3> {
    let mut points = vec![[0.0; 3]; m.control_point_count()];
    for (p, &cp) in m.positions.iter().zip(&m.control_point_of_vertex) {
        points[cp as usize] = *p;
    }
    let corner = |&v: &u32| m.control_point_of_vertex.get(v as usize).copied();
    let indices: Vec<u32> = m.indices.iter().map(|v| corner(v).unwrap_or(0)).collect();
    let normals = avatar_render::compute_normals(&points, &indices);
    normals.into_iter().map(Vec3::from).collect()
}

/// `*`-wildcard match (no other metacharacters).
fn glob_match(pattern: &str, text: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == text;
    }
    let mut rest = text;
    for (i, part) in parts.iter().enumerate() {
        if i == 0 {
            let Some(r) = rest.strip_prefix(part) else {
                return false;
            };
            rest = r;
        } else if i == parts.len() - 1 {
            return rest.ends_with(part);
        } else if part.is_empty() {
            continue;
        } else {
            let Some(pos) = rest.find(part) else {
                return false;
            };
            rest = &rest[pos + part.len()..];
        }
    }
    true
}

/// How to pose an FBX avatar for a preview render, instead of its rest/bind pose. Both are the
/// prefab-side edits (`avatar physbone stretch|flare|…`) seen from the FBX: `stretch` re-applies a
/// chain stretch by hinge name; `pose_prefab` takes every bone's local TRS from a Unity prefab
/// (matched by GameObject name), so *whatever* the prefab's transforms say — a stretched skirt,
/// re-angled chains, hand-posed bones — is what gets drawn.
#[derive(Debug, Clone, Default)]
pub struct AvatarPose {
    pub stretch: Vec<BoneStretch>,
    pub pose_prefab: Option<std::path::PathBuf>,
    pub blendshapes: Vec<BlendshapeWeight>,
}

impl AvatarPose {
    fn is_rest(&self) -> bool {
        self.stretch.is_empty() && self.pose_prefab.is_none()
    }
}

/// Bone-name → local TRS (Unity space) read from a prefab, for [`apply_pose`].
fn prefab_locals(
    path: &Path,
) -> Result<std::collections::HashMap<String, avatar_migrate::math::Trs>> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("reading --pose prefab {}", path.display()))?;
    let rw = avatar_migrate::rewrite::PrefabRewriter::new(&text)
        .with_context(|| format!("parsing --pose prefab {}", path.display()))?;
    let scene = rw.scene();
    let mut by_name: std::collections::HashMap<String, Vec<avatar_migrate::math::Trs>> =
        std::collections::HashMap::new();
    for tr in scene.transforms.values() {
        let name = scene.name_of_transform(tr.file_id).to_string();
        by_name.entry(name).or_default().push(tr.local);
    }
    // Ambiguous names (several objects) are skipped rather than guessed.
    Ok(by_name
        .into_iter()
        .filter_map(|(n, v)| (v.len() == 1).then(|| (n, v[0])))
        .collect())
}

/// Pose skinned FBX meshes per [`AvatarPose`] and CPU-skin each mesh's raw control points through
/// the resulting palette. Only the **delta** from rest is applied — per bone `G⁻¹ · world(pose) ·
/// world(rest)⁻¹ · G`, `G` the mesh node's global transform (the space its raw control points live
/// in) — so untouched geometry is byte-identical to the rest render and the untrusted per-cluster
/// bind `Transform`s are never used. Returns how many bones were changed.
///
/// A prefab pose is Unity's mirrored copy of the FBX hierarchy: Unity negates X on import, which
/// maps a local `(p, q)` to `((-p.x, p.y, p.z), (q.x, -q.y, -q.z, q.w))`; positions are divided by
/// the file's import scale (`UnitScaleFactor / 100`). Bones are matched by GameObject name.
fn apply_pose(
    scene: &avatar_fbx::FbxScene,
    meshes: &mut [RawMesh],
    how: &AvatarPose,
) -> Result<usize> {
    use avatar_pose::{PosedSkeleton, cpu_skin, cpu_skin_normals, model_global_matrix};
    let skeleton = Skeleton::from_scene(scene);
    // Bone id → stretch factor for every bone strictly below a matching hinge.
    let mut factor_of: std::collections::HashMap<i64, f32> = std::collections::HashMap::new();
    for st in &how.stretch {
        let hinges: Vec<i64> = skeleton
            .bones
            .iter()
            .filter(|b| st.matches(&b.name))
            .map(|b| b.id)
            .collect();
        for b in &skeleton.bones {
            let mut cur = b.parent;
            while let Some(p) = cur {
                if hinges.contains(&p) {
                    factor_of.insert(b.id, st.factor);
                    break;
                }
                cur = skeleton.bone(p).and_then(|pb| pb.parent);
            }
        }
    }
    if !how.stretch.is_empty() && factor_of.is_empty() {
        bail!(
            "--stretch matched no bone below {}",
            how.stretch
                .iter()
                .map(|s| format!("'{}'", s.hinge))
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    // Bone id → local TRS from the prefab (FBX convention).
    let mut prefab_local: std::collections::HashMap<i64, (Vec3, Quat, Vec3)> =
        std::collections::HashMap::new();
    if let Some(p) = &how.pose_prefab {
        let locals = prefab_locals(p)?;
        // Unity import scale: UnitScaleFactor/100 (FBX in cm → 0.01). FBX-space = Unity / that.
        let import_scale = scene.global_settings.unit_scale_factor.unwrap_or(1.0) / 100.0;
        for b in &skeleton.bones {
            if let Some(t) = locals.get(&b.name) {
                let pos = Vec3::new(
                    (-t.position.x / import_scale) as f32,
                    (t.position.y / import_scale) as f32,
                    (t.position.z / import_scale) as f32,
                );
                let rot = Quat::from_xyzw(
                    t.rotation.x as f32,
                    -t.rotation.y as f32,
                    -t.rotation.z as f32,
                    t.rotation.w as f32,
                )
                .normalize();
                let scl = Vec3::new(t.scale.x as f32, t.scale.y as f32, t.scale.z as f32);
                prefab_local.insert(b.id, (pos, rot, scl));
            }
        }
        if prefab_local.is_empty() {
            bail!(
                "--pose {}: no bone name matches an object in the prefab",
                p.display()
            );
        }
    }
    let changed = factor_of.len().max(prefab_local.len());
    for m in meshes.iter_mut().filter(|m| m.is_skinned()) {
        let posed = PosedSkeleton::from_fbx(&skeleton, scene, m);
        let mut pose = posed.rest_pose();
        for (id, (t, r, s)) in &prefab_local {
            if let Some(i) = posed.index_of(*id) {
                pose.set_local_trs(i, *t, *r, *s);
            }
        }
        for (id, f) in &factor_of {
            if let Some(i) = posed.index_of(*id) {
                let (s, r, t) = pose.local[i].to_scale_rotation_translation();
                pose.set_local_trs(i, t * *f, r, s);
            }
        }
        let skin = posed.build_vertex_skin(m);
        // The mesh is drawn from its raw control points, which live in the mesh node's own space
        // (`G`, e.g. Blender's -90° X on the mesh object). The pose is a world-space change per
        // bone (`posed · rest⁻¹`), so conjugate it into mesh space: `G⁻¹ · posed · rest⁻¹ · G`.
        // Identity everywhere the pose is untouched. (The FBX cluster `Transform`s — the bind
        // palette proper — are deliberately not used: converted avatars ship them inconsistent,
        // which is why the renderer draws raw control points in the first place.)
        let g = model_global_matrix(scene, m.model_id);
        let g_inv = g.inverse();
        let rest = posed.world_matrices(&posed.rest_pose());
        let palette: Vec<Mat4> = posed
            .world_matrices(&pose)
            .iter()
            .zip(&rest)
            .map(|(p, r)| g_inv * *p * r.inverse() * g)
            .collect();
        m.normals = cpu_skin_normals(m, &skin, &palette);
        m.positions = cpu_skin(m, &skin, &palette);
    }
    Ok(changed)
}

/// Tint used for a textured slot when the material declares no diffuse colour — lets the texture's
/// own colours show through unmodulated.
const WHITE: [f32; 4] = [1.0, 1.0, 1.0, 1.0];

/// A soft, distinguishable colour per submesh so body/hair/clothes don't merge into one blob.
const PALETTE: &[[f32; 4]] = &[
    [0.82, 0.80, 0.78, 1.0],
    [0.70, 0.78, 0.88, 1.0],
    [0.88, 0.74, 0.66, 1.0],
    [0.74, 0.84, 0.72, 1.0],
    [0.86, 0.80, 0.66, 1.0],
    [0.80, 0.72, 0.84, 1.0],
];

fn color_for(i: usize) -> [f32; 4] {
    PALETTE[i % PALETTE.len()]
}

/// Rotation bringing an FBX file's up-axis to the renderer's Y-up. FBX `UpAxis`: 0=X, 1=Y, 2=Z.
/// Z-up (the common Maya/3ds-Max export) → rotate −90° about X so a Z-up point (x,y,z) maps to
/// (x, z, −y). Y-up (Unity's convention) needs nothing.
fn up_axis_correction(up_axis: Option<i32>) -> Mat4 {
    match up_axis {
        Some(2) => Mat4::from_rotation_x(-std::f32::consts::FRAC_PI_2),
        _ => Mat4::IDENTITY,
    }
}

/// Weighted centroid of the vertices a bone's skin cluster drives, each mesh placed by its matrix in
/// `placed`. This is where the bone's geometry physically sits in the mesh's authored bind — robust because
/// it reads only the (reliable) weights and control points, never the (often-broken) bind matrices.
fn bone_centroid(meshes: &[RawMesh], placed: &[Mat4], bone_id: i64) -> Option<Vec3> {
    for (m, place) in meshes.iter().zip(placed) {
        let Some(skin) = &m.skin else { continue };
        let Some(c) = skin.clusters.iter().find(|c| c.bone_id == bone_id) else {
            continue;
        };
        // control-point index -> a representative emitted-vertex position.
        let mut cp_pos: std::collections::HashMap<u32, [f32; 3]> = std::collections::HashMap::new();
        for (k, &cp) in m.control_point_of_vertex.iter().enumerate() {
            // `control_point_of_vertex` is parallel to `positions`; guard against a malformed mesh
            // where it isn't, rather than panicking on an out-of-range index.
            if let Some(&p) = m.positions.get(k) {
                cp_pos.entry(cp).or_insert(p);
            }
        }
        let mut sum = Vec3::ZERO;
        let mut wsum = 0.0f32;
        for (&cp, &w) in c.indexes.iter().zip(&c.weights) {
            if let Some(p) = cp_pos.get(&cp) {
                sum += Vec3::from(*p) * w;
                wsum += w;
            }
        }
        if wsum > 0.0 {
            return Some(place.transform_point3(sum / wsum));
        }
    }
    None
}

/// Where an FBX places a mesh: its node's global matrix. An unskinned mesh hanging off a skinned
/// bone goes by the bone's bind matrix, which includes the pre-rotation the node chain lacks.
fn mesh_place(
    scene: &avatar_fbx::FbxScene,
    m: &RawMesh,
    bind: &std::collections::HashMap<i64, Mat4>,
) -> Mat4 {
    let mut place = avatar_pose::model_global_matrix(scene, m.model_id);
    if !m.is_skinned() {
        let mut local = Mat4::IDENTITY;
        let mut cur = Some(m.model_id);
        for _ in 0..1024 {
            let Some(node) = cur.and_then(|id| scene.object(id)) else {
                break;
            };
            if let Some(bone) = bind.get(&node.id) {
                place = *bone * local;
                break;
            }
            local = avatar_pose::lcl_to_mat4(&node.transform) * local;
            cur = scene.parent_of(node.id);
        }
    }
    // A flattened or broken node would make the mesh vanish; draw it unplaced instead.
    if place.is_finite() && place.determinant().abs() > 1e-12 {
        place
    } else {
        Mat4::IDENTITY
    }
}

/// A rotation that stands an avatar upright, regardless of authoring axes.
///
/// We measure the avatar's own **hips → head** direction from where those bones' geometry sits
/// (see [`bone_centroid`]) and align it to +Y with one shortest-arc rotation — uprighting a model
/// that was authored lying down, sideways, or upside down. A direction close to one of the axes
/// counts as that axis, so a character who leans a little keeps leaning. Reading cluster centroids (weights +
/// control points) sidesteps the unreliable per-cluster bind matrices some converted avatars ship.
/// Falls back to the file's declared up-axis when the rig isn't a recognizable humanoid.
fn auto_upright(scene: &avatar_fbx::FbxScene, meshes: &[RawMesh], placed: &[Mat4]) -> Mat4 {
    let fallback = up_axis_correction(scene.global_settings.up_axis);
    let skeleton = Skeleton::from_scene(scene);
    let mapping = avatar_armature::map_humanoid(&skeleton);
    let (Some(head_id), Some(hips_id)) = (
        mapping.unique_id(HumanBone::Head),
        mapping.unique_id(HumanBone::Hips),
    ) else {
        return fallback;
    };
    let (Some(head), Some(hips)) = (
        bone_centroid(meshes, placed, head_id),
        bone_centroid(meshes, placed, hips_id),
    ) else {
        return fallback;
    };
    let up = head - hips;
    let Some(up) = up.try_normalize() else {
        return fallback;
    };
    let up = Vec3::AXES
        .into_iter()
        .flat_map(|axis| [axis, -axis])
        .find(|axis| axis.dot(up) > 20.0_f32.to_radians().cos())
        .unwrap_or(up);
    Mat4::from_quat(Quat::from_rotation_arc(up, Vec3::Y))
}

/// A loaded avatar and where its head is.
pub struct Avatar {
    pub meshes: Vec<RenderMesh>,
    /// Bounds of what the head bone drives. `None` without a recognizable head.
    pub head: Option<(Vec3, Vec3)>,
}

/// Bounds of the vertices that follow `bone_id` more than anything else.
fn bone_bounds(meshes: &[RawMesh], placed: &[Mat4], bone_id: i64) -> Option<(Vec3, Vec3)> {
    let mut bounds: Option<(Vec3, Vec3)> = None;
    for (m, place) in meshes.iter().zip(placed) {
        let clusters = m.skin.iter().flat_map(|s| &s.clusters);
        let driven: std::collections::HashSet<u32> = clusters
            .filter(|c| c.bone_id == bone_id)
            .flat_map(|c| c.indexes.iter().zip(&c.weights))
            .filter(|(_, w)| **w > 0.5)
            .map(|(&cp, _)| cp)
            .collect();
        for (p, cp) in m.positions.iter().zip(&m.control_point_of_vertex) {
            if driven.contains(cp) {
                let p = place.transform_point3(Vec3::from(*p));
                let (min, max) = bounds.unwrap_or((p, p));
                bounds = Some((min.min(p), max.max(p)));
            }
        }
    }
    bounds
}

/// Load an avatar (FBX or glTF/GLB) into render meshes at rest/bind pose, placed by `extra`
/// (identity for a standalone avatar; a spawn transform when dropped into a world).
///
/// Geometry is the raw control points at the mesh node's transform — deliberately **not** the FBX skin-bind transforms. Ripped/
/// converted avatars (notably MMD→FBX) routinely ship inconsistent per-cluster `Transform`s, so
/// linear-blend skinning blends opposing rotations and the mesh collapses into spikes. Raw control
/// points are always a clean, undeformed bind; orientation is recovered by [`auto_upright`], which
/// measures the hips→head axis of the placed geometry. Each mesh is split by material so its texture and
/// diffuse tint come through (from the Unity project the FBX is in, see [`ProjectMaterials`], else
/// from the FBX-embedded materials); meshes without materials fall back to
/// a per-submesh palette colour so parts stay visually distinct.
pub fn load_avatar_placed(
    path: &Path,
    extra: Mat4,
    tex: &mut TextureSet,
    how: &AvatarPose,
) -> Result<Avatar> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let fbx_dir = path.parent().unwrap_or_else(|| Path::new("."));

    // Meshes, their world placements and their object names, importer-specific.
    type Loaded = (Vec<RawMesh>, Vec<Mat4>, Vec<String>, Skeleton);
    let (meshes, places, names, skeleton): Loaded = match ext.as_str() {
        "fbx" => {
            let doc = avatar_fbx::FbxDocument::load(path)?;
            let scene = doc.scene();
            let mut meshes = doc.meshes()?;
            if meshes.is_empty() {
                bail!("no meshes found in {}", path.display());
            }
            if !how.blendshapes.is_empty() {
                let shapes = apply_blendshapes(&doc, &mut meshes, &how.blendshapes)?;
                println!("blendshapes: {shapes} channel(s) applied");
            }
            if !how.is_rest() {
                let changed = apply_pose(&scene, &mut meshes, how)?;
                println!("pose: {changed} bone(s) posed from the prefab / stretch");
            }
            // Every mesh stands where the file has it, and the whole is then uprighted.
            let clusters = meshes
                .iter()
                .flat_map(|m| &m.skin)
                .flat_map(|s| &s.clusters);
            let bind = clusters
                .map(|c| (c.bone_id, avatar_pose::mat4_from_fbx(&c.transform_link)))
                .collect();
            let placed: Vec<Mat4> = meshes
                .iter()
                .map(|m| mesh_place(&scene, m, &bind))
                .collect();
            let upright = extra * auto_upright(&scene, &meshes, &placed);
            let places = placed.iter().map(|m| upright * *m).collect();
            let name = |m: &RawMesh| scene.object(m.model_id).map(|o| o.name.clone());
            let names = meshes.iter().map(|m| name(m).unwrap_or_default()).collect();
            (meshes, places, names, Skeleton::from_scene(&scene))
        }
        // glTF is defined as Y-up.
        "gltf" | "glb" => {
            let doc = avatar_gltf::GltfDocument::import(path)?;
            let meshes = doc.scene_meshes();
            if meshes.is_empty() {
                bail!("no meshes found in {}", path.display());
            }
            if !how.is_rest() || !how.blendshapes.is_empty() {
                bail!("--stretch / --pose / --blendshape are supported for .fbx avatars only");
            }
            let places = vec![extra; meshes.len()];
            let names = vec![String::new(); meshes.len()];
            (meshes, places, names, doc.skeleton())
        }
        other => bail!("unsupported avatar format '.{other}' (expected .fbx, .gltf, or .glb)"),
    };

    let mut project = ProjectMaterials::of(path, how.pose_prefab.as_deref());
    if let Some(used_in) = project.as_ref().and_then(|p| p.used_in.as_deref()) {
        println!("materials: from {}", used_in.display());
    }

    let head = avatar_armature::map_humanoid(&skeleton)
        .unique_id(HumanBone::Head)
        .and_then(|id| bone_bounds(&meshes, &places, id));

    let mut out = Vec::new();
    for (i, (m, place)) in meshes.iter().zip(places).enumerate() {
        if m.positions.is_empty() || m.indices.is_empty() {
            continue;
        }
        let fallback = color_for(i);
        let style = |slot: usize| -> SlotStyle {
            let mat = m.materials.get(slot);
            let material = mat.map_or("", |mm| mm.name.as_str());
            if !tex.is_overridden(material)
                && let Some(style) = project
                    .as_mut()
                    .and_then(|p| p.style(&names[i], slot, material, tex))
            {
                return style;
            }
            let texture = mat.and_then(|mm| tex.resolve_fbx_material(fbx_dir, mm));
            let color = mat
                .and_then(|mm| mm.diffuse_color)
                .unwrap_or(if texture.is_some() { WHITE } else { fallback });
            SlotStyle { texture, color }
        };
        out.extend(split_by_material(m, place, style));
    }
    if out.is_empty() {
        bail!("no renderable meshes in {}", path.display());
    }
    Ok(Avatar { meshes: out, head })
}

/// Load an avatar at the origin (convenience for the standalone-avatar case).
pub fn load_avatar(path: &Path, tex: &mut TextureSet, how: &AvatarPose) -> Result<Avatar> {
    load_avatar_placed(path, Mat4::IDENTITY, tex, how)
}

/// Standing height (metres) an avatar is normalised to when dropped into a world, so a model
/// authored in any unit system (FBX cm, MMD metres × 8, …) stands at human scale beside the map.
const AVATAR_HEIGHT_M: f32 = 1.6;

/// World-space axis-aligned bounds of a placed mesh list (each vertex through its `transform`).
pub fn mesh_bounds(meshes: &[RenderMesh]) -> Option<(Vec3, Vec3)> {
    let mut min = Vec3::splat(f32::INFINITY);
    let mut max = Vec3::splat(f32::NEG_INFINITY);
    for m in meshes {
        for p in &m.positions {
            let w = m.transform.transform_point3(Vec3::from(*p));
            min = min.min(w);
            max = max.max(w);
        }
    }
    min.is_finite().then_some((min, max))
}

/// Load an avatar and drop it into a world at `spawn` (a renderer-space point — see
/// [`crate::world::WorldLoad::spawn`]), the way VRChat materialises a player there. The avatar is
/// normalised to [`AVATAR_HEIGHT_M`] regardless of its authored units and stood with its feet on the
/// spawn point. Returns the placed meshes plus their world-space bounds, so the caller can frame the
/// camera on the avatar rather than on the whole map.
pub fn load_avatar_in_world(
    path: &Path,
    spawn: Vec3,
    tex: &mut TextureSet,
    how: &AvatarPose,
) -> Result<(Avatar, (Vec3, Vec3))> {
    // Upright-local geometry at the origin; re-placed once we know its size.
    let mut avatar = load_avatar_placed(path, Mat4::IDENTITY, tex, how)?;
    let (min, max) =
        mesh_bounds(&avatar.meshes).ok_or_else(|| anyhow::anyhow!("avatar has no geometry"))?;
    let scale = AVATAR_HEIGHT_M / (max.y - min.y).max(1e-4);
    let foot = Vec3::new((min.x + max.x) * 0.5, min.y, (min.z + max.z) * 0.5);
    // feet-centre → spawn, uniformly scaled to human height.
    let place = Mat4::from_translation(spawn)
        * Mat4::from_scale(Vec3::splat(scale))
        * Mat4::from_translation(-foot);
    for m in &mut avatar.meshes {
        m.transform = place * m.transform;
    }
    let placed = |(min, max)| (place.transform_point3(min), place.transform_point3(max));
    avatar.head = avatar.head.map(placed);
    let bounds = mesh_bounds(&avatar.meshes)
        .ok_or_else(|| anyhow::anyhow!("no geometry remained after placement"))?;
    Ok((avatar, bounds))
}

/// Unity is left-handed (X right, Y up, Z forward); the renderer is right-handed. Negating Z
/// converts world geometry (and a co-placed avatar) into the renderer's space.
pub fn unity_to_renderer() -> Mat4 {
    Mat4::from_scale(Vec3::new(1.0, 1.0, -1.0))
}

/// Load a world/map scene (a `.unity` file or a project dir) into placed render meshes.
pub fn load_world(path: &Path, tex: &mut TextureSet) -> Result<crate::world::WorldLoad> {
    crate::world::load(path, unity_to_renderer(), tex)
}

/// Assemble a [`Scene`] from meshes + the resolved texture pool, with one camera per yaw, all from
/// the same distance (`scene.camera` is the first).
///
/// `focus`, when given, is the bounding box the camera frames on (e.g. an avatar dropped into a
/// world, so it fills the shot with the map visible around it); otherwise the camera frames every
/// mesh in the scene.
pub fn scene_from_meshes(
    meshes: Vec<RenderMesh>,
    textures: Vec<Texture>,
    width: u32,
    height: u32,
    yaws_deg: &[f32],
    pitch_deg: f32,
    focus: Option<(Vec3, Vec3)>,
) -> Result<(Scene, Vec<Camera>)> {
    if meshes.is_empty() {
        bail!("nothing to render (no meshes)");
    }
    let mut scene = Scene {
        meshes,
        textures,
        camera: Camera {
            eye: Vec3::ONE,
            target: Vec3::ZERO,
            up: Vec3::Y,
            fov_y_deg: 45.0,
            znear: 0.1,
            zfar: 1000.0,
        },
        light: Light::default(),
        background: [0.10, 0.11, 0.13, 1.0],
    };
    let (min, max) = focus
        .or_else(|| scene.world_bounds())
        .ok_or_else(|| anyhow::anyhow!("scene has no finite geometry bounds to frame"))?;
    let aspect = width.max(1) as f32 / height.max(1) as f32;
    let mut cameras = Camera::frame_orbit(min, max, aspect, yaws_deg, pitch_deg);
    // The planes fit what is framed; what stands around it should still be drawn.
    if let Some((min, max)) = scene.world_bounds() {
        let radius = (max - min).length() * 0.5;
        for c in &mut cameras {
            c.zfar = c.zfar.max(c.eye.distance((min + max) * 0.5) + radius);
        }
    }
    scene.camera = *cameras.first().context("no view to render")?;
    Ok((scene, cameras))
}

/// Grow a bounding box about its centre by `factor` — used to pull the camera back from a focused
/// avatar so the surrounding map is visible in the frame.
pub fn expand_bounds((min, max): (Vec3, Vec3), factor: f32) -> (Vec3, Vec3) {
    let center = (min + max) * 0.5;
    let half = (max - min) * 0.5 * factor;
    (center - half, center + half)
}

#[cfg(test)]
mod tests {
    use super::*;
    use fbxcel::tree_v7400;

    #[test]
    fn stretch_spec_parses() {
        let s = BoneStretch::parse("Skirt_0_*:1.5").unwrap();
        assert_eq!(s.hinge, "Skirt_0_*");
        assert_eq!(s.factor, 1.5);
        assert!(BoneStretch::parse("Skirt").is_err());
        assert!(BoneStretch::parse("Skirt:0").is_err());
        assert!(BoneStretch::parse("Skirt:x").is_err());
        assert!(BoneStretch::parse(":2").is_err());
    }

    #[test]
    fn glob_matches_star_only() {
        assert!(glob_match("Skirt_0_*", "Skirt_0_7"));
        assert!(!glob_match("Skirt_0_*", "Skirt_1_7"));
        assert!(glob_match("Hair_1", "Hair_1"));
        assert!(!glob_match("Hair_1", "Hair_10"));
        assert!(glob_match("*Tail*", "ButtTail1"));
        assert!(glob_match("*", "anything"));
        assert!(glob_match("A*B*C", "AxxBxC"));
        assert!(!glob_match("A*B*C", "AxxBx"));
    }
    #[test]
    fn blendshape_spec_parses() {
        let b = BlendshapeWeight::parse("vrc.v_aa:40").unwrap();
        assert_eq!((b.name.as_str(), b.weight), ("vrc.v_aa", 40.0));
        assert_eq!(BlendshapeWeight::parse("Blink").unwrap().weight, 100.0);
        for bad in ["Blink:x", ":5", "Blink:nan"] {
            assert!(BlendshapeWeight::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn blendshapes_move_points_and_turn_normals() {
        let doc =
            avatar_fbx::FbxDocument::from_bytes(&avatar_testkit::fbx::humanoid_skinned()).unwrap();
        let rest = doc.meshes().unwrap();
        let shaped = |name: &str, weight| {
            let mut meshes = rest.clone();
            let shape = BlendshapeWeight {
                name: name.to_string(),
                weight,
            };
            apply_blendshapes(&doc, &mut meshes, &[shape]).map(|n| (n, meshes))
        };
        let travel = |meshes: &[RawMesh]| -> f32 {
            let moved = |(a, b): (&[f32; 3], &[f32; 3])| Vec3::from(*a).distance(Vec3::from(*b));
            let pairs = rest[0].positions.iter().zip(&meshes[0].positions);
            pairs.map(moved).fold(0.0, f32::max)
        };
        let (n, full) = shaped("Blink", 100.0).unwrap();
        let (_, half) = shaped("Bli*", 50.0).unwrap();
        assert_eq!(n, 1);
        assert!(travel(&full) > 0.5);
        assert!((travel(&half) * 2.0 - travel(&full)).abs() < 1e-3);
        assert_ne!(full[0].normals, rest[0].normals);
        for n in full[0].normals.as_ref().unwrap() {
            assert!((Vec3::from(*n).length() - 1.0).abs() < 1e-3);
        }
        assert_eq!(shaped("Blink", 0.0).unwrap().1[0].normals, rest[0].normals);
        let error = shaped("v_aa", 1.0).unwrap_err().to_string();
        assert!(error.contains("vrc.v_aa"), "{error}");
    }

    #[test]
    fn finds_the_head_and_places_meshes_by_their_nodes() {
        let doc =
            avatar_fbx::FbxDocument::from_bytes(&avatar_testkit::fbx::humanoid_skinned()).unwrap();
        let meshes = doc.meshes().unwrap();
        let placed = vec![Mat4::IDENTITY; meshes.len()];
        let mapping = avatar_armature::map_humanoid(&Skeleton::from_scene(&doc.scene()));
        let head = mapping.unique_id(HumanBone::Head).unwrap();
        let (min, max) = bone_bounds(&meshes, &placed, head).unwrap();
        let body = meshes.iter().flat_map(|m| &m.positions);
        let top = body.map(|p| p[1]).fold(f32::MIN, f32::max);
        assert_eq!(max.y, top);
        assert!(max.y - min.y < top * 0.3);

        // A hat under a turned, scaled node, once free and once on a bone with a bind matrix.
        let tree = tree_v7400! {
            Objects: {
                Model: [1i64, "Bone\u{0}\u{1}Model", "LimbNode"] {},
                Model: [2i64, "Hat\u{0}\u{1}Model", "Mesh"] {
                    Properties70: {
                        P: ["Lcl Translation", "Lcl Translation", "", "A", 0.0f64, 5.0f64, 0.0f64] {},
                        P: ["Lcl Rotation", "Lcl Rotation", "", "A", 90.0f64, 90.0f64, 0.0f64] {},
                        P: ["Lcl Scaling", "Lcl Scaling", "", "A", 2.0f64, 2.0f64, 2.0f64] {},
                    },
                },
                Geometry: [3i64, "Hat\u{0}\u{1}Geometry", "Mesh"] {
                    Vertices: [vec![0.0f64, 1.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0]] {},
                    PolygonVertexIndex: [vec![0i32, 1, -3]] {},
                },
            },
            Connections: {
                C: ["OO", 1i64, 0i64] {},
                C: ["OO", 2i64, 1i64] {},
                C: ["OO", 3i64, 2i64] {},
            },
        };
        let doc = avatar_fbx::FbxDocument::from_bytes(&fbx_bytes(&tree)).unwrap();
        let (scene, hat) = (doc.scene(), &doc.meshes().unwrap()[0]);
        let point =
            |bind| mesh_place(&scene, hat, &bind).transform_point3(Vec3::from(hat.positions[0]));
        let free = point(Default::default());
        assert!(free.distance(Vec3::new(2.0, 5.0, 0.0)) < 1e-4, "{free}");
        let on_bone = point([(1, Mat4::from_translation(Vec3::Z * 7.0))].into());
        assert!(
            on_bone.distance(Vec3::new(2.0, 5.0, 7.0)) < 1e-4,
            "{on_bone}"
        );
    }

    fn fbx_bytes(tree: &fbxcel::tree::v7400::Tree) -> Vec<u8> {
        use fbxcel::writer::v7400::binary::{FbxFooter, Writer};
        let out = std::io::Cursor::new(Vec::new());
        let mut w = Writer::new(out, fbxcel::low::FbxVersion::V7_4).unwrap();
        w.write_tree(tree).unwrap();
        w.finalize_and_flush(&FbxFooter::default())
            .unwrap()
            .into_inner()
    }

    /// Two one-triangle meshes in an FBX, placed as a prefab instance and as single `MeshFilter`s.
    #[test]
    fn a_world_is_not_mirrored_and_draws_only_what_it_names() {
        let tree = tree_v7400! {
            GlobalSettings: {
                Properties70: {
                    P: ["UnitScaleFactor", "double", "Number", "", 100.0f64] {},
                    P: ["UpAxis", "int", "Integer", "", 1i32] {},
                },
            },
            Objects: {
                Model: [1i64, "Lamp\u{0}\u{1}Model", "Mesh"] {},
                Geometry: [2i64, "Lamp\u{0}\u{1}Geometry", "Mesh"] {
                    Vertices: [vec![3.0f64, 0.0, 0.0, 3.0, 1.0, 0.0, 3.0, 0.0, 2.0]] {},
                    PolygonVertexIndex: [vec![0i32, 1, -3]] {},
                },
                Model: [3i64, "Chair\u{0}\u{1}Model", "Mesh"] {},
                Geometry: [4i64, "Chair\u{0}\u{1}Geometry", "Mesh"] {
                    Vertices: [vec![50.0f64, 0.0, 0.0, 51.0, 0.0, 0.0, 50.0, 1.0, 0.0]] {},
                    PolygonVertexIndex: [vec![0i32, 1, -3]] {},
                },
            },
            Connections: {
                C: ["OO", 1i64, 0i64] {},
                C: ["OO", 2i64, 1i64] {},
                C: ["OO", 3i64, 0i64] {},
                C: ["OO", 4i64, 3i64] {},
            },
        };
        const GUID: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa1";
        let root = std::env::temp_dir().join(format!("avatar-world-{}", std::process::id()));
        let assets = root.join("Assets");
        std::fs::create_dir_all(&assets).unwrap();
        std::fs::write(assets.join("props.fbx"), fbx_bytes(&tree)).unwrap();
        std::fs::write(
            assets.join("props.fbx.meta"),
            format!("fileFormatVersion: 2\nguid: {GUID}\n"),
        )
        .unwrap();
        let object = |id: i64, name: &str, active: u8| {
            format!(
                "--- !u!1 &{id}\nGameObject:\n  m_Name: {name}\n  m_IsActive: {active}\n\
                 --- !u!4 &{}\nTransform:\n  m_GameObject: {{fileID: {id}}}\n  m_LocalPosition: {{x: 0, y: 10, z: 0}}\n  m_Father: {{fileID: 0}}\n\
                 --- !u!33 &{}\nMeshFilter:\n  m_GameObject: {{fileID: {id}}}\n  m_Mesh: {{fileID: 77, guid: {GUID}, type: 3}}\n",
                id + 1,
                id + 2
            )
        };
        let load = |scene: String| {
            std::fs::write(assets.join("Scene.unity"), scene).unwrap();
            let world = load_world(&root, &mut TextureSet::new()).unwrap();
            let corner = |m: &RenderMesh| m.transform.transform_point3(m.positions[2].into());
            world.meshes.iter().map(corner).collect::<Vec<_>>()
        };
        let filters = object(10, "Lamp (1)", 1) + &object(20, "Chair", 0);
        // FBX (3, 0, 2) is (-3, 0, 2) in Unity and (-3, 0, -2) here: turned about Y, not mirrored.
        assert_eq!(load(filters), [Vec3::new(-3.0, 10.0, -2.0)]);
        let instance = format!(
            "--- !u!1001 &1\nPrefabInstance:\n  m_Modification:\n    m_TransformParent: {{fileID: 0}}\n    m_Modifications: []\n  m_SourcePrefab: {{fileID: 100100000, guid: {GUID}, type: 3}}\n"
        );
        let corners = load(instance);
        assert_eq!(corners.len(), 2);
        assert_eq!(corners[0], Vec3::new(-3.0, 0.0, -2.0));
        std::fs::remove_dir_all(&root).unwrap();
    }
}

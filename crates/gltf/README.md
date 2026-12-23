# avatar-gltf

glTF 2.0 importer. Package `avatar-gltf` · lib `avatar_gltf`. Part of the
[avatar](../../README.md) monorepo.

## What it does

A second rig source alongside FBX: `GltfDocument::{from_slice, import}` →

- `meshes()` — every primitive as an [`avatar_mesh::RawMesh`] (positions/indices/normals/UVs, base
  colour + texture, skin from `JOINTS_0`/`WEIGHTS_0`/`inverseBindMatrices`). Strips and fans become
  triangle lists; points and lines are skipped.
- `scene_meshes()` — the same, moved to where the file's scene shows them (joints or node transform).
- `skeleton()` — an [`avatar_armature::Skeleton`] from the skin's joints (node hierarchy → parents,
  names classified into humanoid categories).

Output feeds `avatar_pose::PosedSkeleton::from_skinned_mesh` identically to the FBX path; glTF is
friendlier for non-VRChat rigs (already triangulated/indexed, inverse-bind given directly).

## Key API

- `GltfDocument::from_slice(bytes) -> Result<GltfDocument>` — parse `.gltf`/`.glb` bytes (buffers must
  be embedded/resolvable from the bytes, e.g. a `.glb`).
- `GltfDocument::import<P: AsRef<Path>>(path) -> Result<GltfDocument>` — load a file, resolving any
  sidecar `.bin` buffers. Images are left to the consumer (`TextureRef`), so a missing one is no error.
- `GltfDocument::meshes(&self) -> Vec<RawMesh>` — every mesh primitive as an `avatar_mesh::RawMesh`,
  with skin attached when the owning node is skinned.
- `GltfDocument::scene_meshes(&self) -> Vec<RawMesh>` — `meshes()` with positions and normals in scene
  space.
- `GltfDocument::skeleton(&self) -> avatar_armature::Skeleton` — bones from the first skin's joints
  (node hierarchy → parents, names classified into humanoid categories).

Bind bridge: each cluster's `transform_link` is the joint bind-world (`inverse(inverseBindMatrix)`)
and `transform` is identity, so `avatar-pose`'s `transform_link⁻¹ · transform` recovers the glTF
inverse-bind. UVs are flipped to `RawMesh`'s bottom-left origin. A damaged file is an error or gives
fewer meshes; panics inside the `gltf` crate are contained.

## Usage

```rust,no_run
use avatar_gltf::GltfDocument;

let doc = GltfDocument::import("avatar.glb")?;
let meshes = doc.meshes();      // Vec<avatar_mesh::RawMesh>
let skeleton = doc.skeleton();  // avatar_armature::Skeleton
// Pose + skin via avatar-pose, identical to the FBX path:
let posed = avatar_pose::PosedSkeleton::from_skinned_mesh(&skeleton, &meshes[0]);
# anyhow::Ok(())
```

## Status

Implements the glTF-import piece of the VR-spectator runtime-rig band
([`PLAN.md`](../../PLAN.md) §9, "Runtime rig layer"). Behaviour:
[`docs/reference/rig-runtime.md`](../../docs/reference/rig-runtime.md).

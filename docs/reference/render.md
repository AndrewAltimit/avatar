# In-engine preview: `avatar render`

`avatar-render` (lib `avatar_render`, CLI `avatar render`) is the renderer layer of the toolchain:
an **offscreen GPU pipeline** that turns an avatar — and a Unity world scene — into a PNG, headless.
It builds on the runtime rig layer (FBX/glTF import → `RawMesh`) and the Unity-YAML reader.

## The renderer (`avatar-render`)

A renderer-agnostic wgpu pipeline. Input: a `Scene` of `RenderMesh`es (world-space `transform` per
mesh), a look-at `Camera`, a directional+ambient `Light`, a clear colour. Output: RGBA8 pixels →
PNG. No window/surface — it renders into a texture and reads it back, so it works over SSH and in CI
wherever a GPU adapter (Vulkan/GL/Metal/DX) exists.

- One merged vertex buffer (mesh transforms baked CPU-side) + a single uniform (view-projection +
  light). The index buffer is grouped into per-texture **batches** (one draw per distinct texture),
  so a textured scene still uploads one vertex buffer and binds each texture once.
- **Textures.** A [`Scene`] carries a `textures` pool; each [`RenderMesh`] has UVs and an optional
  index into it. Textured batches bind a `texture_2d` + sampler (group 1); untextured ones bind a
  1×1 white texel so the shader path is uniform (base = texture × vertex tint). UVs are V-flipped
  (`RawMesh` counts V from the bottom, wgpu from the top; the glTF importer converts). Sampling is
  trilinear + 8× anisotropic over a CPU-built mip chain, averaged in linear light with colours
  weighted by alpha. An image above the GPU's texture limit starts at the first level that fits.
- **Alpha cutout** at 0.5, so foliage / hair / decal cards don't render as opaque squares. The cutoff
  becomes MSAA coverage, so cut edges are antialiased, and mips keep the share of texels that pass, so
  strands don't vanish at a distance.
- 4× MSAA + depth buffer; right-handed camera with `0..1` clip depth (`glam::Mat4::perspective_rh`).
- **Light:** a wrapped key light, a fill from the camera (so a back view is readable) and an ambient
  that is brighter from above. **Both sides are lit**: the normal is turned to the side of the face
  the viewer sees, because imported triangle winding is inconsistent.
- `Camera::frame_bounds` goes as near as the box allows at the picture's aspect; `frame_orbit` does it
  for several yaws at one distance. `render_views` draws several cameras of a scene uploaded once and
  `contact_sheet` tiles the results.
- `render_to_rgba` returns `Err` when no GPU adapter is available or the picture is larger than the
  GPU can draw; the CLI surfaces that and the crate's smoke tests skip without an adapter.
- Offscreen renders in one process share a wgpu instance and take turns: loading and unloading the
  driver on several threads at once is suspected of crashing it.

`glam` enters the CLI dependency graph for the first time here (the renderer is built on it),
confined to the CLI's `render_scene`/`world` modules.

## Rendering an avatar — `avatar render --avatar <fbx|gltf|glb> -o out.png`

The avatar loader (`crates/cli/src/render_scene.rs`):

1. Imports the mesh(es) via `FbxDocument::meshes()` / `GltfDocument::meshes()`.
2. Uses the **raw control points** as the bind geometry, each mesh placed by its node's global
   transform, so unskinned accessories sit where they belong (one hanging off a skinned bone goes by
   that bone's `TransformLink`). It deliberately does **not** apply the FBX
   skin-bind matrices: ripped/converted avatars (notably MMD→FBX) ship inconsistent per-cluster
   `Transform` matrices, so linear-blend skinning blends opposing rotations and the mesh collapses
   into spikes. The control points are always a clean, undeformed bind. A glTF is drawn as its scene
   shows it (`GltfDocument::scene_meshes`): joints for skinned meshes, node transforms for the rest.
3. **Auto-uprights** the model by aligning its hips→head axis to +Y. That axis is measured from the
   *cluster centroids of the placed geometry* (weights + control points are reliable; the bind
   matrices are not), so a model authored lying down, sideways, or upside down comes out standing.
   Within 20° of an axis it counts as that axis, so a slight lean stays.
   Non-humanoid rigs fall back to the file's declared `UpAxis`.
4. **Textures** the avatar. If the FBX sits in a Unity project, each slot is drawn with the `.mat` the
   project gives it: from the renderer of the same name in the `--pose` prefab, else in the first
   prefab or scene using the FBX (printed as `materials: from …`), else from the importer's material
   remap. What that leaves open comes from the FBX-embedded materials: each mesh is split per material slot, and
   each slot's diffuse texture (an embedded `Content` blob, or a file resolved relative to the FBX)
   and diffuse colour are applied. Meshes without materials fall back to a per-submesh palette colour
   so parts stay visually distinct.
5. Uses the file's normals. Without any, they are calculated as Unity's importer does, smooth up to 60°.
6. Auto-frames the camera (`--yaw`/`--pitch` orbit) to the geometry's bounds. Yaw 90 is the front, 0
   the avatar's left side.

This renders the avatar in its rest/bind pose. (Full *posed* skinning would need the bind matrices,
which this class of asset can't be trusted to provide; see the note above.)

**`--views front,left,back,right,three-quarter`** puts the named sides, in that order, in one PNG: a
grid of `--width`×`--height` tiles, all from the same distance, at pitch 5 unless `--pitch` is given.
**`--turntable N`** writes N frames of a full turn from `--yaw` as `out-000.png`, `out-001.png`, …
(`ffmpeg -i out-%03d.png turn.mp4`).

**`--blendshape NAME:WEIGHT`** (repeatable, `*` wildcards, weight 0–100, FBX only) shows a blendshape;
`avatar fbx blendshapes` lists the names. With **`--frame head`**, which closes in on what the head
bone drives, it previews an expression or viseme:
`avatar render --avatar m.fbx --frame head --yaw 90 --blendshape vrc.v_aa:100`. Normals are turned the
way the surface under them turns. In-between shapes of a progressive channel are not interpolated.

**`--stretch HINGE:FACTOR`** (repeatable, `*` wildcards in `HINGE`, FBX only) previews a
chain-length change — the edit [`avatar physbone stretch`](physbone.md) makes to a prefab — on the
FBX: every bone *below* the bones matching `HINGE` has its offset from its parent scaled by
`FACTOR`, and each skinned mesh is CPU-skinned through the resulting pose. This is the one place
the renderer poses: it uses the pose **delta** only — per bone `G⁻¹ · world(posed) ·
world(rest)⁻¹ · G`, with `G` the mesh node's global transform (the space its raw control points
live in) — so it is identity everywhere the pose is untouched and never touches the untrusted
per-cluster bind `Transform`s. `avatar render --avatar m.fbx --stretch 'Skirt_0_*:1.5'` shows a
50 %-longer skirt; a bone name that matches nothing is an error.

**`--material-texture NAME=IMAGE`** (repeatable) draws an FBX material with that image instead
of its own diffuse texture — preview a texture edit, or draw a hair material with its *emission*
map to see where the glow lands on the mesh (which is how the mikunpc crown patch was found and
the [`fbx reslot`](armature-repair.md#beyond-the-armature-avatar-fbx-reslot-per-polygon-material-slots)
fix verified).

**`--pose PREFAB`** (FBX only) goes further: every bone's local transform is taken from the
prefab's GameObject of the same name (ambiguous names skipped), so the render shows what Unity
will show for *that prefab* — stretched and re-angled chains, hand-posed bones. Unity's import
mirrors the FBX hierarchy (X negated), so a prefab local `(p, q)` maps back to
`((−p.x, p.y, p.z), (q.x, −q.y, −q.z, q.w))`, positions divided by the import scale
(`UnitScaleFactor/100`); the same delta-only skinning applies. Verified on the real avatar: posing
from its untouched migration prefab (152 bones) reproduces the rest render to the pixel.

## Rendering a world — `avatar render --world <scene.unity | project-dir>`

The world loader (`crates/cli/src/world.rs`) parses a Unity `.unity` scene and emulates enough of
Unity's FBX import pipeline to place geometry at the right scale and assemble multi-mesh /
prefab-instanced models:

1. Reads the `Transform` (4), `MeshFilter` (33), `MeshRenderer` (23) and `PrefabInstance` (1001)
   objects with the Unity-YAML reader's **lossy** parse (scenes contain MonoBehaviours whose
   serialized scalars `yaml-rust2` rejects; only those object types are needed, so the rest is
   skipped).
2. Composes each scene transform's world matrix up the `m_Father` chain (memoized, cycle-guarded).
3. **FBX node-world transforms.** `avatar_fbx::meshes()` returns each mesh in its own geometry space;
   a multi-mesh FBX only assembles once each mesh is placed by its `Model` node's transform, composed
   up the FBX `OO` parent chain (Euler `XYZ`, degrees). This is what turns the cabin's 115 meshes from
   a pile at the origin into a building.
4. **Import scale.** Unity bakes the model import scale (`useFileScale`/`globalScale` ×
   `UnitScaleFactor`/100, read from the FBX + its `.meta`) into the imported mesh, so we apply it to
   the raw FBX geometry — fixing props from cm-unit FBX files that would otherwise render 100× too big.
5. **Prefab instances.** An instanced model's visible meshes are *not* serialized into the scene —
   only a stripped placeholder plus the instance's root override (`m_Modification`). We resolve
   `m_SourcePrefab` → FBX and re-instantiate every mesh at
   `world(m_TransformParent) · root_local · import_scale · node_world` (the root scale is the import
   scale, a prefab default that never appears in the scene). This is how the cabin shell renders.
6. **Directly-placed MeshFilters** keep using the **raw** mesh geometry (× import scale) at their
   GameObject's transform — what Unity does when a shared sub-mesh is assigned to a plain GameObject.
   Of a multi-mesh FBX only the mesh named by `m_Mesh` is drawn, looked up in the `.meta`'s id table,
   else by the GameObject's name (else all of them). Objects and renderers switched off are skipped.
7. **Materials + textures.** Each renderer's `m_Materials` slots are resolved (per material GUID) to
   their `.mat`'s base colour (`_Color`, converted from sRGB) and base texture (`_MainTex` → asset → decoded pixels), and
   the mesh is split per slot so each slot draws with its own texture/tint. **Prefab-instanced models**
   (the cabin) have no scene-side material, so their materials are resolved instead through the model
   importer's **material remap** (`World.fbx.meta`'s `externalObjects`: FBX material *name* → project
   `.mat`), falling back to the FBX-embedded material's texture/colour. Unresolved materials fall back
   to neutral grey.
8. Mirrors X on FBX geometry, as Unity's import does, then converts Unity's left-handed Y-up space to
   the renderer's right-handed space (negating Z).

**Validated against the Cozy Cabin world** (PC export): the cabin assembles at correct scale (~6 m)
with its surrounding low-poly trees, props (clocks, iPad, pens) at correct real-world sizes inside
it, and the trees / cabin / props render **textured** (the alpha-cut foliage as proper pine, the
cabin's remapped materials, the props' `_MainTex`).

**Remaining limitations (still a static preview, not a pixel-accurate Unity render):**
- **Shading is not shader-accurate.** A single base-colour texture × tint under a simple light — no normal/metallic/emission maps, transparency blending (only a 0.5 alpha cutout),
  lightmaps, or custom shaders. Texture formats are limited to what `image` decodes (PNG/JPEG/TGA/
  BMP/GIF — no DDS/PSD/EXR); undecodable textures fall back to the material's flat colour.
- **FBX transform fidelity.** We compose `Lcl` Translation/Rotation/Scaling only — no per-node
  `RotationOrder`, pre/post-rotation, rotation/scale pivots, geometric transforms, or `InheritType`
  scale-inheritance modes. Uncommon on static world props; rare cases can be mis-oriented/scaled.
- **No prefab nesting or per-platform import overrides.** A scale override on a prefab instance's root
  is ignored, and the root's position is read from any overridden child too.
- **A pose moves skinned meshes only**: an unskinned accessory on a posed bone stays at rest.

## Dropping an avatar into a world — `avatar render --avatar X --world Y`

With both an avatar and a world, the avatar is placed where VRChat would **materialise a player**:
the world loader resolves the scene's player spawn (the `VRC_SceneDescriptor`'s first `spawns[]`
transform, falling back to the `VRCWorld` GameObject's transform) and returns it in renderer space
(`WorldLoad::spawn`). `render_scene::load_avatar_in_world` then normalises the avatar to **human
height** (1.6 m — regardless of its authored units, since ripped/MMD FBXs vary wildly) and stands its
feet on the spawn point. Without spawn placement the avatar would sit at the world origin at its own
scale and be lost beside the map.

The camera defaults to **framing on the avatar** (its bounds grown ~2.4× so the map shows around it);
`--frame world` frames the whole scene instead, `--frame head` closes in on the head, `--frame avatar` forces avatar-framing. A standalone
avatar (no world) is framed tightly as before. Validated: the SDK2 avatar stands at the Cozy Cabin's
real spawn point, on the porch, at correct scale.

## Interactive viewer — `avatar view --avatar X --world Y`

`avatar view` opens a native window onto the same assembled scene (built by the shared
`assemble_scene`) instead of writing a PNG: **drag** to orbit, **wheel** to zoom, **WASD**
(+Space/Shift) to walk the focus point through the cabin, **R** to reset, **Esc** to quit. It reuses
the offscreen geometry/shader pipeline (`crates/render/src/viewer.rs`, feature `viewer`) but draws to
a live swapchain surface re-rendered every frame from an orbit camera, opening at the same framing
the PNG would produce. The CLI's `viewer` feature is on by default (winit builds headlessly; it only
needs a display at runtime); `--no-default-features` drops it for a pure-offscreen binary.

## Verifying

The output is a PNG you can open. The avatar path renders the real SDK2 avatar upright, undistorted,
and **textured** from its project's materials or its embedded ones. The world path assembles real Unity scenes at correct
scale **and texture** (validated against the Cozy Cabin world) — geometrically faithful, shaded with
base-colour textures (not shader-accurate) per the limitations above. Combined
`--avatar --world` drops the avatar at the world's player-spawn point at human scale and frames on
it; `avatar view` shows the same scene in an interactive orbit/walk window.

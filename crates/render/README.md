# avatar-render

Offscreen GPU renderer — geometry in, PNG out, headless; **plus** an optional interactive window
(feature `viewer`). Package `avatar-render` · lib `avatar_render`. Part of the
[avatar](../../README.md) monorepo.

## What it does

The "in-engine preview" draw layer. A [`Scene`] of [`RenderMesh`]es (each with a world `transform`),
a look-at [`Camera`], and a directional+ambient [`Light`] go in; [`render_to_rgba`] runs a **wgpu**
pipeline against an **offscreen texture** and returns RGBA8 pixels, which [`save_png`] writes to
disk. No window or surface is created, so it runs over SSH and in CI wherever a GPU adapter
(Vulkan/GL/Metal/DX) is reachable. (Validated on NVIDIA via Vulkan.)

Pure GPU + math (`wgpu`, `glam`, `bytemuck`, `png`): it knows nothing about FBX, Unity, or skinning.
The caller hands it world-space meshes. In this repo that caller is the `avatar render` CLI command
(`crates/cli/src/cmd/render.rs`, over the scene assembly in `crates/cli/src/render_scene.rs` +
`world.rs`; `main.rs` only dispatches). `--avatar` accepts `.fbx`, `.gltf`, or `.glb`, and the
CLI can feed prefab-posed (`--pose <prefab>`) or `--stretch`-previewed geometry — the meshes
arrive here already posed.

## Key API

- `Scene { meshes, camera, light, background, textures }`, `RenderMesh { positions, normals, uvs,
  indices, color, texture, transform }` (empty `normals` ⇒ smooth normals are computed), `Camera`,
  `Light`.
- `RenderMesh::new(positions, indices)` (mid-grey, computed normals, untextured), then
  `with_color(rgba)` / `with_transform(mat4)`.
- **Texturing** is a pool-by-index design: `Scene.textures: Vec<Texture>` is the texture pool
  (`Texture { width, height, rgba }`, RGBA8 row-major top-to-bottom — the renderer only ever uploads
  decoded RGBA8, decoding lives in the cli), and a mesh opts in by setting `RenderMesh.texture =
  Some(i)` plus per-vertex `uvs`. An **untextured** mesh (`texture: None`, empty `uvs`) is drawn with
  just its `color` tint — internally bound to a 1×1 white texel so one shader path serves both; the
  textured path is `texture × tint` with an antialiased 0.5 alpha cutout (foliage/hair cards) and
  mipmapped, anisotropic sampling.
- `Camera::frame_bounds(min, max, aspect, yaw, pitch)` — orbit-frame an AABB as tightly as the
  aspect allows; `Camera::frame_orbit` for several yaws at one distance.
- `Scene::world_bounds()` — AABB over all placed meshes.
- `render_to_rgba(&scene, w, h) -> Result<Vec<u8>>` — returns `Err` if no GPU adapter is available;
  `render_views(&scene, &cameras, w, h)` draws several cameras over one upload;
  `render_each` hands over each picture as it is drawn, for series too long to hold in memory.
- `contact_sheet(&images, w, h, background)` — tile equally sized pictures into one.
- `save_png(path, w, h, &rgba)`, `compute_normals(positions, indices)`.

```rust
use avatar_render::{Scene, RenderMesh, Camera, Light};
# use glam::Vec3;
let mesh = RenderMesh::new(positions, indices);
let mut scene = Scene { meshes: vec![mesh], textures: vec![], camera: /* … */
#   Camera { eye: Vec3::ONE, target: Vec3::ZERO, up: Vec3::Y, fov_y_deg: 45.0, znear: 0.1, zfar: 100.0 },
    light: Light::default(), background: [0.1, 0.11, 0.13, 1.0] };
let (min, max) = scene.world_bounds().unwrap();
scene.camera = Camera::frame_bounds(min, max, 4.0/3.0, 35.0, 18.0);
let rgba = avatar_render::render_to_rgba(&scene, 960, 720)?;
avatar_render::save_png("out.png".as_ref(), 960, 720, &rgba)?;
# anyhow::Ok(())
```

## Pipeline notes

- Each mesh's world `transform` is baked into vertex positions/normals on the CPU; all meshes merge
  into one vertex/index buffer drawn in one call per texture, with per-mesh colour as a vertex attribute.
- 4× MSAA, a depth buffer, two-sided key + camera fill + ambient lighting (imported meshes have
  inconsistent winding, so faces are lit from both sides), right-handed `0..1`-depth camera.
- The offscreen path creates its own device per call — a one-shot preview, not a render loop.

## Interactive viewer (feature `viewer`)

`view(scene, title)` (behind the off-by-default `viewer` feature) opens a **winit** window onto the
same `Scene`, drawn with the same geometry/shader pipeline but to a live swapchain surface that
re-renders every frame from an orbit camera: **drag** to orbit, **wheel** to zoom, **WASD**
(+Space/Shift) to walk the focus point, **R** to reset, **Esc** to quit. It opens at the framing the
offscreen render would produce (`Orbit::from_camera(scene.camera)`). The feature adds `winit`; the
offscreen PNG path pulls none of it. In this repo the caller is `avatar view`
(`crates/cli/src/cmd/render.rs`; `main.rs` only dispatches). Still GPU-only — it knows nothing of
FBX/Unity; the caller assembles the
scene (e.g. an avatar dropped at a world's spawn point).

## Status

Built and green. Headless smoke tests (`tests/smoke.rs`) check coverage, shading, two-sided
lighting, texture filtering, cutout edges and large sizes; they skip cleanly when no GPU adapter is present. Behaviour:
[`docs/reference/render.md`](../../docs/reference/render.md).

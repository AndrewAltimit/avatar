//! `avatar render` (offscreen PNG) and `avatar view` (interactive window) — assemble an avatar
//! and/or world scene and draw it via the GPU pipeline.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use clap::Args;

use crate::render_scene::{AvatarPose, BlendshapeWeight, BoneStretch};
use crate::{render_scene, texture};

#[derive(Args, Debug)]
pub struct ViewArgs {
    /// Avatar to view: an `.fbx`, `.gltf`, or `.glb` file (rest/bind pose).
    #[arg(long)]
    avatar: Option<PathBuf>,
    /// World/map to view: a `.unity` scene file, or a Unity project dir (its first scene is used).
    #[arg(long)]
    world: Option<PathBuf>,
    /// Initial window width in pixels.
    #[arg(long, default_value_t = 1280)]
    width: u32,
    /// Initial window height in pixels.
    #[arg(long, default_value_t = 720)]
    height: u32,
    /// Initial camera orbit yaw, in degrees.
    #[arg(long, default_value_t = 35.0, allow_negative_numbers = true)]
    yaw: f32,
    /// Initial camera orbit pitch, in degrees.
    #[arg(long, default_value_t = 18.0, allow_negative_numbers = true)]
    pitch: f32,
    /// What the camera initially frames on (`avatar` by default when one is present; `head`; `world`).
    #[arg(long, value_enum)]
    frame: Option<FrameTarget>,
    /// Preview a chain-length change: `HINGE:FACTOR` scales the offsets of every bone below the
    /// bones named HINGE (`*` wildcards) — what `avatar physbone stretch` does to the prefab —
    /// e.g. `Skirt_0_*:1.5`. Repeatable. FBX avatars only.
    #[arg(long, value_name = "HINGE:FACTOR", value_parser = BoneStretch::parse)]
    stretch: Vec<BoneStretch>,
    /// Pose the avatar from a Unity prefab: every bone's local transform is taken from the
    /// GameObject of the same name (Unity's mirrored import undone), so the render shows what
    /// the prefab's transforms — stretched/re-angled chains, posed bones — will look like in
    /// Unity. FBX avatars only.
    #[arg(long, value_name = "PREFAB")]
    pose: Option<PathBuf>,
    /// Show a blendshape: `NAME:WEIGHT` (0 to 100; `NAME` alone is 100), `*` wildcards allowed, e.g.
    /// `vrc.v_aa:100`. Repeatable; `avatar fbx blendshapes` lists the names. FBX avatars only.
    #[arg(long, value_name = "NAME:WEIGHT", value_parser = BlendshapeWeight::parse)]
    blendshape: Vec<BlendshapeWeight>,
    /// Draw an FBX material with this image instead of its own diffuse texture:
    /// `MATERIAL_NAME=IMAGE.png` (repeatable). Preview a texture edit, or draw a material with
    /// its emission/mask map to see where that map lands on the mesh.
    #[arg(long, value_name = "NAME=IMAGE")]
    material_texture: Vec<String>,
}

#[derive(Args, Debug)]
pub struct RenderArgs {
    /// Avatar to render: an `.fbx`, `.gltf`, or `.glb` file (rest/bind pose).
    #[arg(long)]
    avatar: Option<PathBuf>,
    /// World/map to render: a `.unity` scene file, or a Unity project dir (its first scene is used).
    #[arg(long)]
    world: Option<PathBuf>,
    /// Output PNG path.
    #[arg(short, long, default_value = "render.png")]
    output: PathBuf,
    /// Several views in one picture, as a grid of `--width` x `--height` tiles in the order given:
    /// `front,left,back,three-quarter`. Left and right are the avatar's.
    #[arg(long, value_enum, value_delimiter = ',', conflicts_with_all = ["yaw", "turntable"])]
    views: Vec<View>,
    /// Write N frames of a full turn, starting at `--yaw`, as `<output>-000.png` and so on (for
    /// `ffmpeg -i render-%03d.png turn.mp4`).
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=999))]
    turntable: Option<u32>,
    /// Image width in pixels.
    #[arg(long, default_value_t = 960)]
    width: u32,
    /// Image height in pixels.
    #[arg(long, default_value_t = 720)]
    height: u32,
    /// Camera orbit yaw around the scene, in degrees: 90 is the front, 0 the avatar's left side.
    #[arg(long, default_value_t = 35.0, allow_negative_numbers = true)]
    yaw: f32,
    /// Camera orbit pitch above the scene, in degrees [default: 18, or 5 with --views].
    #[arg(long, allow_negative_numbers = true)]
    pitch: Option<f32>,
    /// What the camera frames on. `avatar` (the default when an avatar is dropped into a world)
    /// fills the shot with the avatar, the map visible around it; `head` closes in on the head, for
    /// expressions; `world` frames the whole scene.
    #[arg(long, value_enum)]
    frame: Option<FrameTarget>,
    /// Preview a chain-length change: `HINGE:FACTOR` scales the offsets of every bone below the
    /// bones named HINGE (`*` wildcards) — what `avatar physbone stretch` does to the prefab —
    /// e.g. `Skirt_0_*:1.5`. Repeatable. FBX avatars only.
    #[arg(long, value_name = "HINGE:FACTOR", value_parser = BoneStretch::parse)]
    stretch: Vec<BoneStretch>,
    /// Pose the avatar from a Unity prefab: every bone's local transform is taken from the
    /// GameObject of the same name (Unity's mirrored import undone), so the render shows what
    /// the prefab's transforms — stretched/re-angled chains, posed bones — will look like in
    /// Unity. FBX avatars only.
    #[arg(long, value_name = "PREFAB")]
    pose: Option<PathBuf>,
    /// Show a blendshape: `NAME:WEIGHT` (0 to 100; `NAME` alone is 100), `*` wildcards allowed, e.g.
    /// `vrc.v_aa:100`. Repeatable; `avatar fbx blendshapes` lists the names. FBX avatars only.
    #[arg(long, value_name = "NAME:WEIGHT", value_parser = BlendshapeWeight::parse)]
    blendshape: Vec<BlendshapeWeight>,
    /// Draw an FBX material with this image instead of its own diffuse texture:
    /// `MATERIAL_NAME=IMAGE.png` (repeatable). Preview a texture edit, or draw a material with
    /// its emission/mask map to see where that map lands on the mesh.
    #[arg(long, value_name = "NAME=IMAGE")]
    material_texture: Vec<String>,
}

/// Camera framing target for `avatar render`.
#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
enum FrameTarget {
    /// Frame on the avatar, with the surrounding map visible.
    Avatar,
    /// Close in on the avatar's head.
    Head,
    /// Frame on the entire scene's bounds.
    World,
}

/// A side of the avatar for `--views`.
#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
enum View {
    Front,
    Back,
    Left,
    Right,
    ThreeQuarter,
}

impl View {
    /// Camera yaw; an avatar faces +Z with its left side at +X.
    fn yaw(self) -> f32 {
        match self {
            View::Front => 90.0,
            View::Back => 270.0,
            View::Left => 0.0,
            View::Right => 180.0,
            View::ThreeQuarter => 55.0,
        }
    }
}

/// Build the renderable [`avatar_render::Scene`]: load the world (if any), drop the avatar at the
/// world's player-spawn point at human scale (or render it standalone), then frame a camera per yaw.
/// The `width`/`height` set the framing aspect. Shared by `render` (offscreen PNG) and `view`
/// (interactive window); prints a short progress summary as it goes.
#[allow(clippy::too_many_arguments)]
fn assemble_scene(
    avatar: Option<&Path>,
    world: Option<&Path>,
    width: u32,
    height: u32,
    yaws: &[f32],
    pitch: f32,
    frame: Option<FrameTarget>,
    how: &AvatarPose,
    material_textures: &[String],
) -> Result<(avatar_render::Scene, Vec<avatar_render::Camera>)> {
    if avatar.is_none() && world.is_none() {
        bail!("nothing to render: pass --avatar <model> and/or --world <scene|project>");
    }
    let mut meshes = Vec::new();
    let mut textures = texture::TextureSet::new();
    for spec in material_textures {
        let Some((name, img)) = spec.split_once('=') else {
            bail!("--material-texture '{spec}' is not NAME=IMAGE");
        };
        textures.override_material(name.trim(), PathBuf::from(img.trim()));
    }
    // Where to drop the avatar inside the world, and the bounds to frame on if framing on it.
    let mut spawn = None;
    let mut avatar_bounds = None;
    let mut head_bounds = None;
    if let Some(world) = world {
        let wl = render_scene::load_world(world, &mut textures)?;
        println!(
            "world: {} prop(s) + {} prefab instance(s) placed from {} ({} built-in / {} unresolved mesh refs skipped)",
            wl.placed,
            wl.placed_prefabs,
            world.display(),
            wl.skipped_builtin,
            wl.skipped_unresolved
        );
        spawn = wl.spawn;
        meshes.extend(wl.meshes);
    }
    if let Some(avatar) = avatar {
        // With a world, drop the avatar at its spawn point at human scale; otherwise render it alone.
        let av = match spawn {
            Some(p) if world.is_some() => {
                let (av, bounds) =
                    render_scene::load_avatar_in_world(avatar, p, &mut textures, how)?;
                println!(
                    "avatar: {} mesh(es) from {}, dropped at world spawn ({:.1}, {:.1}, {:.1})",
                    av.meshes.len(),
                    avatar.display(),
                    p.x,
                    p.y,
                    p.z
                );
                avatar_bounds = Some(bounds);
                av
            }
            _ => {
                if world.is_some() {
                    println!("note: world declares no spawn point; rendering avatar at the origin");
                }
                let av = render_scene::load_avatar(avatar, &mut textures, how)?;
                println!(
                    "avatar: {} mesh(es) from {}",
                    av.meshes.len(),
                    avatar.display()
                );
                avatar_bounds = render_scene::mesh_bounds(&av.meshes);
                av
            }
        };
        head_bounds = av.head;
        meshes.extend(av.meshes);
    }

    let textures = textures.into_textures();
    if !textures.is_empty() {
        println!("textures: {} decoded", textures.len());
    }
    // Default to framing on the avatar when one is present; `--frame world` overrides.
    let frame = frame.unwrap_or(if avatar_bounds.is_some() {
        FrameTarget::Avatar
    } else {
        FrameTarget::World
    });
    let focus = match frame {
        // Pull back to show the map around a world-placed avatar; frame a standalone avatar tightly
        // (with no world, the scene bounds already equal the avatar's).
        FrameTarget::Avatar if world.is_some() => {
            avatar_bounds.map(|b| render_scene::expand_bounds(b, 2.4))
        }
        // With a little of the neck and hair around it.
        FrameTarget::Head => match head_bounds {
            Some(b) => Some(render_scene::expand_bounds(b, 1.15)),
            None => bail!("--frame head: no avatar with a recognizable, skinned head bone"),
        },
        _ => None,
    };
    render_scene::scene_from_meshes(meshes, textures, width, height, yaws, pitch, focus)
}

/// Render an avatar and/or world scene to a PNG via the offscreen GPU pipeline.
pub fn render(args: &RenderArgs) -> Result<()> {
    let yaws: Vec<f32> = match args.turntable {
        Some(n) => (0..n)
            .map(|i| args.yaw + 360.0 * i as f32 / n as f32)
            .collect(),
        None if args.views.is_empty() => vec![args.yaw],
        None => args.views.iter().map(|v| v.yaw()).collect(),
    };
    let (scene, cameras) = assemble_scene(
        args.avatar.as_deref(),
        args.world.as_deref(),
        args.width,
        args.height,
        &yaws,
        args.pitch
            .unwrap_or(if args.views.is_empty() { 18.0 } else { 5.0 }),
        args.frame,
        &AvatarPose {
            stretch: args.stretch.clone(),
            pose_prefab: args.pose.clone(),
            blendshapes: args.blendshape.clone(),
        },
        &args.material_texture,
    )?;
    let tris: usize = scene.meshes.iter().map(|m| m.indices.len() / 3).sum();
    println!(
        "rendering {} mesh(es), {tris} triangles at {}x{} ...",
        scene.meshes.len(),
        args.width,
        args.height
    );
    // The renderer draws at least one pixel.
    let (width, height) = (args.width.max(1), args.height.max(1));
    if args.turntable.is_some() {
        avatar_render::render_each(&scene, &cameras, width, height, |i, image| {
            avatar_render::save_png(&frame_path(&args.output, i), width, height, &image)
        })?;
        let (first, last) = (
            frame_path(&args.output, 0),
            frame_path(&args.output, cameras.len() - 1),
        );
        println!("wrote {} to {}", first.display(), last.display());
        return Ok(());
    }
    let images = avatar_render::render_views(&scene, &cameras, width, height)?;
    // The cells left over match the pictures: a corner of one is background.
    let background = images[0].first_chunk().copied().unwrap_or_default();
    let (width, height, sheet) = avatar_render::contact_sheet(&images, width, height, background);
    avatar_render::save_png(&args.output, width, height, &sheet)?;
    println!("wrote {}", args.output.display());
    Ok(())
}

/// `out.png` → `out-007.png`.
fn frame_path(output: &Path, frame: usize) -> PathBuf {
    let stem = output.file_stem().unwrap_or_default().to_string_lossy();
    let ext = output.extension().unwrap_or("png".as_ref());
    output.with_file_name(format!("{stem}-{frame:03}.{}", ext.to_string_lossy()))
}

/// Open an interactive window onto the assembled scene (avatar in its world). Same geometry as
/// `render`, but live: drag to orbit, wheel to zoom, WASD/Space/Shift to walk, `R` to reset.
pub fn view(args: &ViewArgs) -> Result<()> {
    let (scene, _) = assemble_scene(
        args.avatar.as_deref(),
        args.world.as_deref(),
        args.width,
        args.height,
        &[args.yaw],
        args.pitch,
        args.frame,
        &AvatarPose {
            stretch: args.stretch.clone(),
            pose_prefab: args.pose.clone(),
            blendshapes: args.blendshape.clone(),
        },
        &args.material_texture,
    )?;
    let tris: usize = scene.meshes.iter().map(|m| m.indices.len() / 3).sum();
    println!(
        "opening viewer: {} mesh(es), {tris} triangles — drag = orbit, wheel = zoom, WASD/Space/Shift = walk, R = reset, Esc = quit",
        scene.meshes.len()
    );
    #[cfg(feature = "viewer")]
    {
        avatar_render::view(scene, "avatar viewer")
    }
    #[cfg(not(feature = "viewer"))]
    {
        let _ = scene;
        bail!("this build was compiled without the viewer; rebuild with `--features viewer`")
    }
}

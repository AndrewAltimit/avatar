//! Headless render smoke test. Requires a working GPU adapter (Vulkan/GL/Metal/DX); if none is
//! available (e.g. a CI box with no GPU), `render_to_rgba` returns an error and the test prints a
//! skip notice and passes, so the suite stays green everywhere.

use avatar_render::{Camera, Light, RenderMesh, Scene, Texture};
use glam::Vec3;

/// A unit cube centred at the origin.
fn cube() -> RenderMesh {
    let p = |x: f32, y: f32, z: f32| [x, y, z];
    let positions = vec![
        p(-1., -1., -1.),
        p(1., -1., -1.),
        p(1., 1., -1.),
        p(-1., 1., -1.),
        p(-1., -1., 1.),
        p(1., -1., 1.),
        p(1., 1., 1.),
        p(-1., 1., 1.),
    ];
    let indices = vec![
        0, 1, 2, 0, 2, 3, 4, 6, 5, 4, 7, 6, 4, 5, 1, 4, 1, 0, 3, 2, 6, 3, 6, 7, 4, 0, 3, 4, 3, 7,
        1, 5, 6, 1, 6, 2,
    ];
    RenderMesh::new(positions, indices).with_color([0.85, 0.4, 0.2, 1.0])
}

#[test]
fn renders_a_cube_to_pixels() {
    let (w, h) = (160u32, 120u32);
    let bg = [0.05f32, 0.06, 0.08, 1.0];
    let mut scene = Scene {
        meshes: vec![cube()],
        textures: Vec::new(),
        camera: Camera {
            eye: Vec3::splat(5.0),
            target: Vec3::ZERO,
            up: Vec3::Y,
            fov_y_deg: 45.0,
            znear: 0.1,
            zfar: 100.0,
        },
        light: Light::default(),
        background: bg,
    };
    let (min, max) = scene.world_bounds().expect("cube has bounds");
    scene.camera = Camera::frame_bounds(min, max, w as f32 / h as f32, 30.0, 20.0);

    let rgba = match avatar_render::render_to_rgba(&scene, w, h) {
        Ok(px) => px,
        Err(e) => {
            eprintln!("skip: no GPU adapter for offscreen render ({e:#})");
            return;
        }
    };

    assert_eq!(rgba.len(), (w * h * 4) as usize, "RGBA8 buffer size");

    // Background clear colour as it lands in the sRGB framebuffer's bytes.
    let bg8 = [
        (bg[0] * 255.0).round() as u8,
        (bg[1] * 255.0).round() as u8,
        (bg[2] * 255.0).round() as u8,
    ];
    // Some pixels must differ from the background — i.e. the cube actually drew.
    let non_bg = rgba
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| {
            (px[0] as i32 - bg8[0] as i32).abs() > 12
                || (px[1] as i32 - bg8[1] as i32).abs() > 12
                || (px[2] as i32 - bg8[2] as i32).abs() > 12
        })
        .count();
    let total = (w * h) as usize;
    assert!(
        non_bg > total / 50,
        "expected the cube to cover a meaningful area, got {non_bg}/{total} non-background pixels"
    );

    // Lit shading must produce a range of brightnesses across the cube's faces (not a flat fill):
    // the top face catches more of the directional light than the sides.
    let mut lo = 255u8;
    let mut hi = 0u8;
    for px in rgba.as_chunks::<4>().0 {
        let lum = px[0].max(px[1]).max(px[2]);
        if lum != bg8[0].max(bg8[1]).max(bg8[2]) {
            lo = lo.min(lum);
            hi = hi.max(lum);
        }
    }
    assert!(
        hi.saturating_sub(lo) > 20,
        "expected directional shading variation across faces (lo={lo}, hi={hi})"
    );
}

fn scene_of(meshes: Vec<RenderMesh>, textures: Vec<Texture>) -> Scene {
    let mut scene = Scene {
        meshes,
        textures,
        camera: Camera::frame_bounds(Vec3::NEG_ONE, Vec3::ONE, 1.0, 90.0, 0.0),
        light: Light::default(),
        background: [0.0, 0.0, 0.0, 1.0],
    };
    if let Some((min, max)) = scene.world_bounds() {
        scene.camera = Camera::frame_bounds(min, max, 1.0, 90.0, 0.0);
    }
    scene
}

/// A quad facing +Z whose normals and winding both point away from the camera.
fn inside_out_quad() -> RenderMesh {
    let mut quad = RenderMesh::new(
        vec![[-1., -1., 0.], [1., -1., 0.], [1., 1., 0.], [-1., 1., 0.]],
        vec![0, 2, 1, 0, 3, 2],
    )
    .with_color([1.0; 4]);
    quad.normals = vec![[0., 0., -1.]; 4];
    quad.uvs = vec![[0., 0.], [1., 0.], [1., 1.], [0., 1.]];
    quad
}

/// `None` (after a note) without a GPU adapter.
fn render(scene: &Scene, w: u32, h: u32) -> Option<Vec<u8>> {
    match avatar_render::render_to_rgba(scene, w, h) {
        Ok(px) => Some(px),
        Err(e) if format!("{e:#}").contains("adapter") => {
            eprintln!("skip: {e:#}");
            None
        }
        Err(e) => panic!("{e:#}"),
    }
}

fn pixel(px: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    px.as_chunks::<4>().0[(y * w + x) as usize]
}

#[test]
fn both_sides_of_a_surface_are_lit() {
    let mut facing = inside_out_quad();
    facing.normals = vec![[0., 0., 1.]; 4];
    let draw = |quad| render(&scene_of(vec![quad], vec![]), 64, 64);
    let (Some(away), Some(facing)) = (draw(inside_out_quad()), draw(facing)) else {
        return;
    };
    assert_eq!(pixel(&away, 64, 32, 32), pixel(&facing, 64, 32, 32));
    assert!(pixel(&facing, 64, 32, 32)[0] > 180);
}

/// The downlevel limit of 2048 made both of these a validation panic.
#[test]
fn draws_large_pictures_and_large_textures() {
    let white = Texture {
        width: 4096,
        height: 4,
        rgba: vec![255; 4096 * 4 * 4],
    };
    let mut quad = inside_out_quad();
    quad.texture = Some(0);
    let Some(px) = render(&scene_of(vec![quad], vec![white]), 2400, 16) else {
        return;
    };
    assert!(pixel(&px, 2400, 1200, 8)[0] > 180);
}

/// Fine stripes seen from afar average to an even grey instead of aliasing into bands, and a cut-out
/// edge is antialiased without making the picture transparent.
#[test]
fn textures_are_filtered_and_cutouts_antialiased() {
    // Square, so that a pixel covers as many texels down as across. On a one-row texture the footprint
    // is so anisotropic that the sampler reads the unfiltered level, and how even that comes out
    // depends on the GPU.
    let stripes = Texture {
        width: 1024,
        height: 1024,
        rgba: (0..1024 * 1024u32)
            .flat_map(|x| if x % 2 == 0 { [255; 4] } else { [0, 0, 0, 255] })
            .collect(),
    };
    let disc = Texture {
        width: 64,
        height: 64,
        rgba: (0..64 * 64i32)
            .flat_map(|i| {
                let (x, y) = (i % 64 - 32, i / 64 - 32);
                [255, 255, 255, if x * x + y * y < 700 { 255 } else { 0 }]
            })
            .collect(),
    };
    let mut quad = inside_out_quad();
    quad.texture = Some(0);
    let Some(px) = render(&scene_of(vec![quad.clone()], vec![stripes]), 101, 101) else {
        return;
    };
    let row: Vec<u8> = (30..70).map(|x| pixel(&px, 101, x, 50)[0]).collect();
    let (lo, hi) = (row.iter().min().unwrap(), row.iter().max().unwrap());
    assert!(*lo > 100 && hi - lo < 12, "even grey, got {lo}..{hi}");

    let Some(px) = render(&scene_of(vec![quad], vec![disc]), 101, 101) else {
        return;
    };
    let texels = px.as_chunks::<4>().0;
    assert!(texels.iter().all(|t| t[3] == 255), "opaque picture");
    let full = pixel(&px, 101, 50, 50)[0];
    let edge = texels.iter().filter(|t| t[0] > 10 && t[0] < full - 10);
    assert!(edge.count() > 30, "partly covered edge pixels");
}

/// Each render used to load and unload the graphics driver on its own thread, which could crash it.
#[test]
fn renders_from_several_threads() {
    let draw = || render(&scene_of(vec![inside_out_quad()], vec![]), 64, 64);
    let Some(expected) = draw() else {
        return;
    };
    std::thread::scope(|s| {
        let threads: Vec<_> = (0..4).map(|_| s.spawn(draw)).collect();
        for t in threads {
            assert!(t.join().unwrap().as_ref() == Some(&expected));
        }
    });
}

#[test]
fn an_oversized_picture_is_an_error() {
    let scene = scene_of(vec![inside_out_quad()], vec![]);
    let error = avatar_render::render_to_rgba(&scene, 1_000_000, 1).unwrap_err();
    let error = format!("{error:#}");
    assert!(error.contains("1000000x1") || error.contains("adapter"));
}

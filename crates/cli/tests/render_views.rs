//! `avatar render` end to end on the synthetic humanoid. Skips itself without a GPU adapter.

use std::path::{Path, PathBuf};
use std::process::Command;

/// A scratch directory holding `avatar.fbx`, removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("avatar-render-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("avatar.fbx"),
            avatar_testkit::fbx::humanoid_skinned(),
        )
        .unwrap();
        Scratch(dir)
    }

    /// `avatar render` on the FBX with 64x64 tiles. `false` (after a note) without a GPU.
    fn render(&self, args: &[&str]) -> bool {
        let out = Command::new(env!("CARGO_BIN_EXE_avatar"))
            .current_dir(&self.0)
            .args(["render", "--avatar", "avatar.fbx"])
            .args(["--width", "64", "--height", "64", "-o", "out.png"])
            .args(args)
            .output()
            .unwrap();
        let error = String::from_utf8_lossy(&out.stderr);
        if error.contains("adapter") {
            eprintln!("skip: {error}");
            return false;
        }
        assert!(out.status.success(), "{error}");
        true
    }

    fn image(&self, name: &str) -> image::RgbaImage {
        image::open(self.0.join(name)).unwrap().to_rgba8()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn tile(sheet: &image::RgbaImage, column: u32, row: u32) -> image::RgbaImage {
    image::imageops::crop_imm(sheet, column * 64, row * 64, 64, 64).to_image()
}

/// Columns of a picture that are not all background, as (first, last).
fn drawn_columns(picture: &image::RgbaImage) -> (u32, u32) {
    let background = *picture.get_pixel(0, 0);
    let drawn = |x: &u32| (0..picture.height()).any(|y| *picture.get_pixel(*x, y) != background);
    let columns: Vec<u32> = (0..picture.width()).filter(drawn).collect();
    (columns[0], columns[columns.len() - 1])
}

#[test]
fn views_tile_into_one_picture() {
    let dir = Scratch::new("views");
    if !dir.render(&["--views", "front,left,back"]) {
        return;
    }
    let sheet = dir.image("out.png");
    assert_eq!(sheet.dimensions(), (128, 128));
    let width = |t: &image::RgbaImage| {
        let (first, last) = drawn_columns(t);
        last - first
    };
    let (front, side) = (tile(&sheet, 0, 0), tile(&sheet, 1, 0));
    // Arms out to the sides, then one of them towards the camera.
    let (front_width, side_width) = (width(&front), width(&side));
    assert!(
        front_width > 30 && side_width * 2 < front_width,
        "{front_width} {side_width}"
    );
    let empty = tile(&sheet, 1, 1);
    assert!(empty.pixels().all(|p| p == front.get_pixel(0, 0)));
}

#[test]
fn a_turntable_is_a_frame_sequence() {
    let dir = Scratch::new("turntable");
    if !dir.render(&["--turntable", "4", "--yaw", "90"]) {
        return;
    }
    assert!(!Path::new(&dir.0.join("out.png")).exists());
    assert_ne!(dir.image("out-000.png"), dir.image("out-001.png"));
    assert!(dir.0.join("out-003.png").exists());
    assert!(!dir.0.join("out-004.png").exists());
}

#[test]
fn a_blendshape_shows_in_a_head_shot() {
    let dir = Scratch::new("shape");
    let head = ["--frame", "head", "--yaw", "90"];
    if !dir.render(&head) {
        return;
    }
    let rest = dir.image("out.png");
    dir.render(&[&head[..], &["--blendshape", "vrc.v_aa:100"]].concat());
    let open = dir.image("out.png");
    let changed = rest.pixels().zip(open.pixels()).filter(|(a, b)| a != b);
    assert!(changed.count() > 20);
}

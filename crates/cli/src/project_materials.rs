//! The materials a Unity project puts on an avatar's FBX. The texture paths stored inside an FBX are
//! the author's, and often stale; what the avatar actually wears is on the renderers of the prefab or
//! scene it is used in, or else in the model importer's material remap.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use avatar_unity_yaml::{UnityFile, field_str, ref_fileid, ref_guid};

use crate::texture::{SlotStyle, TextureSet};
use crate::world::{
    build_guid_index, project_root_of, read_material_remap, resolve_scene_material,
};

pub struct ProjectMaterials {
    guid_index: HashMap<String, PathBuf>,
    /// The prefab or scene `renderers` came from.
    pub used_in: Option<PathBuf>,
    /// Renderer GameObject name → the `.mat` guid of each slot (empty for a built-in or empty slot).
    renderers: HashMap<String, Vec<String>>,
    /// FBX material name → `.mat` guid.
    remap: HashMap<String, String>,
    styles: HashMap<String, SlotStyle>,
}

impl ProjectMaterials {
    /// `None` if `fbx` isn't an imported asset of a Unity project. `prefer` is the prefab to take the
    /// renderers from if it uses the FBX; otherwise it is the first one that does.
    pub fn of(fbx: &Path, prefer: Option<&Path>) -> Option<Self> {
        let root = project_root_of(fbx)?;
        let mut meta = fbx.as_os_str().to_owned();
        meta.push(".meta");
        let guid = avatar_unity_yaml::meta_guid(&std::fs::read_to_string(meta).ok()?)?;

        let mut files = avatar_unity_yaml::walk_assets(&root.join("Assets"));
        files.retain(|p| p.extension().is_some_and(|e| e == "prefab" || e == "unity"));
        files.sort();
        let used = prefer
            .map(Path::to_path_buf)
            .into_iter()
            .chain(files)
            .find_map(|path| {
                let text = String::from_utf8_lossy(&std::fs::read(&path).ok()?).into_owned();
                if !text.contains(guid.as_str()) {
                    return None;
                }
                let found = renderers_of(&UnityFile::parse_lossy(&text), &guid);
                (!found.is_empty()).then_some((path, found))
            });
        let (used_in, renderers) = used.map(|(p, r)| (Some(p), r)).unwrap_or_default();
        Some(ProjectMaterials {
            guid_index: build_guid_index(&root),
            used_in,
            renderers,
            remap: read_material_remap(fbx),
            styles: HashMap::new(),
        })
    }

    /// How the project draws `slot` of `mesh`, whose FBX material is `material`. `None` if it doesn't
    /// say, or its texture can't be read.
    pub fn style(
        &mut self,
        mesh: &str,
        slot: usize,
        material: &str,
        tex: &mut TextureSet,
    ) -> Option<SlotStyle> {
        let guid = self
            .renderers
            .get(mesh)
            .and_then(|slots| slots.get(slot))
            .filter(|guid| self.guid_index.contains_key(*guid))
            .or_else(|| self.remap.get(material))
            .filter(|guid| self.guid_index.contains_key(*guid))?;
        let style = resolve_scene_material(guid, &self.guid_index, tex, &mut self.styles);
        style.texture.is_some().then_some(style)
    }
}

/// The material slots of every renderer in `file` that draws a mesh of the model `guid`.
fn renderers_of(file: &UnityFile, guid: &str) -> HashMap<String, Vec<String>> {
    let mut names = HashMap::new();
    let mut slots = HashMap::new();
    let mut drawn = Vec::new();
    for doc in &file.documents {
        // GameObject (1), MeshRenderer (23), MeshFilter (33), SkinnedMeshRenderer (137).
        if doc.class_id == 1 {
            names.extend(doc.name_text().map(|name| (doc.file_id, name)));
        }
        let Some(object) = ref_fileid(&doc.body, "m_GameObject") else {
            continue;
        };
        if matches!(doc.class_id, 23 | 137)
            && let Some(materials) = doc.body["m_Materials"].as_vec()
        {
            let guid = |m| field_str(m, "guid").unwrap_or_default().to_string();
            slots.insert(object, materials.iter().map(guid).collect());
        }
        if matches!(doc.class_id, 33 | 137) && ref_guid(&doc.body, "m_Mesh") == Some(guid) {
            drawn.push(object);
        }
    }
    drawn
        .iter()
        .filter_map(|object| Some((names.remove(object)?, slots.remove(object)?)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const FBX: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa1";
    const WORN: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa2";
    const REMAPPED: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa3";
    const IMAGE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa4";

    #[test]
    fn a_renderer_beats_the_remap_beats_the_fbx() {
        let root = std::env::temp_dir().join(format!("avatar-materials-{}", std::process::id()));
        let assets = root.join("Assets");
        std::fs::create_dir_all(&assets).unwrap();
        let write = |name: &str, guid: &str, meta: &str, bytes: &[u8]| {
            std::fs::write(assets.join(name), bytes).unwrap();
            let meta = format!("fileFormatVersion: 2\nguid: {guid}\n{meta}");
            std::fs::write(assets.join(format!("{name}.meta")), meta).unwrap();
        };
        let material = |red: f32| {
            format!(
                "--- !u!21 &2100000\nMaterial:\n  m_SavedProperties:\n    m_TexEnvs:\n    - _MainTex:\n        \
                 m_Texture: {{fileID: 2800000, guid: {IMAGE}, type: 3}}\n    m_Colors:\n    - _Color: {{r: {red}, g: 0, b: 0, a: 1}}\n"
            )
        };
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbaImage::new(1, 1)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        write("hair.png", IMAGE, "", png.get_ref());
        write("Worn.mat", WORN, "", material(0.25).as_bytes());
        write("Remapped.mat", REMAPPED, "", material(0.5).as_bytes());
        let remap = format!(
            "ModelImporter:\n  externalObjects:\n  - first:\n      type: UnityEngine:Material\n      name: Hair\n    second: {{fileID: 2100000, guid: {REMAPPED}, type: 2}}\n"
        );
        write("body.fbx", FBX, &remap, b"");
        let scene = format!(
            "--- !u!1 &1\nGameObject:\n  m_Name: Body\n--- !u!137 &2\nSkinnedMeshRenderer:\n  m_GameObject: {{fileID: 1}}\n  \
             m_Materials:\n  - {{fileID: 2100000, guid: {WORN}, type: 2}}\n  - {{fileID: 0}}\n  m_Mesh: {{fileID: 4300000, guid: {FBX}, type: 3}}\n"
        );
        std::fs::write(assets.join("Scene.unity"), scene).unwrap();

        let mut materials = ProjectMaterials::of(&assets.join("body.fbx"), None).unwrap();
        let mut tex = TextureSet::new();
        let mut red = |mesh, slot, material| {
            let style = materials.style(mesh, slot, material, &mut tex);
            style.map(|s| (s.color[0] * 1000.0).round() as i32)
        };
        // 0.25 and 0.5 sRGB, in linear thousandths.
        assert_eq!(red("Body", 0, "Hair"), Some(51));
        assert_eq!(red("Body", 1, "Hair"), Some(214), "an empty slot");
        assert_eq!(red("Tail", 0, "Hair"), Some(214), "no such renderer");
        assert_eq!(red("Tail", 0, "Fur"), None);
        std::fs::remove_dir_all(&root).unwrap();
    }
}

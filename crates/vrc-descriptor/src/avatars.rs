//! Telling an avatar's own objects apart from the rest of the file it is in. A prefab usually *is*
//! the avatar, but a scene also has a sun, a camera, props, and maybe other avatars.

use std::collections::{HashMap, HashSet};

use avatar_unity_yaml::{UnityDocument, UnityFile, field_i64};

use crate::{VrcAsset, classify};

/// One avatar of a prefab or scene.
#[derive(Debug, Clone)]
pub struct AvatarScope {
    /// The name of the GameObject carrying the descriptor.
    pub name: Option<String>,
    /// The avatar's objects: its GameObject, everything below that, their components, and the
    /// prefab instances nested in there (with the placeholders for the objects inside those).
    pub file: UnityFile,
    /// `false` if the file doesn't say where the descriptor sits, so `file` is all of it.
    pub isolated: bool,
}

/// Every avatar (GameObject with a VRC Avatar Descriptor) in a file, in file order.
pub fn avatars_in(file: &UnityFile) -> Vec<AvatarScope> {
    file.documents
        .iter()
        .filter(|d| matches!(classify(d), Some(VrcAsset::Descriptor(_))))
        .map(|descriptor| {
            let root = file_id(descriptor, "m_GameObject");
            let object = root.and_then(|id| {
                let mut objects = file.documents.iter();
                objects.find(|d| d.class_id == GAME_OBJECT && d.file_id == id)
            });
            let ids = object.and_then(|o| subtree(file, o.file_id));
            AvatarScope {
                name: object.and_then(UnityDocument::name_text),
                isolated: ids.is_some(),
                file: match ids {
                    None => file.clone(),
                    Some(ids) => UnityFile {
                        documents: file
                            .documents
                            .iter()
                            .filter(|d| ids.contains(&d.file_id))
                            .cloned()
                            .collect(),
                    },
                },
            }
        })
        .collect()
}

const GAME_OBJECT: u32 = 1;
const PREFAB_INSTANCE: u32 = 1001;

fn is_transform(doc: &UnityDocument) -> bool {
    matches!(doc.class_id, 4 | 224)
}

/// The non-null local reference `key` holds.
fn file_id(doc: &UnityDocument, key: &str) -> Option<i64> {
    field_i64(&doc.body[key], "fileID").filter(|&id| id != 0)
}

/// The fileIDs of every document belonging to GameObject `root` or anything below it. `None` if the
/// file has no transform for it, leaving nothing to go by.
fn subtree(file: &UnityFile, root: i64) -> Option<HashSet<i64>> {
    // What each document belongs to: it is part of the avatar if any of these are.
    let owners = |doc: &UnityDocument| -> Vec<i64> {
        if doc.stripped {
            return file_id(doc, "m_PrefabInstance").into_iter().collect();
        }
        match doc.class_id {
            // Found through its transform.
            GAME_OBJECT => Vec::new(),
            PREFAB_INSTANCE => {
                field_i64(&doc.body["m_Modification"]["m_TransformParent"], "fileID")
                    .into_iter()
                    .collect()
            }
            _ if is_transform(doc) => file_id(doc, "m_Father").into_iter().collect(),
            _ => file_id(doc, "m_GameObject").into_iter().collect(),
        }
    };
    let mut owned: HashMap<i64, Vec<i64>> = HashMap::new();
    let mut has_transform = false;
    for doc in &file.documents {
        for owner in owners(doc).into_iter().filter(|&id| id != 0) {
            owned.entry(owner).or_default().push(doc.file_id);
        }
        if is_transform(doc)
            && !doc.stripped
            && let Some(object) = file_id(doc, "m_GameObject")
        {
            has_transform |= object == root;
            owned.entry(object).or_default().push(doc.file_id);
            // The transform leads down the hierarchy; its GameObject leads to the components.
            owned.entry(doc.file_id).or_default().push(object);
            let children = doc.body["m_Children"].as_vec().into_iter().flatten();
            for child in children.filter_map(|c| field_i64(c, "fileID")) {
                owned.entry(doc.file_id).or_default().push(child);
            }
        }
        // A descriptor added to a prefab instance's root object: the instance is the avatar.
        if doc.stripped
            && doc.file_id == root
            && let Some(instance) = file_id(doc, "m_PrefabInstance")
        {
            has_transform = true;
            owned.entry(root).or_default().push(instance);
        }
    }
    if !has_transform {
        return None;
    }
    let mut found = HashSet::from([root]);
    let mut queue = vec![root];
    while let Some(id) = queue.pop() {
        for &next in owned.get(&id).into_iter().flatten() {
            if found.insert(next) {
                queue.push(next);
            }
        }
    }
    Some(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DESCRIPTOR: &str = "ViewPosition: {x: 0, y: 1, z: 0}\n  baseAnimationLayers: []";

    fn ids(scope: &AvatarScope) -> Vec<i64> {
        scope.file.documents.iter().map(|d| d.file_id).collect()
    }

    /// A GameObject `id` with its transform `id + 1`.
    fn object(id: i64, name: &str, father: i64, children: &[i64]) -> String {
        let children: String = children
            .iter()
            .map(|c| format!("  - {{fileID: {c}}}\n"))
            .collect();
        format!(
            "--- !u!1 &{id}\nGameObject:\n  m_Name: {name}\n--- !u!4 &{}\nTransform:\n  \
             m_GameObject: {{fileID: {id}}}\n  m_Father: {{fileID: {father}}}\n  m_Children:\n{children}",
            id + 1
        )
    }

    fn component(class: i64, id: i64, object: i64, fields: &str) -> String {
        format!("--- !u!{class} &{id}\nX:\n  m_GameObject: {{fileID: {object}}}\n  {fields}\n")
    }

    #[test]
    fn a_scene_is_split_into_its_avatars() {
        let scene = object(10, "Sun", 0, &[])
            + &component(108, 12, 10, "m_Type: 1")
            + &object(20, "Miku", 0, &[31])
            + &component(114, 22, 20, DESCRIPTOR)
            + &object(30, "Hips", 21, &[])
            + &component(136, 32, 30, "m_Radius: 1")
            // A prop nested under the hips, with a collider added to an object inside it.
            + "--- !u!1001 &40\nPrefabInstance:\n  m_Modification:\n    m_TransformParent: {fileID: 31}\n"
            + "--- !u!1 &41 stripped\nGameObject:\n  m_PrefabInstance: {fileID: 40}\n"
            + &component(136, 42, 41, "m_Radius: 1")
            // A prefab elsewhere in the scene.
            + "--- !u!1001 &50\nPrefabInstance:\n  m_Modification:\n    m_TransformParent: {fileID: 0}\n"
            + &object(60, "Other", 0, &[])
            + &component(114, 62, 60, DESCRIPTOR);
        let avatars = avatars_in(&UnityFile::parse(&scene).unwrap());
        assert_eq!(avatars.len(), 2);
        assert_eq!(avatars[0].name.as_deref(), Some("Miku"));
        assert_eq!(ids(&avatars[0]), [20, 21, 22, 30, 31, 32, 40, 41, 42]);
        assert_eq!(ids(&avatars[1]), [60, 61, 62]);
        assert!(avatars.iter().all(|a| a.isolated));
    }

    #[test]
    fn a_descriptor_on_a_prefab_instance_takes_the_instance() {
        let scene = "--- !u!1001 &40\nPrefabInstance:\n  m_Modification:\n    m_TransformParent: {fileID: 0}\n\
                     --- !u!1 &41 stripped\nGameObject:\n  m_PrefabInstance: {fileID: 40}\n\
                     --- !u!4 &43 stripped\nTransform:\n  m_PrefabInstance: {fileID: 40}\n"
            .to_string()
            + &component(114, 42, 41, DESCRIPTOR)
            + &object(50, "Hat", 43, &[])
            + &object(60, "Sun", 0, &[]);
        let avatars = avatars_in(&UnityFile::parse(&scene).unwrap());
        assert_eq!(ids(&avatars[0]), [40, 41, 43, 42, 50, 51]);
    }

    #[test]
    fn without_a_hierarchy_the_file_is_the_avatar() {
        let file = component(114, 1, 0, DESCRIPTOR) + &component(108, 2, 9, "m_Type: 1");
        let avatars = avatars_in(&UnityFile::parse(&file).unwrap());
        assert_eq!(ids(&avatars[0]), [1, 2]);
        assert!(!avatars[0].isolated);
    }
}

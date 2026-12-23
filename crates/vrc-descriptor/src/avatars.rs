//! Telling an avatar's own objects apart from the rest of the file it is in. A prefab usually *is*
//! the avatar, but a scene also has a sun, a camera, props, and maybe other avatars.

use std::collections::{HashMap, HashSet};

use avatar_unity_yaml::{UnityDocument, UnityFile, Yaml, field_i64, scalar_text};

use crate::{VrcAsset, classify};

/// One avatar of a prefab or scene.
#[derive(Debug, Clone)]
pub struct AvatarScope {
    /// The name of the GameObject carrying the descriptor.
    pub name: Option<String>,
    /// The avatar's objects: its GameObject, everything below that, their components, and the
    /// prefab instances nested in there (with the placeholders for the objects inside those). Objects
    /// tagged `EditorOnly` are left out along with everything below them, as in a build.
    pub file: UnityFile,
    /// `false` if the file doesn't say where the descriptor sits, so `file` is all of it.
    pub isolated: bool,
}

/// Every avatar (GameObject with a VRC Avatar Descriptor) in a file, in file order.
pub fn avatars_in(file: &UnityFile) -> Vec<AvatarScope> {
    let descriptors: Vec<&UnityDocument> = file
        .documents
        .iter()
        .filter(|d| matches!(classify(d), Some(VrcAsset::Descriptor(_))))
        .collect();
    if descriptors.is_empty() {
        return Vec::new();
    }
    let ownership = Ownership::of(file);
    descriptors
        .into_iter()
        .map(|descriptor| {
            let root = file_id(descriptor, "m_GameObject");
            let object = root.and_then(|id| {
                let mut objects = file.documents.iter();
                objects.find(|d| d.class_id == GAME_OBJECT && d.file_id == id)
            });
            let ids = object.and_then(|o| ownership.subtree(o.file_id));
            AvatarScope {
                name: object.and_then(|o| o.name_text().or_else(|| instance_name(file, o))),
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

/// The overrides of property `path` in a prefab instance: the overridden object's fileID inside the
/// prefab, and the value.
fn overrides<'a>(
    instance: &'a UnityDocument,
    path: &'static str,
) -> impl Iterator<Item = (i64, &'a Yaml)> {
    let list = instance.body["m_Modification"]["m_Modifications"].as_vec();
    list.into_iter()
        .flatten()
        .filter(move |m| m["propertyPath"].as_str() == Some(path))
        .filter_map(|m| Some((field_i64(&m["target"], "fileID")?, &m["value"])))
}

/// The name a prefab instance gives the object `placeholder` stands for.
fn instance_name(file: &UnityFile, placeholder: &UnityDocument) -> Option<String> {
    let instance = file_id(placeholder, "m_PrefabInstance")?;
    let inside = file_id(placeholder, "m_CorrespondingSourceObject")?;
    let mut documents = file.documents.iter();
    let instance = documents.find(|d| d.class_id == PREFAB_INSTANCE && d.file_id == instance)?;
    let (_, name) = overrides(instance, "m_Name").find(|(target, _)| *target == inside)?;
    scalar_text(name)
}

/// The documents of `file` that Unity leaves out of a build: objects tagged `EditorOnly`, and all
/// that belongs to them or is below them. An avatar that is itself tagged is not among them.
pub fn editor_only_documents(file: &UnityFile) -> HashSet<i64> {
    let ownership = Ownership::of(file);
    let mut avatars = HashSet::new();
    for d in &file.documents {
        if matches!(classify(d), Some(VrcAsset::Descriptor(_)))
            && let Some(object) = file_id(d, "m_GameObject")
        {
            avatars.insert(object);
            avatars.extend(ownership.instance_of.get(&object));
        }
    }
    let tagged = ownership.editor_only.values().copied();
    let mut found: HashSet<i64> = tagged.filter(|o| !avatars.contains(o)).collect();
    let mut queue: Vec<i64> = found.iter().copied().collect();
    while let Some(id) = queue.pop() {
        for &next in ownership.owned.get(&id).into_iter().flatten() {
            if found.insert(next) {
                queue.push(next);
            }
        }
    }
    found
}

/// What belongs to what in a file, gathered once for all of its avatars.
#[derive(Default)]
struct Ownership {
    /// Document → the documents that are part of an avatar if it is.
    owned: HashMap<i64, Vec<i64>>,
    /// GameObjects with a transform of their own.
    placed: HashSet<i64>,
    /// Placeholder of an object in a prefab instance → that instance.
    instance_of: HashMap<i64, i64>,
    /// GameObjects tagged `EditorOnly` and their transforms → the GameObject; prefab instances whose
    /// root is tagged and their placeholders → the instance. Unity strips these from builds, so they
    /// never reach VRChat. <https://docs.unity3d.com/Manual/Tags.html>
    editor_only: HashMap<i64, i64>,
}

impl Ownership {
    fn of(file: &UnityFile) -> Self {
        // What each document belongs to: it is part of the avatar if any of these are.
        let owners = |doc: &UnityDocument| -> Option<i64> {
            if doc.stripped {
                return file_id(doc, "m_PrefabInstance");
            }
            match doc.class_id {
                // Found through its transform.
                GAME_OBJECT => None,
                PREFAB_INSTANCE => {
                    field_i64(&doc.body["m_Modification"]["m_TransformParent"], "fileID")
                }
                _ if is_transform(doc) => file_id(doc, "m_Father"),
                _ => file_id(doc, "m_GameObject"),
            }
        };
        let mut out = Ownership::default();
        for doc in &file.documents {
            if doc.class_id == GAME_OBJECT && doc.body["m_TagString"].as_str() == Some("EditorOnly")
            {
                out.editor_only.insert(doc.file_id, doc.file_id);
            }
        }
        out.tag_instances(file);
        for doc in &file.documents {
            if let Some(owner) = owners(doc).filter(|&id| id != 0) {
                out.owned.entry(owner).or_default().push(doc.file_id);
            }
            if is_transform(doc)
                && !doc.stripped
                && let Some(object) = file_id(doc, "m_GameObject")
            {
                out.placed.insert(object);
                if out.editor_only.contains_key(&object) {
                    out.editor_only.insert(doc.file_id, object);
                }
                out.owned.entry(object).or_default().push(doc.file_id);
                // The transform leads down the hierarchy; its GameObject leads to the components.
                let below = out.owned.entry(doc.file_id).or_default();
                below.push(object);
                let children = doc.body["m_Children"].as_vec().into_iter().flatten();
                below.extend(children.filter_map(|c| field_i64(c, "fileID")));
            }
            if doc.stripped
                && let Some(instance) = file_id(doc, "m_PrefabInstance")
            {
                out.instance_of.insert(doc.file_id, instance);
            }
        }
        out
    }

    /// Find the prefab instances, and the objects in them, that an override tags `EditorOnly`.
    fn tag_instances(&mut self, file: &UnityFile) {
        // Instance → the objects tagged in it, by their fileID in the prefab.
        let mut tagged: HashMap<i64, HashSet<i64>> = HashMap::new();
        for doc in file
            .documents
            .iter()
            .filter(|d| d.class_id == PREFAB_INSTANCE)
        {
            let objects: HashSet<i64> = overrides(doc, "m_TagString")
                .filter(|(_, tag)| tag.as_str() == Some("EditorOnly"))
                .map(|(target, _)| target)
                .collect();
            if objects.is_empty() {
                continue;
            }
            // Unity always overrides the root's name. With other names overridden too, there is no
            // telling which is the root without the prefab, so leave the instance in.
            let named: HashSet<i64> = overrides(doc, "m_Name").map(|(target, _)| target).collect();
            if named.len() == 1 && named.is_subset(&objects) {
                self.editor_only.insert(doc.file_id, doc.file_id);
            }
            tagged.insert(doc.file_id, objects);
        }
        for doc in file.documents.iter().filter(|d| d.stripped) {
            let Some(instance) = file_id(doc, "m_PrefabInstance") else {
                continue;
            };
            let inside = file_id(doc, "m_CorrespondingSourceObject");
            if self.editor_only.contains_key(&instance) {
                self.editor_only.insert(doc.file_id, instance);
            } else if inside
                .is_some_and(|id| tagged.get(&instance).is_some_and(|t| t.contains(&id)))
            {
                self.editor_only.insert(doc.file_id, doc.file_id);
            }
        }
    }

    /// The fileIDs of every document belonging to GameObject `root` or anything below it. `None` if
    /// the file has no transform for it, leaving nothing to go by.
    fn subtree(&self, root: i64) -> Option<HashSet<i64>> {
        let mut found = HashSet::from([root]);
        let mut queue = vec![root];
        // A descriptor added to a prefab instance's root object: the instance is the avatar.
        let own_instance = self.instance_of.get(&root);
        if let Some(&instance) = own_instance {
            found.insert(instance);
            queue.push(instance);
        } else if !self.placed.contains(&root) {
            return None;
        }
        while let Some(id) = queue.pop() {
            for &next in self.owned.get(&id).into_iter().flatten() {
                let stripped = self
                    .editor_only
                    .get(&next)
                    .is_some_and(|o| *o != root && Some(o) != own_instance);
                if !stripped && found.insert(next) {
                    queue.push(next);
                }
            }
        }
        Some(found)
    }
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
    fn editor_only_objects_are_not_part_of_the_avatar() {
        let tagged = object(30, "Reference", 21, &[41]).replacen(
            "m_Name",
            "m_TagString: EditorOnly\n  m_Name",
            1,
        );
        let scene = object(20, "Miku", 0, &[31, 51])
            + &component(114, 22, 20, DESCRIPTOR)
            + &tagged
            + &component(108, 32, 30, "m_Type: 1")
            + &object(40, "Below", 31, &[])
            + &object(50, "Hips", 21, &[]);
        let avatars = avatars_in(&UnityFile::parse(&scene).unwrap());
        assert_eq!(ids(&avatars[0]), [20, 21, 22, 50, 51]);

        // Tagging the avatar itself, as some do to keep a spare out of the scene, hides nothing.
        let spare = scene.replacen("m_Name: Miku", "m_Name: Miku\n  m_TagString: EditorOnly", 1);
        let avatars = avatars_in(&UnityFile::parse(&spare).unwrap());
        assert_eq!(ids(&avatars[0]), [20, 21, 22, 50, 51]);
    }

    /// Prefab instance 40 under transform `parent`, with its root's placeholders 41 and 43. In the
    /// prefab the root object is 7 and another one is 8; `tagged` of them is EditorOnly.
    fn instance(parent: i64, tagged: i64) -> String {
        let set = |target: i64, path: &str, value: &str| {
            format!(
                "    - target: {{fileID: {target}, guid: aaaa}}\n      propertyPath: {path}\n      value: {value}\n"
            )
        };
        format!(
            "--- !u!1001 &40\nPrefabInstance:\n  m_Modification:\n    m_TransformParent: {{fileID: {parent}}}\n    \
             m_Modifications:\n{}{}\
             --- !u!1 &41 stripped\nGameObject:\n  m_CorrespondingSourceObject: {{fileID: 7, guid: aaaa}}\n  \
             m_PrefabInstance: {{fileID: 40}}\n\
             --- !u!4 &43 stripped\nTransform:\n  m_CorrespondingSourceObject: {{fileID: 9, guid: aaaa}}\n  \
             m_PrefabInstance: {{fileID: 40}}\n",
            set(7, "m_Name", "Ghost"),
            set(tagged, "m_TagString", "EditorOnly"),
        )
    }

    #[test]
    fn an_editor_only_prefab_instance_is_not_part_of_the_avatar() {
        let scene = |tagged| {
            let text = object(20, "Miku", 0, &[43])
                + &component(114, 22, 20, DESCRIPTOR)
                + &instance(21, tagged)
                + &component(108, 42, 41, "m_Type: 1")
                + &object(50, "Hat", 43, &[]);
            UnityFile::parse(&text).unwrap()
        };
        assert_eq!(ids(&avatars_in(&scene(7))[0]), [20, 21, 22]);
        let mut hidden: Vec<i64> = editor_only_documents(&scene(7)).into_iter().collect();
        hidden.sort();
        assert_eq!(hidden, [40, 41, 42, 43, 50, 51]);
        // Tagging something else inside the instance leaves the rest of it in.
        assert_eq!(ids(&avatars_in(&scene(8))[0]).len(), 9);
        assert!(editor_only_documents(&scene(8)).is_empty());

        // An avatar that is a prefab instance has the instance's name, and is an avatar though tagged.
        let text = instance(0, 7) + &component(114, 42, 41, DESCRIPTOR);
        let file = UnityFile::parse(&text).unwrap();
        let avatars = avatars_in(&file);
        assert_eq!(avatars[0].name.as_deref(), Some("Ghost"));
        assert_eq!(ids(&avatars[0]), [40, 41, 43, 42]);
        assert!(editor_only_documents(&file).is_empty());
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

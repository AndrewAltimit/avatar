//! VRChat's Avatar-Dynamics components — PhysBones, contacts, constraints, raycasts — read from a
//! prefab/scene: recognizing them, and measuring the quantities VRChat ranks and hard-caps. Shared
//! by `avatar-stats` (the performance rank) and `avatar-lint` (the PhysBone and mobile-cap rules).
//!
//! Components are recognized **structurally**, by their serialized fields, like the rest of this
//! crate. Definitions: <https://creators.vrchat.com/avatars/avatar-performance-ranking-system/>.

use std::collections::{HashMap, HashSet};

use avatar_unity_yaml::{
    UnityFile, Yaml, field_bool, field_f64, field_i64, field_text, scalar_text,
};

use crate::AssetRef;

/// A VRChat component recognized from a `MonoBehaviour` body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VrcComponent {
    PhysBone,
    PhysBoneCollider,
    /// A contact sender or receiver that counts toward the performance rank.
    Contact,
    /// A contact sender or receiver filtered to "Local Only", which VRChat does not rank.
    /// <https://creators.vrchat.com/common-components/contacts/#filtering>
    LocalOnlyContact,
    /// `VRCRaycast`.
    Raycast,
    /// `VRCHeadChop`.
    HeadChop,
    /// Any of the `VRC*Constraint` components.
    Constraint,
}

impl VrcComponent {
    pub fn of(body: &Yaml) -> Option<Self> {
        let has = |key: &str| !body[key].is_badvalue();
        if has("collisionTags") {
            Some(if field_bool(body, "localOnly").unwrap_or(false) {
                Self::LocalOnlyContact
            } else {
                Self::Contact
            })
        } else if has("bonesAsSpheres") || has("insideBounds") {
            Some(Self::PhysBoneCollider)
        } else if has("endpointPosition") || has("multiChildType") {
            Some(Self::PhysBone)
        } else if has("raycastDirection") && has("behaviorOnMiss") {
            Some(Self::Raycast)
        } else if has("targetBones") && has("globalScaleFactor") {
            Some(Self::HeadChop)
        } else if has("Sources") && has("TargetTransform") {
            Some(Self::Constraint)
        } else {
            None
        }
    }
}

/// The `receiverType` that reports a 0–1 distance rather than a hit.
pub const RECEIVER_PROXIMITY: i64 = 2;

/// A contact sender or receiver's settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Contact {
    pub collision_tags: Vec<String>,
    /// What a receiver does with a hit; `None` on a sender.
    pub receiver: Option<ContactReceiver>,
}

/// The receiver half of a [`Contact`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContactReceiver {
    /// 0 Constant, 1 OnEnter, 2 Proximity ([`RECEIVER_PROXIMITY`]).
    pub receiver_type: i64,
    /// The animator parameter it sets; empty if none.
    pub parameter: String,
    /// "Write to Shaders", which works without a parameter.
    pub writes_to_materials: bool,
}

impl Contact {
    /// Read a contact's `MonoBehaviour` body; `None` for any other component.
    pub fn of(body: &Yaml) -> Option<Self> {
        let tags = body["collisionTags"].as_vec()?;
        let receiver = field_i64(body, "receiverType").map(|receiver_type| ContactReceiver {
            receiver_type,
            parameter: field_text(body, "parameter").unwrap_or_default(),
            writes_to_materials: field_bool(body, "writeToMaterials").unwrap_or(false),
        });
        Some(Contact {
            collision_tags: tags
                .iter()
                .filter_map(scalar_text)
                .filter(|t| !t.is_empty())
                .collect(),
            receiver,
        })
    }
}

/// `true` for a `DynamicBone` component (the third-party asset PhysBones replaced).
pub fn is_dynamic_bone(body: &Yaml) -> bool {
    ["m_Damping", "m_Elasticity", "m_Stiffness", "m_Inert"]
        .iter()
        .all(|key| !body[*key].is_badvalue())
}

/// `true` for Unity's built-in constraint classes. Ids from
/// <https://docs.unity3d.com/Manual/ClassIDReference.html>.
pub fn is_unity_constraint(class_id: u32) -> bool {
    matches!(
        class_id,
        895512359 // AimConstraint
        | 1183024399 // LookAtConstraint
        | 1773428102 // ParentConstraint
        | 1818360608 // PositionConstraint
        | 1818360609 // RotationConstraint
        | 1818360610 // ScaleConstraint
    )
}

/// How many prefab/model instances a file nests. Their content lives in *other* assets: this file
/// only has the overrides plus `stripped` placeholders for the objects it references.
pub fn nested_instance_count(file: &UnityFile) -> usize {
    file.documents
        .iter()
        .filter(|d| d.class_id == 1001)
        // Prefabs saved before Unity 2018.3 describe *themselves* with a class-1001 document whose
        // source is null (and call the field `m_ParentPrefab`).
        .filter(|d| {
            ["m_SourcePrefab", "m_ParentPrefab"]
                .iter()
                .any(|key| AssetRef::parse(&d.body[*key]).is_set())
        })
        .count()
}

/// Where a PhysBone's root transform is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhysBoneRoot {
    /// A transform defined in this file.
    Local(i64),
    /// Inside a nested prefab/model instance: valid in Unity, but its bones aren't in this file.
    Nested,
    /// Nothing in this file matches the reference.
    Missing,
}

/// What a PhysBone moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PhysBoneReach {
    /// Transforms moved: descendants of the root (itself the immovable anchor), plus an endpoint
    /// per chain tip when `endpointPosition` is set.
    pub affected: u64,
    /// Transforms in the chain, the root included and endpoints not.
    pub transforms: u64,
    /// `true` if nothing can move although there are child bones: the root of several childless bones
    /// is held still ("Multi Child Type: Ignore") and, without an endpoint, so is each of them.
    /// <https://creators.vrchat.com/common-components/physbones/#transforms>
    pub immobile: bool,
    /// `true` if part of the chain continues inside a nested instance, so `affected` is too low.
    pub partial: bool,
}

/// The transform hierarchy of one prefab/scene file. `stripped` transforms carry no
/// `m_GameObject`/`m_Children`, so they are tracked separately instead of posing as childless ones.
pub struct Hierarchy {
    /// Transform fileID → its child transform fileIDs.
    children: HashMap<i64, Vec<i64>>,
    transform_of_gameobject: HashMap<i64, i64>,
    gameobject_of_transform: HashMap<i64, i64>,
    /// Placeholders for the GameObjects and transforms of nested instances.
    stripped: HashSet<i64>,
}

impl Hierarchy {
    pub fn of(file: &UnityFile) -> Self {
        let mut out = Hierarchy {
            children: HashMap::new(),
            transform_of_gameobject: HashMap::new(),
            gameobject_of_transform: HashMap::new(),
            stripped: HashSet::new(),
        };
        for doc in &file.documents {
            // GameObject (1), Transform (4), RectTransform (224).
            if !matches!(doc.class_id, 1 | 4 | 224) {
                continue;
            }
            if doc.stripped {
                out.stripped.insert(doc.file_id);
                continue;
            }
            if doc.class_id == 1 {
                continue;
            }
            if let Some(go) = field_i64(&doc.body["m_GameObject"], "fileID") {
                out.transform_of_gameobject.insert(go, doc.file_id);
                out.gameobject_of_transform.insert(doc.file_id, go);
            }
            out.children
                .insert(doc.file_id, file_ids(&doc.body["m_Children"]));
        }
        out
    }

    /// Find a PhysBone's root: `rootTransform` when set, else its own GameObject's transform.
    pub fn physbone_root(&self, body: &Yaml) -> PhysBoneRoot {
        let explicit = field_i64(&body["rootTransform"], "fileID").filter(|&id| id != 0);
        let own_go = field_i64(&body["m_GameObject"], "fileID").unwrap_or(0);
        let root = explicit.or_else(|| self.transform_of_gameobject.get(&own_go).copied());
        match root {
            Some(id) if self.children.contains_key(&id) => PhysBoneRoot::Local(id),
            _ if self.stripped.contains(&explicit.unwrap_or(own_go)) => PhysBoneRoot::Nested,
            _ => PhysBoneRoot::Missing,
        }
    }

    /// Measure the chain a PhysBone moves under `root`, honouring `ignoreTransforms`.
    pub fn physbone_reach(&self, root: i64, body: &Yaml) -> PhysBoneReach {
        let ignored: HashSet<i64> = file_ids(&body["ignoreTransforms"]).into_iter().collect();
        let (mut nodes, mut leaves, mut partial) = (0u64, 0u64, false);
        // `seen` also ends the walk on a corrupt file whose `m_Children` form a cycle.
        let mut seen = HashSet::from([root]);
        let mut stack = vec![root];
        let mut branches = 0;
        while let Some(id) = stack.pop() {
            nodes += 1;
            let mut is_tip = true;
            for &child in self.children.get(&id).into_iter().flatten() {
                if ignored.contains(&child) {
                    continue;
                }
                if self.stripped.contains(&child) {
                    partial = true;
                    is_tip = false;
                } else if self.children.contains_key(&child) && seen.insert(child) {
                    stack.push(child);
                    is_tip = false;
                    branches += u64::from(id == root);
                }
            }
            leaves += u64::from(is_tip);
        }
        let mut affected = nodes - 1;
        let endpoint = has_endpoint(body);
        if endpoint {
            affected += leaves;
        }
        let ignores_root = field_i64(body, "multiChildType") == Some(0);
        PhysBoneReach {
            affected,
            transforms: nodes,
            immobile: ignores_root
                && !endpoint
                && !partial
                && branches > 1
                && nodes == branches + 1,
            partial,
        }
    }
}

/// The non-null `fileID`s of a list of references.
fn file_ids(list: &Yaml) -> Vec<i64> {
    list.as_vec()
        .into_iter()
        .flatten()
        .filter_map(|r| field_i64(r, "fileID"))
        .filter(|&id| id != 0)
        .collect()
}

/// `true` if a PhysBone's `endpointPosition` is non-zero (so VRChat appends an endpoint bone).
fn has_endpoint(body: &Yaml) -> bool {
    let ep = &body["endpointPosition"];
    ["x", "y", "z"]
        .iter()
        .any(|axis| field_f64(ep, axis).is_some_and(|v| v != 0.0))
}

/// VRChat's two PhysBone cost metrics, summed over a file's PhysBones.
#[derive(Debug, Clone, Copy, Default)]
pub struct PhysBoneDynamics {
    pub affected_transforms: u64,
    /// Σ over PhysBones of `affected transforms × assigned colliders`.
    pub collision_checks: u64,
    /// PhysBones whose bones are wholly or partly outside this file, making both totals a lower
    /// bound.
    pub unresolved: usize,
}

/// Measure a file's PhysBones. An **estimate** following VRChat's documented model; it does not
/// reproduce every `multiChildType` nuance.
pub fn resolve_physbone_dynamics(file: &UnityFile) -> PhysBoneDynamics {
    let hierarchy = Hierarchy::of(file);
    let mut out = PhysBoneDynamics::default();
    for doc in file.monobehaviours() {
        if VrcComponent::of(&doc.body) != Some(VrcComponent::PhysBone) {
            continue;
        }
        let PhysBoneRoot::Local(root) = hierarchy.physbone_root(&doc.body) else {
            out.unresolved += 1;
            continue;
        };
        let reach = hierarchy.physbone_reach(root, &doc.body);
        out.unresolved += usize::from(reach.partial);
        out.affected_transforms += reach.affected;
        let colliders = doc.body["colliders"].as_vec().map_or(0, |list| {
            list.iter().filter(|c| AssetRef::parse(c).is_set()).count() as u64
        });
        out.collision_checks += reach.affected * colliders;
    }
    out
}

/// A file's constraint tally and the depth of its deepest constraint chain.
#[derive(Debug, Clone, Copy)]
pub struct Constraints {
    /// Unity built-ins + VRChat constraints.
    pub count: u64,
    /// Longest chain of constraints that drive one another; `None` if a source couldn't be
    /// resolved, so the chain can't be trusted.
    pub depth: Option<u64>,
}

/// The `SourceTransform` fileIDs of a constraint's declared sources (0 = an unfilled slot).
///
/// Unity's constraints serialize `m_Sources` as a list. VRChat's `Sources` is a *map* of 16 inline
/// slots, `source0`…`source15`, of which the first `totalLength` are in use; sources past the
/// 16th go to the `overflowList` list.
fn source_transforms(body: &Yaml) -> Vec<i64> {
    let unity = body["m_Sources"].as_vec().into_iter().flatten();
    let mut out: Vec<i64> = unity
        .filter_map(|s| field_i64(&s["sourceTransform"], "fileID"))
        .collect();

    let vrc = &body["Sources"];
    let total = field_i64(vrc, "totalLength").unwrap_or(16);
    out.extend((0..total.clamp(0, 16)).filter_map(|i| {
        field_i64(
            &vrc[format!("source{i}").as_str()]["SourceTransform"],
            "fileID",
        )
    }));
    let overflow = vrc["overflowList"].as_vec().into_iter().flatten();
    out.extend(overflow.filter_map(|s| field_i64(&s["SourceTransform"], "fileID")));
    out
}

/// Tally constraints and find the deepest constraint→source chain: the longest path where the
/// GameObject a constraint reads from is itself moved by a constraint. Conservative: any source
/// that is unfilled or outside this file leaves the depth unknown.
pub fn resolve_constraints(file: &UnityFile) -> Constraints {
    let hierarchy = Hierarchy::of(file);
    let mut sources: HashMap<i64, Vec<i64>> = HashMap::new();
    // GameObject → the constraints that move it.
    let mut constraints_on_go: HashMap<i64, Vec<i64>> = HashMap::new();
    let mut unresolved = false;

    for doc in &file.documents {
        let is_constraint = is_unity_constraint(doc.class_id)
            || (doc.is_monobehaviour()
                && VrcComponent::of(&doc.body) == Some(VrcComponent::Constraint));
        if !is_constraint {
            continue;
        }
        let mut resolve = |transform: i64| {
            let go = hierarchy.gameobject_of_transform.get(&transform).copied();
            unresolved |= go.is_none();
            go
        };
        // A VRChat constraint can move a transform other than its own.
        let moved = match field_i64(&doc.body["TargetTransform"], "fileID") {
            Some(target) if target != 0 => resolve(target),
            _ => field_i64(&doc.body["m_GameObject"], "fileID"),
        };
        if let Some(go) = moved {
            constraints_on_go.entry(go).or_default().push(doc.file_id);
        }
        let read_from = source_transforms(&doc.body)
            .into_iter()
            .filter_map(resolve)
            .collect();
        sources.insert(doc.file_id, read_from);
    }

    let depth = (!unresolved).then(|| longest_chain(&sources, &constraints_on_go));
    Constraints {
        count: sources.len() as u64,
        depth,
    }
}

/// Length, in constraints, of the longest chain of constraints reading from one another. A standalone
/// constraint has length 1; constraints that read from each other in a circle all count, once each.
///
/// Tarjan's algorithm, on an explicit stack since a file can chain any number of constraints: it
/// completes each circle (or single constraint) after everything that one reads from.
fn longest_chain(
    sources: &HashMap<i64, Vec<i64>>,
    constraints_on_go: &HashMap<i64, Vec<i64>>,
) -> u64 {
    struct Visit {
        id: i64,
        feeders: Vec<i64>,
        /// Discovery order, and the earliest-discovered open constraint reachable from here.
        order: usize,
        low: usize,
        /// Longest chain among the finished constraints reachable from here.
        longest: u64,
    }
    let visit = |id: i64, order: usize| Visit {
        id,
        feeders: sources[&id]
            .iter()
            .filter_map(|go| constraints_on_go.get(go))
            .flatten()
            .copied()
            .collect(),
        order,
        low: order,
        longest: 0,
    };

    let mut order_of: HashMap<i64, usize> = HashMap::new();
    let mut finished: HashMap<i64, u64> = HashMap::new();
    let mut open: Vec<i64> = Vec::new();
    let mut best = 0;
    for &start in sources.keys() {
        if order_of.contains_key(&start) {
            continue;
        }
        order_of.insert(start, order_of.len());
        open.push(start);
        let mut path = vec![visit(start, order_of[&start])];
        while let Some(top) = path.last_mut() {
            if let Some(feeder) = top.feeders.pop() {
                if let Some(&length) = finished.get(&feeder) {
                    top.longest = top.longest.max(length);
                } else if let Some(&order) = order_of.get(&feeder) {
                    top.low = top.low.min(order);
                } else {
                    let order = order_of.len();
                    order_of.insert(feeder, order);
                    open.push(feeder);
                    path.push(visit(feeder, order));
                }
                continue;
            }
            let (id, order, low, mut longest) = (top.id, top.order, top.low, top.longest);
            path.pop();
            if low == order {
                // Everything opened since `id` reads, directly or not, from `id` and back.
                let from = open.iter().rposition(|&o| o == id).unwrap_or(0);
                let circle = open.split_off(from);
                longest += circle.len() as u64;
                best = best.max(longest);
                finished.extend(circle.into_iter().map(|c| (c, longest)));
            }
            if let Some(parent) = path.last_mut() {
                parent.low = parent.low.min(low);
                parent.longest = parent.longest.max(longest);
            }
        }
    }
    best
}

/// One of the hard caps VRChat enforces on mobile avatars.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapExceeded {
    pub what: &'static str,
    pub value: u64,
    pub cap: u64,
}

/// The mobile (Android/iOS) hard caps this file exceeds. Past any one of them VRChat removes *all*
/// PhysBones, contacts, and constraints from the avatar, even with "Show Avatar". Numbers:
/// <https://creators.vrchat.com/avatars/avatar-performance-ranking-system/#mobile-avatar-component-limits>.
pub fn mobile_caps_exceeded(file: &UnityFile) -> Vec<CapExceeded> {
    let count = |kind| {
        file.monobehaviours()
            .filter(|d| VrcComponent::of(&d.body) == Some(kind))
            .count() as u64
    };
    let bones = resolve_physbone_dynamics(file);
    let constraints = resolve_constraints(file);
    [
        ("PhysBone components", count(VrcComponent::PhysBone), 8),
        (
            "PhysBone affected transforms",
            bones.affected_transforms,
            64,
        ),
        (
            "PhysBone colliders",
            count(VrcComponent::PhysBoneCollider),
            16,
        ),
        ("PhysBone collision checks", bones.collision_checks, 64),
        ("contacts", count(VrcComponent::Contact), 16),
        ("constraints", constraints.count, 150),
        ("constraint depth", constraints.depth.unwrap_or(0), 50),
    ]
    .into_iter()
    .filter(|&(_, value, cap)| value > cap)
    .map(|(what, value, cap)| CapExceeded { what, value, cap })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each constraint sits on the GameObject of the same number and reads from the listed ones.
    fn chain(reads: &[(i64, &[i64])]) -> u64 {
        let sources = reads
            .iter()
            .map(|&(id, from)| (id, from.to_vec()))
            .collect();
        let on_go = reads.iter().map(|&(id, _)| (id, vec![id])).collect();
        longest_chain(&sources, &on_go)
    }

    #[test]
    fn chains_through_a_circle_have_one_length() {
        assert_eq!(chain(&[]), 0);
        assert_eq!(chain(&[(1, &[1])]), 1, "reading from itself is no chain");
        assert_eq!(chain(&[(1, &[2]), (2, &[3, 4]), (3, &[]), (4, &[3])]), 4);
        // 1 and 2 read from each other, 3 from 1, 4 from 3. Hash order varies between maps.
        for _ in 0..50 {
            assert_eq!(chain(&[(1, &[2]), (2, &[1]), (3, &[1]), (4, &[3])]), 4);
        }
    }

    #[test]
    fn a_very_long_chain_does_not_overflow_the_stack() {
        let sources = (0..200_000).map(|i| (i, vec![i + 1])).collect();
        let on_go = (0..200_000).map(|i| (i, vec![i])).collect();
        assert_eq!(longest_chain(&sources, &on_go), 200_000);
    }

    fn parse(text: &str) -> UnityFile {
        UnityFile::parse(text).unwrap()
    }

    #[test]
    fn vrc_constraint_sources_are_a_map() {
        // The shape the SDK serializes: unused slots are present but past `totalLength`.
        let constraint = |id: i64, go: i64, source: i64, extra: &str| {
            format!(
                "--- !u!4 &{go}0\nTransform:\n  m_GameObject: {{fileID: {go}}}\n\
                 --- !u!114 &{id}\nMonoBehaviour:\n  m_GameObject: {{fileID: {go}}}\n  \
                 TargetTransform: {{fileID: 0}}\n  Sources:\n    source0:\n      \
                 SourceTransform: {{fileID: {source}}}\n      Weight: 1\n    source1:\n      \
                 SourceTransform: {{fileID: 0}}\n      Weight: 1\n    totalLength: 1\n    \
                 overflowList: {extra}\n"
            )
        };
        let base = constraint(1, 101, 1020, "[]")
            + &constraint(2, 102, 1030, "[]")
            + &constraint(3, 103, 1040, "[]")
            + "--- !u!4 &1040\nTransform:\n  m_GameObject: {fileID: 104}\n";
        let c = resolve_constraints(&parse(&base));
        assert_eq!((c.count, c.depth), (3, Some(3)));

        // Overflow sources count too: this one closes the chain through a fourth constraint.
        let overflow = base
            + &constraint(
                5,
                105,
                1040,
                "\n    - SourceTransform: {fileID: 1010}\n      Weight: 1",
            );
        assert_eq!(resolve_constraints(&parse(&overflow)).depth, Some(4));
    }

    #[test]
    fn vrc_constraint_target_is_what_it_moves() {
        // Constraint 1 (on GO 101) moves GO 102, which constraint 2 reads from.
        let file = parse(
            "--- !u!4 &1010\nTransform:\n  m_GameObject: {fileID: 101}\n\
             --- !u!4 &1020\nTransform:\n  m_GameObject: {fileID: 102}\n\
             --- !u!4 &1030\nTransform:\n  m_GameObject: {fileID: 103}\n\
             --- !u!114 &1\nMonoBehaviour:\n  m_GameObject: {fileID: 101}\n  \
             TargetTransform: {fileID: 1020}\n  Sources: {totalLength: 0}\n\
             --- !u!114 &2\nMonoBehaviour:\n  m_GameObject: {fileID: 103}\n  \
             TargetTransform: {fileID: 0}\n  Sources:\n    source0:\n      \
             SourceTransform: {fileID: 1020}\n    totalLength: 1\n",
        );
        assert_eq!(resolve_constraints(&file).depth, Some(2));
    }

    #[test]
    fn unity_constraint_ids_match_the_class_id_reference() {
        for id in [
            1818360608, 1818360609, 1818360610, 895512359, 1773428102, 1183024399,
        ] {
            assert!(is_unity_constraint(id));
        }
        // 320 is PlayableDirector; 321-325 are unused.
        assert!((320..=325).all(|id| !is_unity_constraint(id)));
    }

    #[test]
    fn recognizes_raycasts_and_local_only_contacts() {
        let kind = |fields: &str| {
            let file = parse(&format!("--- !u!114 &1\nMonoBehaviour:\n{fields}"));
            VrcComponent::of(&file.documents[0].body)
        };
        // Field names as `VRCRaycast` serializes them.
        assert_eq!(
            kind(
                "  rootTransform: {fileID: 0}\n  raycastDirection: {x: 0, y: 0, z: 1}\n  \
                 collisionMode: 0\n  resultTransform: {fileID: 0}\n  behaviorOnMiss: 0\n"
            ),
            Some(VrcComponent::Raycast)
        );
        let contact = "  collisionTags: []\n";
        let receiver = "  collisionTags: []\n  receiverType: 0\n  localOnly: ";
        assert_eq!(kind(contact), Some(VrcComponent::Contact));
        assert_eq!(kind(&format!("{receiver}0\n")), Some(VrcComponent::Contact));
        assert_eq!(
            kind(&format!("{receiver}1\n")),
            Some(VrcComponent::LocalOnlyContact)
        );
        // Senders have the option too, and an older SDK's don't serialize it.
        assert_eq!(
            kind(&format!("{contact}  localOnly: 1\n")),
            Some(VrcComponent::LocalOnlyContact)
        );
        assert_eq!(kind("  m_Name: x\n"), None);
    }

    #[test]
    fn stripped_transforms_are_nested_not_childless() {
        let bone = |root: i64, go: i64| {
            format!(
                "--- !u!114 &9\nMonoBehaviour:\n  m_GameObject: {{fileID: {go}}}\n  \
                 rootTransform: {{fileID: {root}}}\n  multiChildType: 0\n"
            )
        };
        let hierarchy = "--- !u!1 &1 stripped\nGameObject:\n  m_PrefabInstance: {fileID: 5}\n\
             --- !u!4 &2 stripped\nTransform:\n  m_PrefabInstance: {fileID: 5}\n\
             --- !u!4 &3\nTransform:\n  m_GameObject: {fileID: 4}\n  m_Children:\n  - {fileID: 2}\n";
        let root_of = |root, go| {
            let file = parse(&(hierarchy.to_string() + &bone(root, go)));
            let body = &file.documents.last().unwrap().body;
            Hierarchy::of(&file).physbone_root(body)
        };
        assert_eq!(root_of(2, 1), PhysBoneRoot::Nested, "explicit root");
        assert_eq!(root_of(0, 1), PhysBoneRoot::Nested, "own GameObject");
        assert_eq!(root_of(77, 1), PhysBoneRoot::Missing);
        assert_eq!(root_of(0, 4), PhysBoneRoot::Local(3));

        // A local root whose chain continues inside the nested instance.
        let file = parse(&(hierarchy.to_string() + &bone(3, 4)));
        let reach = Hierarchy::of(&file).physbone_reach(3, &file.documents[3].body);
        assert!(reach.partial);
        assert_eq!(resolve_physbone_dynamics(&file).unresolved, 1);
    }

    #[test]
    fn cyclic_children_terminate() {
        let file = parse(
            "--- !u!4 &1\nTransform:\n  m_Children:\n  - {fileID: 2}\n\
             --- !u!4 &2\nTransform:\n  m_Children:\n  - {fileID: 1}\n",
        );
        let reach = Hierarchy::of(&file).physbone_reach(1, &Yaml::Null);
        assert_eq!(reach.affected, 1);
    }

    #[test]
    fn nested_instances_exclude_the_legacy_self_description() {
        let file = parse(
            "--- !u!1001 &1\nPrefabInstance:\n  m_SourcePrefab: {fileID: 100100000, guid: abcdef0123456789abcdef0123456789, type: 3}\n\
             --- !u!1001 &100100000\nPrefab:\n  m_ParentPrefab: {fileID: 0}\n  m_IsPrefabParent: 1\n",
        );
        assert_eq!(nested_instance_count(&file), 1);
    }

    #[test]
    fn mobile_caps_are_inclusive() {
        let contacts = |n: usize| {
            let text: String = (0..n)
                .map(|i| {
                    format!(
                        "--- !u!114 &{}\nMonoBehaviour:\n  collisionTags: []\n",
                        i + 1
                    )
                })
                .collect();
            mobile_caps_exceeded(&parse(&text))
        };
        assert!(contacts(16).is_empty());
        let over = contacts(17);
        assert_eq!(over.len(), 1);
        assert_eq!((over[0].value, over[0].cap), (17, 16));
    }
}

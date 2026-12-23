//! Rules about the components on one avatar: its contacts (`VRC055`–`VRC059`), VRChat's hard limits
//! (`VRC054`), and components VRChat drops (`VRC065`, `VRC066`).
//!
//! Contacts are only judged on an avatar. In a world, Udon scripts can give a contact its tags at
//! runtime, and a receiver raises events instead of setting a parameter.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use avatar_unity_asset::AnimatorController;
use avatar_unity_yaml::{UnityDocument, UnityFile, field_i64};
use avatar_vrc_descriptor::AvatarDescriptor;
use avatar_vrc_descriptor::dynamics::{
    Contact, ContactReceiver, Hierarchy, PhysBoneRoot, RECEIVER_PROXIMITY, VrcComponent,
    is_dynamic_bone,
};

use crate::{Diagnostic, Severity};

/// Contacts on one avatar, "Local Only" ones included. Past this it can't be uploaded.
/// <https://creators.vrchat.com/common-components/contacts/#filtering-1>
const MAX_CONTACTS: usize = 256;
/// Tags on one contact. <https://creators.vrchat.com/common-components/contacts/#filtering>
const MAX_COLLISION_TAGS: usize = 16;
/// `VRCRaycast`s on one avatar.
/// <https://creators.vrchat.com/avatars/avatar-components/raycast/#performance>
const MAX_RAYCASTS: usize = 80;
/// `VRCHeadChop`s on one avatar.
/// <https://creators.vrchat.com/avatars/avatar-components/vrc-headchop/>
const MAX_HEAD_CHOPS: usize = 16;
/// Transforms one PhysBone can affect, its root included.
/// <https://creators.vrchat.com/common-components/physbones/#per-component-limitations>
const MAX_PHYSBONE_TRANSFORMS: u64 = 256;

/// The animator parameters an avatar's controllers declare, and how sure we are of the list.
pub(crate) struct AvatarAnimators<'a> {
    /// Name → declared raw type(s), across the avatar's custom playable layers.
    types: BTreeMap<&'a str, Vec<i64>>,
    /// Every custom playable layer's controller was read, and there is at least one.
    complete: bool,
}

impl<'a> AvatarAnimators<'a> {
    pub(crate) fn of(
        desc: &AvatarDescriptor,
        controllers_by_guid: &BTreeMap<&str, &'a AnimatorController>,
    ) -> Self {
        let mut types: BTreeMap<&str, Vec<i64>> = BTreeMap::new();
        let (mut read, mut unread) = (0, 0);
        for layer in desc.animation_layers() {
            if layer.is_default || !layer.controller.is_set() {
                continue;
            }
            let guid = layer.controller.guid.as_deref();
            let Some(controller) = guid.and_then(|g| controllers_by_guid.get(g)) else {
                unread += 1;
                continue;
            };
            read += 1;
            for p in &controller.parameters {
                types.entry(&p.name).or_default().push(p.raw_type);
            }
        }
        AvatarAnimators {
            types,
            complete: read > 0 && unread == 0,
        }
    }
}

/// The name of the GameObject each component sits on, for messages.
struct Names<'a>(HashMap<i64, &'a UnityDocument>);

impl<'a> Names<'a> {
    fn of(avatar: &'a UnityFile) -> Self {
        let objects = avatar.documents.iter().filter(|d| d.class_id == 1);
        Names(objects.map(|d| (d.file_id, d)).collect())
    }

    fn owner(&self, component: &UnityDocument) -> String {
        field_i64(&component.body["m_GameObject"], "fileID")
            .and_then(|id| self.0.get(&id)?.name_text())
            .unwrap_or_else(|| "<unnamed>".to_string())
    }
}

/// `'A', 'B', 'C' and 4 more`.
fn list(items: &[String]) -> String {
    const SHOWN: usize = 5;
    let shown: Vec<String> = items.iter().take(SHOWN).map(|i| format!("'{i}'")).collect();
    match items.len().saturating_sub(SHOWN) {
        0 => shown.join(", "),
        more => format!("{} and {more} more", shown.join(", ")),
    }
}

/// VRC055–VRC059. `declared` holds every parameter name an animator controller or Expression
/// Parameters asset anywhere in the project declares, since build-time tools merge such assets in.
pub(crate) fn check_contacts(
    file: &str,
    avatar: &UnityFile,
    animators: &AvatarAnimators,
    declared: &BTreeSet<&str>,
    out: &mut Vec<Diagnostic>,
) {
    let names = Names::of(avatar);
    let mut warn = |code, message: String, hint: &str| {
        out.push(Diagnostic {
            severity: Severity::Warn,
            code,
            message,
            file: Some(file.to_string()),
            hint: Some(hint.into()),
        });
    };

    let mut untagged = Vec::new();
    let mut idle = Vec::new();
    let mut not_float = BTreeSet::new();
    let mut undeclared = BTreeSet::new();
    for doc in avatar.monobehaviours() {
        let Some(contact) = Contact::of(&doc.body) else {
            continue;
        };
        let tags = contact.collision_tags.len();
        if tags == 0 {
            untagged.push(names.owner(doc));
        } else if tags > MAX_COLLISION_TAGS {
            warn(
                "VRC056",
                format!(
                    "The contact on '{}' has {tags} collision tags; VRChat only uses the first {MAX_COLLISION_TAGS}",
                    names.owner(doc)
                ),
                "Remove tags, or split them over two contacts.",
            );
        }
        let Some(ContactReceiver {
            receiver_type,
            parameter,
            writes_to_materials,
        }) = contact.receiver
        else {
            continue;
        };
        if parameter.is_empty() {
            if !writes_to_materials {
                idle.push(names.owner(doc));
            }
            continue;
        }
        match animators.types.get(parameter.as_str()) {
            Some(types) => {
                const FLOAT: i64 = 1;
                if receiver_type == RECEIVER_PROXIMITY && !types.contains(&FLOAT) {
                    not_float.insert(parameter);
                }
            }
            None => {
                // "Advanced Parameters" adds more, named after this one: `{parameter}_SenderType`.
                let prefix = format!("{parameter}_");
                let known = declared.contains(parameter.as_str())
                    || declared
                        .range(prefix.as_str()..)
                        .next()
                        .is_some_and(|name| name.starts_with(&prefix));
                if animators.complete && !known && !writes_to_materials {
                    undeclared.insert(parameter);
                }
            }
        }
    }

    if !untagged.is_empty() {
        warn(
            "VRC055",
            format!(
                "{} contact(s) have no collision tags, so they never touch anything (on {})",
                untagged.len(),
                list(&untagged)
            ),
            "A sender and a receiver only react to each other if they share a tag; add one, or remove the contact.",
        );
    }
    if !idle.is_empty() {
        warn(
            "VRC057",
            format!(
                "{} contact receiver(s) have no parameter, so a hit does nothing (on {})",
                idle.len(),
                list(&idle)
            ),
            "Name the animator parameter the receiver should set, or remove it.",
        );
    }
    if !not_float.is_empty() {
        let not_float: Vec<String> = not_float.into_iter().collect();
        warn(
            "VRC058",
            format!(
                "Proximity contact receiver(s) set a parameter that is not a Float in the avatar's animator controllers: {}",
                list(&not_float)
            ),
            "Proximity is a distance from 0.0 to 1.0. Make the animator parameter a Float, or use a Constant or OnEnter receiver.",
        );
    }
    if !undeclared.is_empty() {
        let undeclared: Vec<String> = undeclared.into_iter().collect();
        warn(
            "VRC059",
            format!(
                "Contact receiver(s) set a parameter that no animator controller or Expression Parameters asset in the project declares: {}",
                list(&undeclared)
            ),
            "Add it to the controller that should react (names are case-sensitive), or ignore this if a build-time tool adds it.",
        );
    }
}

/// VRC054: more of a component than VRChat accepts on any platform.
pub(crate) fn check_hard_limits(file: &str, avatar: &UnityFile, out: &mut Vec<Diagnostic>) {
    let (mut contacts, mut raycasts, mut head_chops) = (0, 0, 0);
    let mut long_chains = Vec::new();
    let hierarchy = Hierarchy::of(avatar);
    let names = Names::of(avatar);
    for doc in avatar.monobehaviours() {
        match VrcComponent::of(&doc.body) {
            Some(VrcComponent::Contact | VrcComponent::LocalOnlyContact) => contacts += 1,
            Some(VrcComponent::Raycast) => raycasts += 1,
            Some(VrcComponent::HeadChop) => head_chops += 1,
            Some(VrcComponent::PhysBone) => {
                if let PhysBoneRoot::Local(root) = hierarchy.physbone_root(&doc.body) {
                    let transforms = hierarchy.physbone_reach(root, &doc.body).transforms;
                    if transforms > MAX_PHYSBONE_TRANSFORMS {
                        long_chains.push((names.owner(doc), transforms));
                    }
                }
            }
            _ => {}
        }
    }
    let mut error = |message: String, hint: &str| {
        out.push(Diagnostic {
            severity: Severity::Error,
            code: "VRC054",
            message,
            file: Some(file.to_string()),
            hint: Some(hint.into()),
        });
    };
    for (what, count, limit) in [
        ("contacts", contacts, MAX_CONTACTS),
        ("VRCRaycast components", raycasts, MAX_RAYCASTS),
        ("VRCHeadChop components", head_chops, MAX_HEAD_CHOPS),
    ] {
        if count > limit {
            error(
                format!("{count} {what} on the avatar, over VRChat's hard limit of {limit}"),
                "Remove some; the limit applies on every platform, whatever the performance rank.",
            );
        }
    }
    for (name, transforms) in long_chains {
        error(
            format!(
                "The PhysBone on '{name}' covers {transforms} transforms, over the {MAX_PHYSBONE_TRANSFORMS} one component can affect"
            ),
            "Split the chain over several PhysBones, merge bones, or exclude some with Ignore Transforms.",
        );
    }
}

/// VRC065: DynamicBone, which PhysBones replaced.
/// <https://creators.vrchat.com/avatars/whitelisted-avatar-components/#dynamicbone>
pub(crate) fn check_dynamic_bones(file: &str, avatar: &UnityFile, out: &mut Vec<Diagnostic>) {
    let bones = avatar.monobehaviours();
    let count = bones.filter(|d| is_dynamic_bone(&d.body)).count();
    if count > 0 {
        out.push(Diagnostic {
            severity: Severity::Warn,
            code: "VRC065",
            message: format!(
                "{count} DynamicBone component(s); VRChat has deprecated DynamicBone, and the SDK's builder asks for PhysBones instead"
            ),
            file: Some(file.to_string()),
            hint: Some(
                "Convert them: VRChat SDK > Utilities > Convert DynamicBones to PhysBones.".into(),
            ),
        });
    }
}

/// VRC066 (advisory): components VRChat disables on Android avatars. Unity constraints are VRC064.
/// <https://creators.vrchat.com/platforms/android/quest-content-limitations/#components>
pub(crate) fn check_mobile_components(file: &str, avatar: &UnityFile, out: &mut Vec<Diagnostic>) {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for doc in avatar.documents.iter().filter(|d| !d.stripped) {
        let what = match doc.class_id {
            20 => "camera",
            54 => "rigidbody",
            64 | 65 | 135 | 136 => "collider",
            82 => "audio source",
            108 => "light",
            59 | 138 | 144 | 145 | 153 => "joint",
            183 => "cloth",
            _ => continue,
        };
        *counts.entry(what).or_default() += 1;
    }
    if counts.is_empty() {
        return;
    }
    let found: Vec<String> = counts
        .iter()
        .map(|(what, n)| format!("{n} {what}"))
        .collect();
    out.push(Diagnostic {
        severity: Severity::Info,
        code: "VRC066",
        message: format!(
            "Components VRChat disables on Android/Quest avatars: {}",
            found.join(", ")
        ),
        file: Some(file.to_string()),
        hint: Some("Fine for a PC-only avatar; on mobile, nothing should depend on them.".into()),
    });
}

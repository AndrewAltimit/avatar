//! Typed reading of Unity asset graphs over `avatar-unity-yaml`. This covers the
//! **AnimatorController** (`.controller`) — the structure VRChat avatars drive through their
//! playable layers (FX, Gesture, Action, …) — and the **AnimationClip** (`.anim`) those
//! controllers play.
//!
//! A `.controller` file is a multi-document Unity YAML stream: one `AnimatorController` object
//! (class 91) plus the state machines (1107), states (1102), transitions (1101 / 1109) and blend
//! trees (206) it owns, linked by local `fileID`s. For the lint rules we care about — which
//! parameters are referenced, write-defaults consistency, missing default states — we don't need
//! to rebuild the full graph; we aggregate the relevant fields across the file's documents by
//! their Unity class id. This is robust to SDK version drift, since the field names are stable
//! Unity serialization, not VRChat specifics.
//!
//! A `.anim` file is a single class-74 document; [`AnimationClip`] reads its curve *bindings*
//! (what each curve animates — path, attribute, target class), not the keyframe data, which is
//! all the clip-content lint rules need.
//!
//! Reference: <https://docs.unity3d.com/Manual/class-AnimatorController.html>.

use avatar_unity_yaml::{UnityFile, Yaml, field_bool, field_f64, field_i64, field_text};
use serde::Serialize;

// Unity class ids that appear in a `.controller` file.
const ANIMATOR_CONTROLLER: u32 = 91;
const ANIMATOR_STATE: u32 = 1102;
const ANIMATOR_STATE_TRANSITION: u32 = 1101;
const ANIMATOR_TRANSITION: u32 = 1109;
const ANIMATOR_STATE_MACHINE: u32 = 1107;
const BLEND_TREE: u32 = 206;
// The `.anim` document class.
const ANIMATION_CLIP: u32 = 74;
// The class humanoid muscle curves *and* animated animator parameters bind to (`Animator`).
const ANIMATOR_COMPONENT: i64 = 95;

// `m_BlendType` values on a BlendTree.
const BLEND_TYPE_1D: i64 = 0;
const BLEND_TYPE_DIRECT: i64 = 4;

/// A declared animator parameter (`m_AnimatorParameters` entry).
#[derive(Debug, Clone, Serialize)]
pub struct AnimatorParameter {
    /// The parameter's `m_Name`.
    pub name: String,
    /// Raw `m_Type`: 1 Float, 3 Int, 4 Bool, 9 Trigger.
    pub raw_type: i64,
}

impl AnimatorParameter {
    /// Human-readable name of [`Self::raw_type`] (`"Float"`/`"Int"`/`"Bool"`/`"Trigger"`,
    /// else `"Unknown"`).
    pub fn type_name(&self) -> &'static str {
        match self.raw_type {
            1 => "Float",
            3 => "Int",
            4 => "Bool",
            9 => "Trigger",
            _ => "Unknown",
        }
    }
}

/// A single transition condition (`m_Conditions` entry).
#[derive(Debug, Clone, Serialize)]
pub struct AnimatorCondition {
    /// The parameter the condition tests (`m_ConditionEvent`).
    pub parameter: String,
    /// Raw `m_ConditionMode`: 1 If, 2 IfNot, 3 Greater, 4 Less, 6 Equals, 7 NotEqual.
    pub mode: i64,
    /// Comparison value (Unity's misspelled `m_EventTreshold`).
    pub threshold: f64,
}

/// A blend tree (`BlendTree`, class 206).
#[derive(Debug, Clone, Serialize)]
pub struct BlendTreeInfo {
    /// `m_BlendType`: 0 = 1D, 1–3 = 2D variants, 4 = Direct.
    pub blend_type: i64,
    /// `m_BlendParameter` — the X-axis blend parameter.
    pub blend_parameter: String,
    /// `m_BlendParameterY` — the Y-axis blend parameter (only read by 2D blend types).
    pub blend_parameter_y: String,
    /// Per-child `m_DirectBlendParameter` (only meaningful for a Direct blend tree).
    pub direct_parameters: Vec<String>,
}

impl BlendTreeInfo {
    /// The parameter names this blend tree actually reads, given its blend type. (A 1D tree uses
    /// only X; a 2D tree uses X and Y; a Direct tree uses each child's direct parameter.)
    pub fn referenced_parameters(&self) -> Vec<&str> {
        let mut out: Vec<&str> = match self.blend_type {
            BLEND_TYPE_1D => vec![self.blend_parameter.as_str()],
            BLEND_TYPE_DIRECT => self.direct_parameters.iter().map(String::as_str).collect(),
            _ => vec![
                self.blend_parameter.as_str(),
                self.blend_parameter_y.as_str(),
            ],
        };
        out.retain(|s| !s.is_empty());
        out
    }
}

/// A state machine within the controller (`AnimatorStateMachine`, class 1107).
#[derive(Debug, Clone, Serialize)]
pub struct StateMachineInfo {
    /// Number of `m_ChildStates` entries.
    pub child_state_count: usize,
    /// `true` if `m_DefaultState` points at a real state.
    pub has_default_state: bool,
}

/// A motion reference (`m_Motion` on a state, `m_Motion` on a blend-tree child): a local fileID,
/// optionally into another asset by guid. `{fileID: 0}` (no guid) is Unity's null motion.
#[derive(Debug, Clone, Serialize)]
pub struct MotionRef {
    pub file_id: i64,
    pub guid: Option<String>,
}

impl MotionRef {
    fn parse(node: &Yaml) -> Self {
        MotionRef {
            file_id: field_i64(node, "fileID").unwrap_or(0),
            guid: node["guid"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_string),
        }
    }

    /// True if this points at anything (a local object or an external asset).
    pub fn is_set(&self) -> bool {
        self.file_id != 0 || self.guid.is_some()
    }
}

/// One `AnimatorState` (class 1102): its name and what it plays.
#[derive(Debug, Clone, Serialize)]
pub struct StateInfo {
    pub name: Option<String>,
    pub write_defaults: bool,
    /// The state's `m_Motion` — a local blend tree, an external clip (guid), or null.
    pub motion: MotionRef,
}

/// One operation of a VRChat **Avatar Parameter Driver** state behaviour.
#[derive(Debug, Clone, Serialize)]
pub struct DriverOperation {
    /// 0 Set, 1 Add, 2 Random, 3 Copy.
    pub kind: i64,
    /// The parameter written to.
    pub destination: String,
    /// The parameter a Copy reads.
    pub source: Option<String>,
}

/// The driver's Copy operation, the only one that reads a parameter.
const DRIVER_COPY: i64 = 3;

/// An AnimatorController parsed from a `.controller` file.
#[derive(Debug, Clone, Serialize)]
pub struct AnimatorController {
    /// The controller's `m_Name`, if present.
    pub name: Option<String>,
    /// Declared `m_AnimatorParameters`.
    pub parameters: Vec<AnimatorParameter>,
    /// Every condition across every transition in the file.
    pub conditions: Vec<AnimatorCondition>,
    /// Every blend tree (class 206) in the file.
    pub blend_trees: Vec<BlendTreeInfo>,
    /// Every state machine (class 1107) in the file.
    pub state_machines: Vec<StateMachineInfo>,
    /// `m_WriteDefaultValues` for every state, in document order.
    pub write_defaults: Vec<bool>,
    /// Number of `AnimatorState` (class 1102) documents.
    pub state_count: usize,
    /// Every state (class 1102) with its name and motion reference, in document order.
    pub states: Vec<StateInfo>,
    /// Every external motion guid referenced by a blend-tree child (`m_Childs[].m_Motion`).
    pub blend_tree_motion_guids: Vec<String>,
    /// Parameters states read directly: the active Speed, Motion Time, Mirror, and Cycle Offset
    /// ones.
    pub state_parameters: Vec<String>,
    /// Every operation of every Avatar Parameter Driver in the file.
    pub driver_operations: Vec<DriverOperation>,
}

impl AnimatorController {
    /// Parse the controller out of a Unity file, aggregating its owned objects. Returns `None` if
    /// the file contains no `AnimatorController` document.
    ///
    /// Note: a `.controller` file holds exactly one controller; if a file somehow contains more
    /// than one, the owned objects are attributed to the controller as a whole (not split).
    pub fn from_file(file: &UnityFile) -> Option<Self> {
        let controller = file
            .documents
            .iter()
            .find(|d| d.class_id == ANIMATOR_CONTROLLER)?;

        let parameters = controller.body["m_AnimatorParameters"]
            .as_vec()
            .map(|v| {
                v.iter()
                    .map(|p| AnimatorParameter {
                        name: field_text(p, "m_Name").unwrap_or_default(),
                        raw_type: field_i64(p, "m_Type").unwrap_or(-1),
                    })
                    .collect()
            })
            .unwrap_or_default();

        let mut conditions = Vec::new();
        let mut blend_trees = Vec::new();
        let mut state_machines = Vec::new();
        let mut write_defaults = Vec::new();
        let mut state_count = 0;
        let mut states = Vec::new();
        let mut blend_tree_motion_guids = Vec::new();
        let mut state_parameters = Vec::new();
        let mut driver_operations = Vec::new();

        for doc in &file.documents {
            match doc.class_id {
                ANIMATOR_STATE_TRANSITION | ANIMATOR_TRANSITION => {
                    collect_conditions(&doc.body, &mut conditions);
                }
                BLEND_TREE => {
                    blend_trees.push(parse_blend_tree(&doc.body));
                    if let Some(children) = doc.body["m_Childs"].as_vec() {
                        for c in children {
                            let m = MotionRef::parse(&c["m_Motion"]);
                            if let Some(g) = m.guid {
                                blend_tree_motion_guids.push(g);
                            }
                        }
                    }
                }
                ANIMATOR_STATE => {
                    state_count += 1;
                    let wd = field_bool(&doc.body, "m_WriteDefaultValues").unwrap_or(true);
                    write_defaults.push(wd);
                    state_parameters.extend(active_state_parameters(&doc.body));
                    states.push(StateInfo {
                        name: doc.name_text(),
                        write_defaults: wd,
                        motion: MotionRef::parse(&doc.body["m_Motion"]),
                    });
                }
                ANIMATOR_STATE_MACHINE => state_machines.push(parse_state_machine(&doc.body)),
                _ if doc.is_monobehaviour() => {
                    collect_driver_operations(&doc.body, &mut driver_operations);
                }
                _ => {}
            }
        }

        Some(AnimatorController {
            name: controller.name_text(),
            parameters,
            conditions,
            blend_trees,
            state_machines,
            write_defaults,
            state_count,
            states,
            blend_tree_motion_guids,
            state_parameters,
            driver_operations,
        })
    }

    /// The set of declared parameter names.
    pub fn parameter_names(&self) -> impl Iterator<Item = &str> {
        self.parameters.iter().map(|p| p.name.as_str())
    }
}

fn collect_conditions(body: &Yaml, out: &mut Vec<AnimatorCondition>) {
    let Some(list) = body["m_Conditions"].as_vec() else {
        return;
    };
    for c in list {
        let parameter = field_text(c, "m_ConditionEvent").unwrap_or_default();
        if parameter.is_empty() {
            continue;
        }
        out.push(AnimatorCondition {
            parameter,
            mode: field_i64(c, "m_ConditionMode").unwrap_or(0),
            // Unity's serialized field is the (misspelled) `m_EventTreshold`.
            threshold: field_f64(c, "m_EventTreshold").unwrap_or(0.0),
        });
    }
}

/// A state names a parameter for each of these even when it isn't ticked, so check the flag too.
fn active_state_parameters(body: &Yaml) -> impl Iterator<Item = String> {
    ["Speed", "Time", "Mirror", "CycleOffset"]
        .into_iter()
        .filter(|what| field_bool(body, &format!("m_{what}ParameterActive")).unwrap_or(false))
        .filter_map(|what| field_text(body, &format!("m_{what}Parameter")))
        .filter(|name| !name.is_empty())
}

/// Read a state behaviour's `parameters` if it is an Avatar Parameter Driver.
/// <https://creators.vrchat.com/avatars/state-behaviors/#avatar-parameter-driver>
fn collect_driver_operations(body: &Yaml, out: &mut Vec<DriverOperation>) {
    if body["localOnly"].is_badvalue() {
        return;
    }
    for p in body["parameters"].as_vec().into_iter().flatten() {
        let Some(destination) = field_text(p, "name").filter(|n| !n.is_empty()) else {
            continue;
        };
        let kind = field_i64(p, "type").unwrap_or(0);
        out.push(DriverOperation {
            kind,
            destination,
            source: field_text(p, "source").filter(|s| kind == DRIVER_COPY && !s.is_empty()),
        });
    }
}

fn parse_blend_tree(body: &Yaml) -> BlendTreeInfo {
    let direct_parameters = body["m_Childs"]
        .as_vec()
        .map(|v| {
            v.iter()
                .filter_map(|c| field_text(c, "m_DirectBlendParameter"))
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    BlendTreeInfo {
        blend_type: field_i64(body, "m_BlendType").unwrap_or(0),
        blend_parameter: field_text(body, "m_BlendParameter").unwrap_or_default(),
        blend_parameter_y: field_text(body, "m_BlendParameterY").unwrap_or_default(),
        direct_parameters,
    }
}

fn parse_state_machine(body: &Yaml) -> StateMachineInfo {
    let child_state_count = body["m_ChildStates"].as_vec().map(Vec::len).unwrap_or(0);
    let has_default_state = field_i64(&body["m_DefaultState"], "fileID").is_some_and(|id| id != 0);
    StateMachineInfo {
        child_state_count,
        has_default_state,
    }
}

/// One float-curve binding in an AnimationClip: what the curve animates, not its keyframes.
#[derive(Debug, Clone, Serialize)]
pub struct FloatCurveBinding {
    /// Hierarchy path of the animated object, relative to the animator root (empty for curves on
    /// the root itself — e.g. humanoid muscle curves).
    pub path: String,
    /// The animated property (`blendShape.Smile`, `m_IsActive`, a muscle name, …).
    pub attribute: String,
    /// The Unity class the curve binds to (137 SkinnedMeshRenderer, 1 GameObject, 95 Animator).
    pub class_id: i64,
    /// The curve's keyframes as `(time, value)` pairs, in file order (empty if the curve has no
    /// `m_Curve` entries or they are malformed). Enough for "what does this clip set X to" —
    /// tangents/weights are not read.
    pub keys: Vec<(f32, f32)>,
}

impl FloatCurveBinding {
    /// The value of the last keyframe (what a static pose clip holds), if any.
    pub fn final_value(&self) -> Option<f32> {
        self.keys.last().map(|&(_, v)| v)
    }

    /// True if this is a humanoid muscle / root-motion / IK-goal curve. Those bind to the
    /// `Animator` (class 95) — but so do curves that drive an animator *parameter* (the "animated
    /// animator parameter" technique), so the attribute name has to tell them apart.
    pub fn is_muscle(&self) -> bool {
        self.class_id == ANIMATOR_COMPONENT && is_muscle_attribute(&self.attribute)
    }
}

/// Muscles without a left/right side (Unity's `HumanTrait.MuscleName`).
const CENTER_MUSCLES: &[&str] = &[
    "Spine Front-Back",
    "Spine Left-Right",
    "Spine Twist Left-Right",
    "Chest Front-Back",
    "Chest Left-Right",
    "Chest Twist Left-Right",
    "UpperChest Front-Back",
    "UpperChest Left-Right",
    "UpperChest Twist Left-Right",
    "Neck Nod Down-Up",
    "Neck Tilt Left-Right",
    "Neck Turn Left-Right",
    "Head Nod Down-Up",
    "Head Tilt Left-Right",
    "Head Turn Left-Right",
    "Jaw Close",
    "Jaw Left-Right",
];
/// Muscles that exist once per side, as `Left …` / `Right …`.
const SIDED_MUSCLES: &[&str] = &[
    "Eye Down-Up",
    "Eye In-Out",
    "Upper Leg Front-Back",
    "Upper Leg In-Out",
    "Upper Leg Twist In-Out",
    "Lower Leg Stretch",
    "Lower Leg Twist In-Out",
    "Foot Up-Down",
    "Foot Twist In-Out",
    "Toes Up-Down",
    "Shoulder Down-Up",
    "Shoulder Front-Back",
    "Arm Down-Up",
    "Arm Front-Back",
    "Arm Twist In-Out",
    "Forearm Stretch",
    "Forearm Twist In-Out",
    "Hand Down-Up",
    "Hand In-Out",
];
const FINGERS: &[&str] = &["Thumb", "Index", "Middle", "Ring", "Little"];
const FINGER_MUSCLES: &[&str] = &["1 Stretched", "Spread", "2 Stretched", "3 Stretched"];

/// Whether an `Animator`-bound curve attribute is one Unity itself defines for humanoid motion.
fn is_muscle_attribute(attribute: &str) -> bool {
    if CENTER_MUSCLES.contains(&attribute) {
        return true;
    }
    // Vector channels: root motion and IK goals (`RootT.x`, `LeftFootQ.w`), translation DoF
    // (`ChestTDOF.y`).
    if let Some((target, axis)) = attribute.rsplit_once('.')
        && matches!(axis, "x" | "y" | "z" | "w")
        && (target.ends_with("TDOF")
            || target.strip_suffix(['T', 'Q']).is_some_and(|t| {
                matches!(
                    t,
                    "Root" | "Motion" | "LeftFoot" | "RightFoot" | "LeftHand" | "RightHand"
                )
            }))
    {
        return true;
    }
    let Some(rest) = ["Left", "Right"]
        .iter()
        .find_map(|side| attribute.strip_prefix(side))
    else {
        return false;
    };
    if let Some(muscle) = rest.strip_prefix(' ')
        && SIDED_MUSCLES.contains(&muscle)
    {
        return true;
    }
    // Fingers: `LeftHand.Index.1 Stretched` in clips, `Left Index 1 Stretched` in HumanTrait.
    let finger = rest
        .strip_prefix("Hand.")
        .and_then(|r| r.split_once('.'))
        .or_else(|| rest.strip_prefix(' ')?.split_once(' '));
    finger.is_some_and(|(f, m)| FINGERS.contains(&f) && FINGER_MUSCLES.contains(&m))
}

/// An AnimationClip (`.anim`, class 74) parsed down to its curve bindings — what the clip
/// animates, which is what the clip-content lint rules need. Keyframe values are not read.
#[derive(Debug, Clone, Serialize)]
pub struct AnimationClip {
    /// The clip's `m_Name`, if present.
    pub name: Option<String>,
    /// Every `m_FloatCurves` binding (blendshapes, GameObject toggles, material floats, muscles).
    pub float_curves: Vec<FloatCurveBinding>,
    /// Total entries across the transform-curve collections (`m_PositionCurves`,
    /// `m_RotationCurves`, `m_EulerCurves`, `m_ScaleCurves`).
    pub transform_curves: usize,
    /// Entries in `m_PPtrCurves` (object-reference curves, e.g. material swaps).
    pub pptr_curves: usize,
}

impl AnimationClip {
    /// Parse the first AnimationClip document out of a Unity file. Returns `None` if the file
    /// contains no class-74 document.
    pub fn from_file(file: &UnityFile) -> Option<Self> {
        let doc = file
            .documents
            .iter()
            .find(|d| d.class_id == ANIMATION_CLIP)?;
        let body = &doc.body;

        let float_curves = body["m_FloatCurves"]
            .as_vec()
            .map(|v| {
                v.iter()
                    .map(|c| FloatCurveBinding {
                        path: field_text(c, "path").unwrap_or_default(),
                        attribute: field_text(c, "attribute").unwrap_or_default(),
                        class_id: field_i64(c, "classID").unwrap_or(0),
                        keys: c["curve"]["m_Curve"]
                            .as_vec()
                            .map(|ks| {
                                ks.iter()
                                    .filter_map(|k| {
                                        Some((
                                            field_f64(k, "time")? as f32,
                                            field_f64(k, "value")? as f32,
                                        ))
                                    })
                                    .collect()
                            })
                            .unwrap_or_default(),
                    })
                    .collect()
            })
            .unwrap_or_default();

        let count = |key: &str| body[key].as_vec().map(Vec::len).unwrap_or(0);
        let transform_curves = count("m_PositionCurves")
            + count("m_RotationCurves")
            + count("m_EulerCurves")
            + count("m_ScaleCurves");

        Some(AnimationClip {
            name: doc.name_text(),
            float_curves,
            transform_curves,
            pptr_curves: count("m_PPtrCurves"),
        })
    }

    /// True if the clip animates nothing at all (no float, transform, or PPtr curves).
    pub fn is_empty(&self) -> bool {
        self.float_curves.is_empty() && self.transform_curves == 0 && self.pptr_curves == 0
    }

    /// True if the clip animates transforms (position/rotation/euler/scale curves).
    pub fn animates_transforms(&self) -> bool {
        self.transform_curves > 0
    }

    /// True if the clip drives humanoid muscles, root motion, or IK goals.
    pub fn animates_muscles(&self) -> bool {
        self.float_curves.iter().any(FloatCurveBinding::is_muscle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONTROLLER: &str = "\
%YAML 1.1
%TAG !u! tag:unity3d.com,2011:
--- !u!91 &9100000
AnimatorController:
  m_Name: FX
  m_AnimatorParameters:
  - m_Name: GestureLeft
    m_Type: 3
    m_DefaultFloat: 0
  - m_Name: GestureLeftWeight
    m_Type: 1
    m_DefaultFloat: 0
  m_AnimatorLayers:
  - m_Name: Base Layer
    m_StateMachine: {fileID: 110700000}
--- !u!1107 &110700000
AnimatorStateMachine:
  m_Name: Base Layer
  m_ChildStates:
  - serializedVersion: 1
    m_State: {fileID: 110200000}
  m_DefaultState: {fileID: 110200000}
--- !u!1102 &110200000
AnimatorState:
  m_Name: Fist
  m_WriteDefaultValues: 0
  m_Motion: {fileID: 110600000}
--- !u!206 &110600000
BlendTree:
  m_Name: Fist
  m_Childs:
  - m_Motion: {fileID: 7400000, guid: 1234567890abcdef1234567890abcdef, type: 2}
    m_Threshold: 0
  m_BlendParameter: GestureLeftWeight
  m_BlendParameterY: Blend
  m_BlendType: 0
--- !u!1101 &110100000
AnimatorStateTransition:
  m_Conditions:
  - m_ConditionMode: 2
    m_ConditionEvent: GestureLeft
    m_EventTreshold: 0
  m_DstState: {fileID: 110200000}
";

    #[test]
    fn parses_controller_aggregate() {
        let file = UnityFile::parse(CONTROLLER).unwrap();
        let c = AnimatorController::from_file(&file).expect("controller");

        assert_eq!(c.name.as_deref(), Some("FX"));
        assert_eq!(c.parameters.len(), 2);
        assert_eq!(c.parameters[0].type_name(), "Int");
        assert_eq!(c.state_count, 1);
        assert_eq!(c.write_defaults, vec![false]);

        // One condition referencing GestureLeft (declared).
        assert_eq!(c.conditions.len(), 1);
        assert_eq!(c.conditions[0].parameter, "GestureLeft");

        // 1D blend tree -> only the X parameter is read (not the unused Y "Blend").
        assert_eq!(c.blend_trees.len(), 1);
        assert_eq!(
            c.blend_trees[0].referenced_parameters(),
            vec!["GestureLeftWeight"]
        );

        // State machine has a default state.
        assert_eq!(c.state_machines.len(), 1);
        assert!(c.state_machines[0].has_default_state);
        assert_eq!(c.state_machines[0].child_state_count, 1);

        // Per-state motion refs: the Fist state plays the local blend tree; the blend tree's
        // child references an external clip guid.
        assert_eq!(c.states.len(), 1);
        assert_eq!(c.states[0].name.as_deref(), Some("Fist"));
        assert!(c.states[0].motion.is_set());
        assert_eq!(c.states[0].motion.file_id, 110600000);
        assert_eq!(c.states[0].motion.guid, None);
        assert_eq!(
            c.blend_tree_motion_guids,
            vec!["1234567890abcdef1234567890abcdef"]
        );
    }

    const CLIP: &str = "\
%YAML 1.1
%TAG !u! tag:unity3d.com,2011:
--- !u!74 &7400000
AnimationClip:
  m_Name: Wave
  m_PositionCurves:
  - path: Armature/Hips/Arm
    curve:
      m_Curve: []
  m_RotationCurves: []
  m_EulerCurves: []
  m_ScaleCurves: []
  m_FloatCurves:
  - curve:
      m_Curve: []
    attribute: blendShape.Smile
    path: Body
    classID: 137
    script: {fileID: 0}
  - curve:
      m_Curve: []
    attribute: LeftHand.Index.1 Stretched
    path:
    classID: 95
    script: {fileID: 0}
  m_PPtrCurves: []
";

    #[test]
    fn parses_animation_clip_bindings() {
        let file = UnityFile::parse(CLIP).unwrap();
        let clip = AnimationClip::from_file(&file).expect("clip");

        assert_eq!(clip.name.as_deref(), Some("Wave"));
        assert_eq!(clip.float_curves.len(), 2);
        assert_eq!(clip.float_curves[0].attribute, "blendShape.Smile");
        assert_eq!(clip.float_curves[0].path, "Body");
        assert!(!clip.float_curves[0].is_muscle());
        assert!(clip.float_curves[1].is_muscle());
        assert_eq!(clip.transform_curves, 1);
        assert!(clip.animates_transforms());
        assert!(clip.animates_muscles());
        assert!(!clip.is_empty());
    }

    #[test]
    fn animated_animator_parameters_are_not_muscles() {
        let muscle = |attribute: &str, class_id| {
            FloatCurveBinding {
                path: String::new(),
                attribute: attribute.into(),
                class_id,
                keys: Vec::new(),
            }
            .is_muscle()
        };
        for a in [
            "RootT.x",
            "RootQ.w",
            "MotionT.z",
            "LeftFootQ.y",
            "RightHandT.x",
            "ChestTDOF.x",
            "Spine Front-Back",
            "Left Eye In-Out",
            "Right Forearm Stretch",
            "LeftHand.Index.1 Stretched",
            "RightHand.Thumb.Spread",
            "Left Little 3 Stretched",
        ] {
            assert!(muscle(a, 95), "{a}");
            assert!(!muscle(a, 137), "{a} on another class");
        }
        for a in [
            "SmoothedJaw",
            "Left Ear",
            "LeftHand",
            "OSCm/Local/x",
            "Pos.x",
            "1",
            "",
        ] {
            assert!(!muscle(a, 95), "{a}");
        }
    }

    #[test]
    fn numeric_parameter_names_stay_distinct() {
        let yaml = "\
--- !u!91 &1
AnimatorController:
  m_Name: 7
  m_AnimatorParameters:
  - m_Name: 1
    m_Type: 4
  - m_Name: 2
    m_Type: 4
--- !u!1101 &2
AnimatorStateTransition:
  m_Conditions:
  - m_ConditionMode: 1
    m_ConditionEvent: 1
";
        let file = UnityFile::parse(yaml).unwrap();
        let c = AnimatorController::from_file(&file).unwrap();
        assert_eq!(c.name.as_deref(), Some("7"));
        assert_eq!(c.parameter_names().collect::<Vec<_>>(), ["1", "2"]);
        assert_eq!(c.conditions[0].parameter, "1");
    }

    #[test]
    fn empty_clip_is_empty() {
        let yaml = "\
--- !u!74 &7400000
AnimationClip:
  m_Name: Empty
  m_FloatCurves: []
  m_PositionCurves: []
  m_PPtrCurves: []
";
        let file = UnityFile::parse(yaml).unwrap();
        let clip = AnimationClip::from_file(&file).unwrap();
        assert!(clip.is_empty());
        assert!(!clip.animates_transforms());
        assert!(!clip.animates_muscles());
        // A controller reader on a clip file finds nothing.
        assert!(AnimatorController::from_file(&file).is_none());
    }
}

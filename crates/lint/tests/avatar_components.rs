//! The rules about an avatar's own components — contacts, hard limits, what VRChat drops — plus the
//! ones about writing to built-in parameters. Each case is one small avatar built in memory.

use avatar_lint::{Diagnostic, Severity, run_loose};
use avatar_unity_yaml::MemorySource;

const FX: &str = "ffffffffffffffffffffffffffffffff";
const OTHER: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";

fn lint(files: &[(&str, &str, &str)]) -> Vec<Diagnostic> {
    let mut source = MemorySource::default();
    for (path, guid, text) in files {
        assert!(source.insert(path, text.as_bytes().to_vec()));
        source.insert(
            &format!("{path}.meta"),
            format!("fileFormatVersion: 2\nguid: {guid}\n").into_bytes(),
        );
    }
    run_loose(&source, "test").unwrap().diagnostics
}

/// An avatar using `FX`, with `more` documents; GameObject 20 ("Hand") is one of its children.
fn avatar(more: &str) -> String {
    format!(
        "--- !u!1 &10\nGameObject:\n  m_Name: Avatar\n\
         --- !u!4 &11\nTransform:\n  m_GameObject: {{fileID: 10}}\n  m_Children:\n  - {{fileID: 21}}\n\
         --- !u!114 &12\nMonoBehaviour:\n  m_GameObject: {{fileID: 10}}\n  \
         ViewPosition: {{x: 0, y: 1, z: 0}}\n  baseAnimationLayers:\n  - type: 4\n    isDefault: 0\n    \
         animatorController: {{fileID: 9100000, guid: {FX}, type: 2}}\n\
         --- !u!1 &20\nGameObject:\n  m_Name: Hand\n\
         --- !u!4 &21\nTransform:\n  m_GameObject: {{fileID: 20}}\n  m_Father: {{fileID: 11}}\n  m_Children: []\n\
         {more}"
    )
}

/// A component on the "Hand" object.
fn on_hand(class: u32, id: usize, fields: &str) -> String {
    format!("--- !u!{class} &{id}\nX:\n  m_GameObject: {{fileID: 20}}\n{fields}")
}

fn tags(tags: &[&str]) -> String {
    let rows: String = tags.iter().map(|t| format!("  - {t}\n")).collect();
    match rows.as_str() {
        "" => "  collisionTags: []\n".into(),
        rows => format!("  collisionTags:\n{rows}"),
    }
}

fn receiver(id: usize, kind: i64, parameter: &str, extra: &str) -> String {
    let fields = format!(
        "{}  receiverType: {kind}\n  parameter: {parameter}\n{extra}",
        tags(&["Hand"])
    );
    on_hand(114, id, &fields)
}

/// A controller declaring `(name, raw type)` parameters, with more documents after it.
fn controller(parameters: &[(&str, i64)], more: &str) -> String {
    let rows: String = parameters
        .iter()
        .map(|(name, kind)| format!("  - m_Name: {name}\n    m_Type: {kind}\n"))
        .collect();
    format!("--- !u!91 &9100000\nAnimatorController:\n  m_AnimatorParameters:\n{rows}{more}")
}

/// Findings with `code` for an avatar with these components, over an FX layer that declares a Float
/// `Near`, a Bool `Hit`, and `Deep_SenderType`.
fn found(code: &str, components: &str) -> Vec<Diagnostic> {
    let fx = controller(&[("Near", 1), ("Hit", 4), ("Deep_SenderType", 3)], "");
    let mut all = lint(&[
        (
            "Assets/A.prefab",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            &avatar(components),
        ),
        ("Assets/FX.controller", FX, &fx),
    ]);
    all.retain(|d| d.code == code);
    all
}

#[test]
fn contacts_need_tags() {
    let sender = |t: &[&str]| on_hand(114, 100, &tags(t));
    let bare = found("VRC055", &sender(&[]));
    assert_eq!(bare.len(), 1);
    assert!(bare[0].message.contains("'Hand'"), "{}", bare[0].message);
    assert!(found("VRC055", &sender(&["Custom"])).is_empty());
    // A tag that reads as a number is still a tag.
    assert!(found("VRC055", &sender(&["1"])).is_empty());
}

#[test]
fn contacts_take_sixteen_tags() {
    let names: Vec<String> = (0..17).map(|i| format!("Tag{i}")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let sender = |n: usize| on_hand(114, 100, &tags(&names[..n]));
    assert_eq!(found("VRC056", &sender(17)).len(), 1);
    assert!(found("VRC056", &sender(16)).is_empty());
}

#[test]
fn receivers_need_a_parameter() {
    assert_eq!(found("VRC057", &receiver(100, 0, "", "")).len(), 1);
    assert!(found("VRC057", &receiver(100, 0, "Hit", "")).is_empty());
    // Material contacts work without one, and senders have none.
    assert!(found("VRC057", &receiver(100, 2, "", "  writeToMaterials: 1\n")).is_empty());
    assert!(found("VRC057", &on_hand(114, 100, &tags(&["Hand"]))).is_empty());
}

#[test]
fn proximity_needs_a_float() {
    let on_bool = found("VRC058", &receiver(100, 2, "Hit", ""));
    assert_eq!(on_bool.len(), 1);
    assert!(on_bool[0].message.contains("'Hit'"));
    assert!(found("VRC058", &receiver(100, 2, "Near", "")).is_empty());
    assert!(found("VRC058", &receiver(100, 0, "Hit", "")).is_empty());
}

#[test]
fn receiver_parameters_should_exist() {
    let typo = receiver(100, 0, "hit", "");
    assert_eq!(found("VRC059", &typo).len(), 1);
    assert!(found("VRC059", &receiver(100, 0, "Hit", "")).is_empty());
    // Only an "Advanced Parameters" companion is used.
    assert!(found("VRC059", &receiver(100, 2, "Deep", "")).is_empty());

    // Another controller declares it: a build-time tool may well merge that one in.
    let fx = controller(&[], "");
    let merged = controller(&[("hit", 4)], "");
    let prefab = avatar(&typo);
    let files = [
        (
            "Assets/A.prefab",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            prefab.as_str(),
        ),
        ("Assets/FX.controller", FX, &fx),
        ("Assets/Hat.controller", OTHER, &merged),
    ];
    let undeclared = |files| lint(files).iter().any(|d| d.code == "VRC059");
    assert!(undeclared(&files[..2]));
    assert!(!undeclared(&files));
    // Nothing to judge by if the avatar's controller isn't there to read.
    assert!(!undeclared(&files[..1]));
}

#[test]
fn contacts_outside_an_avatar_are_left_alone() {
    // A world's contacts get their tags from Udon and raise events instead.
    let world = "--- !u!1 &1\nGameObject:\n  m_Name: Button\n--- !u!114 &2\nMonoBehaviour:\n  \
                 m_GameObject: {fileID: 1}\n  collisionTags: []\n  receiverType: 0\n  parameter: \n";
    assert!(
        lint(&[("Assets/W.unity", OTHER, world)])
            .iter()
            .all(|d| !d.code.starts_with("VRC05"))
    );
}

#[test]
fn hard_limits() {
    let many = |n: usize, fields: &str| -> String {
        (0..n).map(|i| on_hand(114, 1000 + i, fields)).collect()
    };
    let local = "  collisionTags:\n  - Hand\n  localOnly: 1\n";
    let raycast = "  raycastDirection: {x: 0, y: 0, z: 1}\n  behaviorOnMiss: 0\n";
    let head_chop = "  targetBones: []\n  globalScaleFactor: 1\n";
    for (fields, limit) in [(local, 256), (raycast, 80), (head_chop, 16)] {
        assert!(found("VRC054", &many(limit, fields)).is_empty(), "{limit}");
        let over = found("VRC054", &many(limit + 1, fields));
        assert_eq!(over.len(), 1);
        assert_eq!(over[0].severity, Severity::Error);
        assert!(over[0].message.contains(&limit.to_string()));
    }

    // One PhysBone over a root with `n - 1` children.
    let chain = |n: usize| {
        let ids = 5001..5000 + n;
        let children: String = ids
            .clone()
            .map(|i| format!("  - {{fileID: {i}}}\n"))
            .collect();
        let bones: String = ids
            .map(|i| format!("--- !u!4 &{i}\nTransform:\n  m_GameObject: {{fileID: {}}}\n  m_Father: {{fileID: 5000}}\n  m_Children: []\n", i + 5000))
            .collect();
        format!(
            "--- !u!4 &5000\nTransform:\n  m_GameObject: {{fileID: 10000}}\n  m_Father: {{fileID: 21}}\n  m_Children:\n{children}{bones}"
        ) + &on_hand(
            114,
            100,
            "  rootTransform: {fileID: 5000}\n  multiChildType: 0\n  endpointPosition: {x: 0, y: 1, z: 0}\n",
        )
    };
    assert!(found("VRC054", &chain(256)).is_empty());
    assert_eq!(found("VRC054", &chain(257)).len(), 1);
}

#[test]
fn physbone_of_only_childless_bones_needs_an_endpoint() {
    let bone = |id: i64, father: i64, children: &[i64]| {
        let children: String = children
            .iter()
            .map(|c| format!("  - {{fileID: {c}}}\n"))
            .collect();
        format!(
            "--- !u!4 &{id}\nTransform:\n  m_GameObject: {{fileID: {}}}\n  m_Father: {{fileID: {father}}}\n  m_Children:\n{children}",
            id + 500
        )
    };
    let physbone = |multi: i64, endpoint: i64| {
        on_hand(
            114,
            100,
            &format!(
                "  rootTransform: {{fileID: 30}}\n  multiChildType: {multi}\n  endpointPosition: {{x: 0, y: {endpoint}, z: 0}}\n"
            ),
        )
    };
    let fan = bone(30, 21, &[31, 32]) + &bone(31, 30, &[]) + &bone(32, 30, &[]);
    assert_eq!(found("VRC051", &(fan.clone() + &physbone(0, 0))).len(), 1);
    // An endpoint, a root that isn't ignored, a longer chain, or a single child all make it move.
    assert!(found("VRC051", &(fan.clone() + &physbone(0, 1))).is_empty());
    assert!(found("VRC051", &(fan + &physbone(1, 0))).is_empty());
    let longer =
        bone(30, 21, &[31, 32]) + &bone(31, 30, &[33]) + &bone(32, 30, &[]) + &bone(33, 31, &[]);
    assert!(found("VRC051", &(longer + &physbone(0, 0))).is_empty());
    let single = bone(30, 21, &[31]) + &bone(31, 30, &[]);
    assert!(found("VRC051", &(single + &physbone(0, 0))).is_empty());
}

#[test]
fn components_vrchat_drops() {
    let dynamic = "  m_Damping: 0.2\n  m_Elasticity: 0.05\n  m_Stiffness: 0.3\n  m_Inert: 0\n";
    assert_eq!(found("VRC065", &on_hand(114, 100, dynamic)).len(), 1);
    assert!(found("VRC065", &on_hand(114, 100, "  m_Damping: 0.2\n")).is_empty());

    let light = on_hand(108, 100, "  m_Type: 2\n");
    let mobile = found(
        "VRC066",
        &(light.clone() + &on_hand(82, 101, "") + &on_hand(82, 102, "")),
    );
    assert_eq!(mobile.len(), 1);
    assert_eq!(mobile[0].severity, Severity::Info);
    assert!(
        mobile[0].message.ends_with("2 audio source, 1 light"),
        "{}",
        mobile[0].message
    );
    assert!(found("VRC066", "").is_empty());

    // Unity leaves EditorOnly objects out of a build, so nothing on them reaches VRChat.
    let editor_only =
        avatar(&light).replace("m_Name: Hand", "m_Name: Hand\n  m_TagString: EditorOnly");
    let all = lint(&[("Assets/A.prefab", OTHER, &editor_only)]);
    assert!(all.iter().all(|d| d.code != "VRC066"));
}

#[test]
fn builtin_parameters_are_read_only() {
    let driver = |op: &str| {
        controller(
            &[],
            &format!("--- !u!114 &5\nMonoBehaviour:\n  parameters:\n{op}  localOnly: 0\n"),
        )
    };
    let count = |op: &str| {
        let all = lint(&[("Assets/FX.controller", FX, &driver(op))]);
        all.iter().filter(|d| d.code == "VRC070").count()
    };
    assert_eq!(count("  - type: 0\n    name: AFK\n    source: \n"), 1);
    assert_eq!(
        count("  - type: 3\n    name: Mine\n    source: GestureLeftWeight\n"),
        1
    );
    // `source` is a leftover unless the operation is a Copy.
    assert_eq!(count("  - type: 0\n    name: Mine\n    source: AFK\n"), 0);

    let menu = |parameter: &str, sub: &str, kind: i64| {
        format!(
            "--- !u!114 &1\nMonoBehaviour:\n  controls:\n  - name: C\n    type: {kind}\n    \
             parameter: {{name: '{parameter}'}}\n    subParameters:\n    - name: '{sub}'\n    subMenu: {{fileID: 0}}\n"
        )
    };
    let params = "--- !u!114 &1\nMonoBehaviour:\n  parameters:\n  - name: Flag\n    valueType: 2\n  \
                  - name: Dial\n    valueType: 1\n";
    let codes = |menu: String| -> Vec<&str> {
        let all = lint(&[
            ("Assets/M.asset", OTHER, &menu),
            ("Assets/P.asset", FX, params),
        ]);
        let menus = all
            .into_iter()
            .filter(|d| d.file.as_deref() == Some("Assets/M.asset"));
        menus.map(|d| d.code).collect()
    };
    assert_eq!(codes(menu("AFK", "", 102)), ["VRC024"]);
    assert_eq!(codes(menu("", "VelocityX", 203)), ["VRC024"]);
    assert_eq!(codes(menu("Flag", "", 102)), [] as [&str; 0]);
    // A radial puppet may set a Bool while it is open, but can't sweep one.
    assert_eq!(codes(menu("Flag", "Dial", 203)), [] as [&str; 0]);
    // Nothing says these parameters and this menu are used together.
    assert_eq!(codes(menu("", "Flag", 203)), [] as [&str; 0]);
    let user = avatar("").replace(
        "  ViewPosition:",
        &format!(
            "  customExpressions: 1\n  expressionsMenu: {{fileID: 11400000, guid: {OTHER}, type: 2}}\n  \
             expressionParameters: {{fileID: 11400000, guid: {FX}, type: 2}}\n  ViewPosition:"
        ),
    );
    let puppet = |sub: &str| {
        let all = lint(&[
            ("Assets/M.asset", OTHER, &menu("", sub, 203)),
            ("Assets/P.asset", FX, params),
            ("Assets/A.prefab", "dddddddddddddddddddddddddddddddd", &user),
        ]);
        all.iter().filter(|d| d.code == "VRC025").count()
    };
    assert_eq!((puppet("Flag"), puppet("Dial")), (1, 0));
}

#[test]
fn parameters_read_by_states_and_drivers_are_used() {
    let params = "--- !u!114 &1\nMonoBehaviour:\n  parameters:\n  - name: Dial\n    valueType: 1\n  \
                  - name: Copied\n    valueType: 1\n  - name: Unticked\n    valueType: 1\n";
    let fx = controller(
        &[("Dial", 1), ("Copied", 1), ("Unticked", 1)],
        "--- !u!1102 &2\nAnimatorState:\n  m_TimeParameterActive: 1\n  m_TimeParameter: Dial\n  \
         m_SpeedParameterActive: 0\n  m_SpeedParameter: Unticked\n\
         --- !u!114 &3\nMonoBehaviour:\n  parameters:\n  - type: 3\n    name: Out\n    source: Copied\n  localOnly: 1\n",
    );
    let all = lint(&[
        ("Assets/P.asset", OTHER, params),
        ("Assets/FX.controller", FX, &fx),
    ]);
    let unused: Vec<&str> = all
        .iter()
        .filter(|d| d.code == "VRC012")
        .map(|d| d.message.as_str())
        .collect();
    assert_eq!(unused.len(), 1, "{unused:?}");
    assert!(unused[0].contains("'Unticked'"));
}

#[test]
fn world_shaders_and_particle_materials_are_checked() {
    const SHADER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const MATERIAL: &str = "cccccccccccccccccccccccccccccccc";
    let flagged = |shader: &str, class: u32| {
        let fields =
            format!("  m_Materials:\n  - {{fileID: 2100000, guid: {MATERIAL}, type: 2}}\n");
        let all = lint(&[
            (
                "Assets/A.prefab",
                OTHER,
                &avatar(&on_hand(class, 100, &fields)),
            ),
            (
                "Assets/M.mat",
                MATERIAL,
                &format!(
                    "--- !u!21 &2100000\nMaterial:\n  m_Shader: {{fileID: 4800000, guid: {SHADER}, type: 3}}\n"
                ),
            ),
            (
                "Assets/S.shader",
                SHADER,
                &format!("Shader \"{shader}\"\n{{\n}}\n"),
            ),
        ]);
        all.iter().any(|d| d.code == "VRC061")
    };
    assert!(!flagged("VRChat/Mobile/Particles/Additive", 199));
    assert!(flagged("Custom/Sparkle", 199));
    assert!(!flagged("VRChat/Mobile/Toon Standard", 137));
    assert!(flagged("VRChat/Mobile/Lightmapped", 137));
}

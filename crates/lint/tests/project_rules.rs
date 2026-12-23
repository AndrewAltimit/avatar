//! Rules that depend on more than one file, or on how a file is stored: small projects built in
//! memory, each asserting both that a rule fires and that its innocent neighbours don't.

use avatar_lint::{Diagnostic, Severity, run_loose};
use avatar_unity_yaml::MemorySource;

const GUID_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const GUID_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const GUID_C: &str = "cccccccccccccccccccccccccccccccc";
const GUID_D: &str = "dddddddddddddddddddddddddddddddd";

/// A project from `(path, guid, text)`; an empty guid means no `.meta`.
fn lint(files: &[(&str, &str, &str)]) -> Vec<Diagnostic> {
    let files: Vec<_> = files
        .iter()
        .map(|&(p, g, t)| (p, g, t.as_bytes()))
        .collect();
    lint_bytes(&files)
}

fn lint_bytes(files: &[(&str, &str, &[u8])]) -> Vec<Diagnostic> {
    let mut source = MemorySource::default();
    for (path, guid, bytes) in files {
        assert!(source.insert(path, bytes.to_vec()));
        if !guid.is_empty() {
            let meta = format!("fileFormatVersion: 2\nguid: {guid}\n");
            source.insert(&format!("{path}.meta"), meta.into_bytes());
        }
    }
    run_loose(&source, "test").unwrap().diagnostics
}

fn with_code<'a>(found: &'a [Diagnostic], code: &str) -> Vec<&'a Diagnostic> {
    found.iter().filter(|d| d.code == code).collect()
}

/// An avatar using `params`, `menu`, and `fx` by guid, followed by more documents.
fn avatar(params: &str, menu: &str, fx: &str, more: &str) -> String {
    format!(
        "%YAML 1.1\n--- !u!114 &1\nMonoBehaviour:\n  ViewPosition: {{x: 0, y: 1, z: 0}}\n  \
         customExpressions: 1\n  \
         expressionParameters: {{fileID: 11400000, guid: {params}, type: 2}}\n  \
         expressionsMenu: {{fileID: 11400000, guid: {menu}, type: 2}}\n  \
         baseAnimationLayers:\n  - type: 4\n    isDefault: 0\n    \
         animatorController: {{fileID: 9100000, guid: {fx}, type: 2}}\n{more}"
    )
}

/// `(name, valueType, extra field)` rows.
fn params(rows: &[(&str, i64, &str)]) -> String {
    let mut out = "--- !u!114 &11400000\nMonoBehaviour:\n  parameters:\n".to_string();
    for (name, value_type, extra) in rows {
        out += &format!(
            "  - name: {name}\n    valueType: {value_type}\n    networkSynced: 1\n{extra}"
        );
    }
    out
}

fn control(name: &str, kind: i64, param: &str, sub_menu: &str) -> String {
    format!(
        "  - name: {name}\n    type: {kind}\n    parameter:\n      name: {param}\n    \
         subMenu: {{{sub_menu}}}\n    subParameters: []\n"
    )
}

fn menu(controls: &str) -> String {
    format!("--- !u!114 &11400000\nMonoBehaviour:\n  controls:\n{controls}")
}

/// An animator declaring `(name, m_Type)` parameters, with one state playing `motion`.
fn controller(parameters: &[(&str, i64)], motion: &str) -> String {
    let mut out = "--- !u!91 &9100000\nAnimatorController:\n  m_AnimatorParameters:\n".to_string();
    for (name, kind) in parameters {
        out += &format!("  - m_Name: {name}\n    m_Type: {kind}\n");
    }
    out + &format!(
        "--- !u!1102 &2\nAnimatorState:\n  m_Name: S\n  m_WriteDefaultValues: 0\n  \
         m_Motion: {{fileID: 7400000, guid: {motion}, type: 2}}\n"
    )
}

#[test]
fn physbones_on_a_nested_instance_are_not_judged() {
    let nested = "\
--- !u!1001 &10
PrefabInstance:
  m_SourcePrefab: {fileID: 100100000, guid: abcdef0123456789abcdef0123456789, type: 3}
--- !u!1 &11 stripped
GameObject:
  m_PrefabInstance: {fileID: 10}
--- !u!4 &12 stripped
Transform:
  m_PrefabInstance: {fileID: 10}
--- !u!4 &13
Transform:
  m_GameObject: {fileID: 14}
  m_Children:
  - {fileID: 12}
";
    let bone = |id: u32, go: u32, root: u32| {
        format!(
            "--- !u!114 &{id}\nMonoBehaviour:\n  m_GameObject: {{fileID: {go}}}\n  \
             rootTransform: {{fileID: {root}}}\n  multiChildType: 0\n"
        )
    };
    let scene = |bones: String| format!("{nested}{bones}");
    // Root on a stripped bone, on the stripped GameObject itself, and on a local parent of one.
    let ok = scene(bone(20, 11, 12) + &bone(21, 11, 0) + &bone(22, 14, 13));
    let found = lint(&[("Assets/A.unity", "", &ok)]);
    assert!(with_code(&found, "VRC050").is_empty(), "{found:?}");
    assert!(with_code(&found, "VRC051").is_empty(), "{found:?}");

    let dangling = scene(bone(20, 11, 99));
    let found = lint(&[("Assets/A.unity", "", &dangling)]);
    assert_eq!(with_code(&found, "VRC050").len(), 1);
}

#[test]
fn budget_uses_the_configured_bit_width() {
    let names: Vec<String> = (0..40).map(|i| format!("F{i}")).collect();
    let asset = |extra| {
        params(
            &names
                .iter()
                .map(|n| (n.as_str(), 1, extra))
                .collect::<Vec<_>>(),
        )
    };
    let narrow = lint(&[("Assets/P.asset", "", &asset("    bitWidth: 4\n"))]);
    assert!(with_code(&narrow, "VRC010").is_empty(), "160 bits");
    let full = lint(&[("Assets/P.asset", "", &asset("    bitWidth: 8\n"))]);
    assert_eq!(with_code(&full, "VRC010").len(), 1, "320 bits");
}

#[test]
fn parameter_count_limit() {
    let names: Vec<String> = (0..8193).map(|i| format!("P{i}")).collect();
    let asset = |n: usize| {
        params(
            &names[..n]
                .iter()
                .map(|n| (n.as_str(), 2, ""))
                .collect::<Vec<_>>(),
        )
    };
    assert!(with_code(&lint(&[("Assets/P.asset", "", &asset(8192))]), "VRC013").is_empty());
    let found = lint(&[("Assets/P.asset", "", &asset(8193))]);
    assert_eq!(with_code(&found, "VRC013")[0].severity, Severity::Error);
}

#[test]
fn references_into_packages_resolve_without_linting_the_package() {
    let prefab = avatar(GUID_A, GUID_B, GUID_C, "");
    // The package's own menu and controller have problems that aren't the user's.
    let package_menu = menu(&control("Dead", 102, "", "fileID: 0"));
    let mut files = vec![
        ("Assets/A.prefab", "", prefab.as_str()),
        ("Packages/com.x/M.asset", GUID_B, package_menu.as_str()),
    ];
    let package_params = params(&[("Hat", 2, "")]);
    files.push(("Packages/com.x/P.asset", GUID_A, &package_params));
    let fx = controller(&[("Hat", 4)], GUID_D);
    files.push(("Packages/com.x/FX.controller", GUID_C, &fx));
    let user_menu = menu(&control("Hat", 102, "Hat", "fileID: 0"));
    files.push(("Assets/UserMenu.asset", "", &user_menu));
    // A user controller playing one of the package's clips.
    let user_fx = controller(&[], GUID_D);
    files.push(("Assets/User.controller", "", &user_fx));
    let clip = "--- !u!74 &7400000\nAnimationClip:\n  m_FloatCurves: []\n";
    files.push(("Packages/com.x/proxy.anim", GUID_D, clip));

    let found = lint(&files);
    assert!(found.is_empty(), "{found:?}");

    // Take the packages away and each reference is reported.
    files.retain(|(path, ..)| path.starts_with("Assets/"));
    let found = lint(&files);
    for code in ["VRC021", "VRC030", "VRC031", "VRC032", "VRC046"] {
        assert_eq!(with_code(&found, code).len(), 1, "{code}: {found:?}");
    }
}

#[test]
fn unparseable_yaml_is_reported_and_the_rest_still_linted() {
    let broken = params(&[("Hat", 2, ""), ("Hat", 2, "")])
        + "--- !u!114 &5\nMonoBehaviour:\n  text: \"unterminated\n";
    let found = lint(&[("Assets/P.asset", "", &broken)]);
    let warnings = with_code(&found, "VRC063");
    assert_eq!(warnings.len(), 1, "{found:?}");
    assert!(warnings[0].message.contains("object &5 (class 114)"));
    assert_eq!(with_code(&found, "VRC011").len(), 1, "readable half linted");

    // Not something the rules read, or not something Unity imports.
    let mesh = "--- !u!43 &5\nMesh:\n  text: \"unterminated\n";
    let found = lint(&[
        ("Assets/Mesh.asset", "", mesh),
        (
            "Assets/Old~/P.asset",
            "",
            &broken.replace("name: Hat", "name:"),
        ),
    ]);
    assert!(with_code(&found, "VRC063").is_empty(), "{found:?}");
}

#[test]
fn binary_assets_are_reported_only_when_they_matter() {
    let binary: &[u8] = b"\0\0\0\x16\0\0\xff\xfe\x80";
    let prefab = avatar(GUID_A, GUID_B, GUID_C, "");
    let menu = menu(&control("Hat", 102, "", "fileID: 0"));
    let fx = controller(&[], GUID_D);
    let base: [(&str, &str, &[u8]); 4] = [
        ("Assets/A.prefab", "", prefab.as_bytes()),
        ("Assets/M.asset", GUID_B, menu.as_bytes()),
        ("Assets/FX.controller", GUID_C, fx.as_bytes()),
        ("Assets/LightingData.asset", GUID_D, binary),
    ];
    // Lighting data is always binary: silent. The avatar's own parameters: not.
    let mut files = base.to_vec();
    files.push(("Assets/P.asset", GUID_A, binary));
    let found = lint_bytes(&files);
    let warnings = with_code(&found, "VRC063");
    assert_eq!(warnings.len(), 1, "{found:?}");
    assert_eq!(warnings[0].file.as_deref(), Some("Assets/P.asset"));
    assert!(warnings[0].message.contains("binary"));
    assert!(
        with_code(&found, "VRC030").is_empty(),
        "unreadable is not the wrong kind: {found:?}"
    );

    // Prefabs, scenes, … point at the project setting: one warning however many there are.
    let found = lint_bytes(&[
        ("Assets/A.prefab", "", binary),
        ("Assets/B.unity", "", binary),
        ("Assets/._C.prefab", "", binary),
    ]);
    let warnings = with_code(&found, "VRC063");
    assert_eq!(warnings.len(), 1, "{found:?}");
    assert!(warnings[0].message.starts_with("2 "), "{found:?}");
}

#[test]
fn fx_clip_driving_an_animator_parameter_is_fine() {
    let clip = |attribute: &str| {
        format!(
            "--- !u!74 &7400000\nAnimationClip:\n  m_FloatCurves:\n  - attribute: {attribute}\n    \
             path: \n    classID: 95\n    curve: {{m_Curve: []}}\n"
        )
    };
    let prefab = avatar(GUID_A, GUID_B, GUID_C, "");
    let fx = controller(&[("SmoothedJaw", 1)], GUID_D);
    let lint_clip = |attribute| {
        lint(&[
            ("Assets/A.prefab", "", &prefab),
            ("Assets/FX.controller", GUID_C, &fx),
            ("Assets/Clip.anim", GUID_D, &clip(attribute)),
        ])
    };
    assert!(with_code(&lint_clip("SmoothedJaw"), "VRC047").is_empty());
    assert_eq!(with_code(&lint_clip("Jaw Close"), "VRC047").len(), 1);
}

#[test]
fn numeric_names_are_not_duplicates() {
    let p = params(&[("1", 2, ""), ("2", 2, ""), ("", 2, ""), ("", 2, "")]);
    let fx = controller(&[("1", 4), ("2", 4)], GUID_D);
    let found = lint(&[
        ("Assets/P.asset", "", &p),
        ("Assets/FX.controller", "", &fx),
    ]);
    for code in ["VRC011", "VRC043"] {
        assert!(with_code(&found, code).is_empty(), "{found:?}");
    }
    let found = lint(&[("Assets/P.asset", "", &params(&[("1", 2, ""), ("1", 2, "")]))]);
    assert!(with_code(&found, "VRC011")[0].message.contains("'1'"));
}

#[test]
fn type_mismatch_is_informational_and_says_what_happens() {
    let prefab = avatar(GUID_A, GUID_B, GUID_C, "");
    let p = params(&[("A", 2, ""), ("B", 1, "")]);
    let fx = controller(&[("A", 1), ("B", 3)], GUID_D);
    let found = lint(&[
        ("Assets/A.prefab", "", &prefab),
        ("Assets/P.asset", GUID_A, &p),
        ("Assets/FX.controller", GUID_C, &fx),
    ]);
    let notes = with_code(&found, "VRC037");
    assert_eq!(notes.len(), 2);
    assert!(notes.iter().all(|d| d.severity == Severity::Info));
    assert!(notes[0].message.contains("false/true become 0/1"));
    assert!(notes[1].message.contains("rounded to the nearest integer"));
}

#[test]
fn tracking_builtins_are_known() {
    let m = menu(
        &["IsAnimatorEnabled", "UserEyeTracking", "UserFaceTracking"]
            .map(|p| control(p, 102, p, "fileID: 0"))
            .concat(),
    );
    // Known (so not VRC021), and read-only.
    let found = lint(&[("Assets/M.asset", "", &m)]);
    assert_eq!(found.len(), 3, "{found:?}");
    assert!(found.iter().all(|d| d.code == "VRC024"));
}

#[test]
fn sub_menu_controls_need_a_menu() {
    let sub = |guid: &str| format!("fileID: 11400000, guid: {guid}, type: 2");
    let m = menu(
        &(control("Null", 103, "", "fileID: 0")
            + &control("NullWithParam", 103, "IsLocal", "fileID: 0")
            + &control("Gone", 103, "", &sub(GUID_D))
            + &control("Good", 103, "", &sub(GUID_A))
            // A leftover reference on a control that no longer opens a menu.
            + &control("Toggle", 102, "IsLocal", &sub(GUID_D))),
    );
    let found = lint(&[
        ("Assets/M.asset", "", &m),
        ("Assets/Sub.asset", GUID_A, &menu("")),
    ]);
    let warnings = with_code(&found, "VRC023");
    let names = ["'Null'", "'NullWithParam'", "'Gone'"];
    assert_eq!(warnings.len(), names.len(), "{found:?}");
    for (d, name) in warnings.iter().zip(names) {
        assert!(d.message.contains(name), "{}", d.message);
    }
    assert!(with_code(&found, "VRC022").is_empty(), "no double report");
}

#[test]
fn mobile_advisories() {
    let constraint =
        "--- !u!1773428102 &500\nParentConstraint:\n  m_GameObject: {fileID: 0}\n  m_Sources: []\n";
    let contacts = |n: u32| -> String {
        (0..n)
            .map(|i| {
                format!(
                    "--- !u!114 &{}\nMonoBehaviour: {{collisionTags: []}}\n",
                    600 + i
                )
            })
            .collect()
    };
    let lint_avatar =
        |more: &str| lint(&[("Assets/A.prefab", "", &avatar(GUID_A, GUID_B, GUID_C, more))]);

    let found = lint_avatar(&(contacts(17) + constraint));
    let caps = with_code(&found, "VRC053");
    assert_eq!((caps.len(), caps[0].severity), (1, Severity::Info));
    assert!(caps[0].message.contains("17 contacts (cap 16)"));
    let unity = with_code(&found, "VRC064");
    assert_eq!((unity.len(), unity[0].severity), (1, Severity::Info));

    let found = lint_avatar(&contacts(16));
    assert!(with_code(&found, "VRC053").is_empty());
    assert!(with_code(&found, "VRC064").is_empty());

    // Not an avatar, and two avatars sharing a scene.
    let found = lint(&[("Assets/Prop.prefab", "", &(contacts(17) + constraint))]);
    assert!(found.is_empty(), "{found:?}");
    let second = avatar(GUID_A, GUID_B, GUID_C, "").replace("%YAML 1.1\n", "");
    let found = lint_avatar(&(contacts(17) + &second));
    assert!(with_code(&found, "VRC053").is_empty());
}

/// A `.unitypackage` or a lone `Assets/` folder doesn't bring the SDK's own clips and menus along.
#[test]
fn without_any_packages_an_absent_asset_is_only_a_note() {
    let sub = format!("fileID: 11400000, guid: {GUID_D}, type: 2");
    let menu = menu(&control("More", 103, "", &sub));
    let fx = controller(&[], GUID_D);
    let prefab = avatar(GUID_A, GUID_B, GUID_C, "");
    let codes = ["VRC023", "VRC030", "VRC031", "VRC032", "VRC046"];
    let mut files = vec![
        ("Assets/A.prefab", "", prefab.as_str()),
        ("Assets/M.asset", "", &menu),
        ("Assets/FX.controller", "", &fx),
    ];
    let found = lint(&files);
    for code in codes {
        let d = with_code(&found, code);
        assert_eq!((d.len(), d[0].severity), (1, Severity::Info), "{code}");
        assert!(d[0].message.contains("not among these files"));
    }
    // With packages present the asset really is gone.
    files.push((
        "Packages/com.x/x.txt",
        "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
        "",
    ));
    let found = lint(&files);
    for code in codes {
        assert_eq!(
            with_code(&found, code)[0].severity,
            Severity::Warn,
            "{code}"
        );
    }
}

/// What an unreadable file contains is unknown, not empty.
#[test]
fn an_unreadable_file_is_not_taken_for_an_empty_one() {
    let binary: &[u8] = b"\0\0\0\x16\0\0\xff\xfe\x80";
    let prefab = avatar(GUID_A, GUID_B, GUID_C, "").replace(
        "  baseAnimationLayers:\n",
        &format!(
            "  baseAnimationLayers:\n  - type: 2\n    isDefault: 0\n    \
             animatorController: {{fileID: 9100000, guid: {GUID_D}, type: 2}}\n"
        ),
    );
    let hat = params(&[("Hat", 2, "")]);
    let menu = menu(&control("Hat", 102, "Hat", "fileID: 0"));
    let no_params = controller(&[], GUID_D);
    let project = |params: &[u8], fx: &[u8], menu: &[u8]| {
        lint_bytes(&[
            ("Assets/A.prefab", "", prefab.as_bytes()),
            ("Assets/P.asset", GUID_A, params),
            ("Assets/M.asset", GUID_B, menu),
            ("Assets/FX.controller", GUID_C, fx),
            ("Assets/Gesture.controller", GUID_D, no_params.as_bytes()),
        ])
    };
    let (hat, menu, fx) = (hat.as_bytes(), menu.as_bytes(), no_params.as_bytes());
    let empty = b"--- !u!114 &11400000\nMonoBehaviour:\n  controls: []\n";
    let empty_params = b"--- !u!114 &11400000\nMonoBehaviour:\n  parameters: []\n";

    // Each finding is there when the file is readable, and goes when it isn't.
    assert_eq!(
        with_code(&project(empty_params, fx, menu), "VRC021").len(),
        1
    );
    assert_eq!(with_code(&project(binary, fx, menu), "VRC021").len(), 0);
    assert_eq!(with_code(&project(hat, fx, menu), "VRC036").len(), 1);
    assert_eq!(with_code(&project(hat, binary, menu), "VRC036").len(), 0);
    assert_eq!(with_code(&project(hat, fx, empty), "VRC012").len(), 1);
    assert_eq!(with_code(&project(hat, binary, empty), "VRC012").len(), 0);
    assert_eq!(with_code(&project(hat, fx, binary), "VRC012").len(), 0);
}

#[test]
fn blank_parameter_rows_are_not_unused_parameters() {
    let found = lint(&[
        ("Assets/A.prefab", "", &avatar(GUID_A, GUID_B, GUID_C, "")),
        (
            "Assets/P.asset",
            GUID_A,
            &params(&[("", 2, ""), ("Hat", 2, "")]),
        ),
        ("Assets/FX.controller", GUID_C, &controller(&[], GUID_D)),
    ]);
    let unused = with_code(&found, "VRC036");
    assert_eq!(unused.len(), 1, "{found:?}");
    assert!(unused[0].message.contains("'Hat'"));
}

#[test]
fn sub_menus_in_packages_count_as_using_a_parameter() {
    let sub = |guid: &str| format!("fileID: 11400000, guid: {guid}, type: 2");
    // Assets menu -> package menu <-> package menu, the last one using the parameter.
    let found = lint(&[
        ("Assets/P.asset", GUID_A, &params(&[("Hat", 2, "")])),
        (
            "Assets/M.asset",
            GUID_B,
            &menu(&control("A", 103, "", &sub(GUID_C))),
        ),
        (
            "Packages/com.x/1.asset",
            GUID_C,
            &menu(&control("B", 103, "", &sub(GUID_D))),
        ),
        (
            "Packages/com.x/2.asset",
            GUID_D,
            &menu(
                &(control("Hat", 102, "Hat", "fileID: 0")
                    + &control("Back", 103, "", &sub(GUID_C))),
            ),
        ),
    ]);
    assert!(with_code(&found, "VRC012").is_empty(), "{found:?}");
}

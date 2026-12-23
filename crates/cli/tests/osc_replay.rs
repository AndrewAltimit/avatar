//! `avatar osc replay` over hand-written controllers and event logs.

use std::process::{Command, Output};

const AVATAR: &str = env!("CARGO_BIN_EXE_avatar");

fn layer(name: &str, machine: i64) -> String {
    format!("  - m_Name: {name}\n    m_StateMachine: {{fileID: {machine}}}\n")
}

fn state(id: i64, name: &str, transitions: &[i64]) -> String {
    let refs: String = transitions
        .iter()
        .map(|t| format!("\n  - {{fileID: {t}}}"))
        .collect();
    format!("--- !u!1102 &{id}\nAnimatorState:\n  m_Name: {name}\n  m_Transitions:{refs}\n")
}

/// A transition to `dst` when bool `parameter` is set; unconditional without one.
fn transition(id: i64, dst: i64, parameter: Option<&str>, extra: &str) -> String {
    let conditions = parameter.map_or(" []".into(), |p| {
        format!("\n  - m_ConditionMode: 1\n    m_ConditionEvent: {p}\n    m_EventTreshold: 0")
    });
    format!(
        "--- !u!1101 &{id}\nAnimatorStateTransition:\n  m_Conditions:{conditions}\n  \
         m_DstState: {{fileID: {dst}}}\n{extra}"
    )
}

/// A controller with the bool parameters `Hat` (on by default) and `Go`, and one layer whose state
/// machine starts in the first of `states`.
fn controller(extra_layers: &str, states: &[(i64, &str, &[i64])], rest: &str) -> String {
    let children: String = states
        .iter()
        .map(|(id, ..)| format!("  - m_State: {{fileID: {id}}}\n"))
        .collect();
    let docs: String = states.iter().map(|(id, n, t)| state(*id, n, t)).collect();
    format!(
        "%YAML 1.1\n%TAG !u! tag:unity3d.com,2011:\n--- !u!91 &9100000\nAnimatorController:\n  \
         m_AnimatorParameters:\n  \
         - m_Name: Hat\n    m_Type: 4\n    m_DefaultFloat: 0\n    m_DefaultInt: 0\n    m_DefaultBool: 1\n  \
         - m_Name: Go\n    m_Type: 4\n    m_DefaultFloat: 0\n    m_DefaultInt: 0\n    m_DefaultBool: 0\n  \
         m_AnimatorLayers:\n{extra_layers}{}--- !u!1107 &20\nAnimatorStateMachine:\n  \
         m_ChildStates:\n{children}  m_AnyStateTransitions: []\n  \
         m_DefaultState: {{fileID: {}}}\n{docs}{rest}",
        layer("Main", 20),
        states[0].0,
    )
}

fn replay(label: &str, controller: &str, events: &str) -> Output {
    let base = std::env::temp_dir().join(format!("avatar-replay-{}-{label}", std::process::id()));
    let (fx, log) = (
        base.with_extension("controller"),
        base.with_extension("jsonl"),
    );
    std::fs::write(&fx, controller).unwrap();
    std::fs::write(&log, events).unwrap();
    let out = Command::new(AVATAR)
        .args(["osc", "replay", "--json", "--controller"])
        .args([&fx, &log])
        .output()
        .unwrap();
    std::fs::remove_file(&fx).unwrap();
    std::fs::remove_file(&log).unwrap();
    out
}

/// The states visited, in order.
fn states(out: &Output) -> Vec<String> {
    assert!(out.status.success(), "{out:?}");
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let visits = v["visits"].as_array().unwrap().iter();
    visits
        .map(|v| v["state"].as_str().unwrap().to_string())
        .collect()
}

const GO: &str = "{\"t\":1.0,\"name\":\"Go\",\"value\":true}\n";

#[test]
fn a_layer_without_states_is_skipped() {
    let empty = "--- !u!1107 &30\nAnimatorStateMachine:\n  m_ChildStates: []\n  \
                 m_AnyStateTransitions: []\n  m_DefaultState: {fileID: 0}\n";
    let fx = controller(&layer("AllParts", 30), &[(1, "Idle", &[])], empty);
    assert_eq!(states(&replay("empty", &fx, GO)), ["Idle"]);
}

#[test]
fn a_line_cut_off_mid_write_is_skipped() {
    let fx = controller(
        "",
        &[(1, "Idle", &[10]), (2, "Gone", &[])],
        &transition(10, 2, Some("Go"), ""),
    );
    let out = replay("cut", &fx, &format!("{{\"t\":0.5,\"na\n{GO}"));
    assert_eq!(states(&out), ["Idle", "Gone"]);
    assert!(String::from_utf8_lossy(&out.stderr).contains("skipped 1"));
    // But a file that is no event log at all is an error.
    assert!(!replay("nolog", &fx, "hello\n").status.success());
}

#[test]
fn parameters_start_at_the_controller_defaults() {
    let fx = controller(
        "",
        &[(1, "Off", &[10]), (2, "On", &[])],
        &transition(10, 2, Some("Hat"), ""),
    );
    assert_eq!(states(&replay("defaults", &fx, GO)), ["On"]);
}

#[test]
fn chained_transitions_complete_without_another_event() {
    let fx = controller(
        "",
        &[(1, "A", &[10]), (2, "B", &[11]), (3, "C", &[12])],
        &[
            transition(10, 2, Some("Go"), ""),
            transition(11, 3, Some("Hat"), ""),
            // Would cycle forever.
            transition(12, 1, Some("Hat"), ""),
        ]
        .concat(),
    );
    assert_eq!(states(&replay("chain", &fx, GO)), ["A", "B", "C"]);
}

#[test]
fn exit_time_and_muted_transitions_are_not_followed() {
    let fx = controller(
        "",
        &[(1, "Idle", &[10, 11]), (2, "Wrong", &[])],
        &[
            transition(10, 2, None, "  m_HasExitTime: 1\n"),
            transition(11, 2, Some("Go"), "  m_Mute: 1\n"),
        ]
        .concat(),
    );
    assert_eq!(states(&replay("exit", &fx, GO)), ["Idle"]);
}

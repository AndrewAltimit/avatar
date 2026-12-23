//! The rule registry, and a project's say in how its findings are treated.

use std::collections::BTreeSet;

use anyhow::{Result, bail};

use crate::{LintReport, Severity};

/// One lint rule: what `docs/reference/sdk3-lint-rules.md` lists, in brief.
#[derive(Debug, Clone, Copy)]
pub struct Rule {
    pub code: &'static str,
    /// The severity its findings normally have.
    pub severity: Severity,
    pub summary: &'static str,
}

const fn error(code: &'static str, summary: &'static str) -> Rule {
    let severity = Severity::Error;
    Rule {
        code,
        severity,
        summary,
    }
}
const fn warn(code: &'static str, summary: &'static str) -> Rule {
    let severity = Severity::Warn;
    Rule {
        code,
        severity,
        summary,
    }
}
const fn info(code: &'static str, summary: &'static str) -> Rule {
    let severity = Severity::Info;
    Rule {
        code,
        severity,
        summary,
    }
}

/// Every rule, by code.
pub const RULES: &[Rule] = &[
    warn("VRC001", "VRChat avatar SDK not in the VPM manifest"),
    info("VRC002", "No Avatar Descriptor in the project"),
    error(
        "VRC010",
        "Synced expression parameters over the 256-bit budget",
    ),
    warn("VRC011", "Duplicate expression parameter"),
    info("VRC012", "Expression parameter used nowhere in the project"),
    error("VRC013", "Too many expression parameters"),
    error("VRC020", "Expression menu has more than 8 controls"),
    warn("VRC021", "Menu control uses an undeclared parameter"),
    warn("VRC022", "Menu control drives nothing"),
    warn("VRC023", "Sub-menu control without a menu"),
    warn("VRC024", "Menu control sets a read-only built-in parameter"),
    error("VRC025", "Puppet control moves a Bool parameter"),
    warn(
        "VRC030",
        "Expression Parameters reference is unassigned or broken",
    ),
    warn(
        "VRC031",
        "Expression Menu reference is unassigned or broken",
    ),
    warn("VRC032", "Playable layer's animator controller is missing"),
    warn("VRC033", "Viseme lip-sync has no mesh or not 15 shapes"),
    warn("VRC034", "Eye Look has no eye bones"),
    warn("VRC035", "Blendshape eyelids have no mesh"),
    warn(
        "VRC036",
        "Expression parameter not used by the avatar's animators",
    ),
    info("VRC037", "Expression and animator parameter types differ"),
    warn("VRC038", "Viseme entry is empty or duplicated"),
    warn("VRC039", "Viseme blendshape not on the source mesh"),
    warn(
        "VRC040",
        "Transition condition uses an undeclared parameter",
    ),
    warn("VRC041", "Blend tree uses an undeclared parameter"),
    warn("VRC042", "State machine has no default state"),
    warn("VRC043", "Duplicate animator parameter"),
    warn("VRC044", "Write Defaults mixed within a controller"),
    warn("VRC045", "Write Defaults mixed across playable layers"),
    warn("VRC046", "State's motion is missing"),
    warn("VRC047", "FX layer animates transforms or muscles"),
    info("VRC048", "State has no motion"),
    info("VRC049", "Animation clip has no curves"),
    warn("VRC050", "PhysBone root not found"),
    warn("VRC051", "PhysBone moves nothing"),
    warn("VRC052", "PhysBone collider slots are all empty"),
    info("VRC053", "Over a mobile hard cap"),
    error("VRC054", "Over a hard component limit"),
    warn("VRC055", "Contact has no collision tags"),
    warn("VRC056", "Contact has more than 16 collision tags"),
    warn("VRC057", "Contact receiver sets no parameter"),
    warn(
        "VRC058",
        "Proximity receiver sets a parameter that is not a Float",
    ),
    warn("VRC059", "Contact receiver sets an undeclared parameter"),
    warn("VRC060", "Missing script"),
    info("VRC061", "Shader not allowed on Android avatars"),
    warn(
        "VRC062",
        "Animation drives a blendshape owned by the eyelids",
    ),
    warn("VRC063", "File could not be read"),
    info("VRC064", "Unity constraints are disabled on Android"),
    warn("VRC065", "DynamicBone is deprecated"),
    info("VRC066", "Components disabled on Android"),
    warn("VRC070", "Parameter driver uses a built-in parameter"),
];

fn known(code: &str) -> Result<&'static str> {
    let code = code.trim();
    match RULES.iter().find(|r| r.code.eq_ignore_ascii_case(code)) {
        Some(rule) => Ok(rule.code),
        None => bail!("unknown lint rule '{code}' (codes look like VRC021)"),
    }
}

/// Which findings to drop, and which to treat as errors.
#[derive(Debug, Clone, Default)]
pub struct RuleControl {
    /// Rule → the path it is allowed under, or `None` for everywhere.
    allow: Vec<(&'static str, Option<String>)>,
    deny: BTreeSet<&'static str>,
}

impl RuleControl {
    /// `allow` takes `CODE` or `CODE=path`, the path being a project-relative file or folder; `deny`
    /// takes `CODE`. A code that doesn't exist is an error, so that a typo can't pass unnoticed.
    pub fn new(allow: &[String], deny: &[String]) -> Result<Self> {
        let mut out = RuleControl::default();
        for code in deny {
            out.deny.insert(known(code)?);
        }
        for spec in allow {
            let (code, path) = match spec.split_once('=') {
                Some((code, path)) => {
                    let path = path.trim().replace('\\', "/");
                    let path = path.trim_start_matches("./").trim_end_matches('/');
                    if path.is_empty() {
                        bail!("'{spec}' names no path after the '='");
                    }
                    (known(code)?, Some(path.to_string()))
                }
                None => (known(spec)?, None),
            };
            if path.is_none() && out.deny.contains(code) {
                bail!("{code} is both allowed and denied");
            }
            out.allow.push((code, path));
        }
        Ok(out)
    }

    fn allows(&self, code: &str, file: Option<&str>) -> bool {
        self.allow.iter().any(|(allowed, path)| {
            *allowed == code
                && match path {
                    None => true,
                    Some(path) => file
                        .and_then(|f| f.strip_prefix(path.as_str()))
                        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/')),
                }
        })
    }

    /// Apply to a finished report. Returns how many findings were dropped.
    pub fn apply(&self, report: &mut LintReport) -> usize {
        let before = report.diagnostics.len();
        report
            .diagnostics
            .retain(|d| !self.allows(d.code, d.file.as_deref()));
        for d in &mut report.diagnostics {
            if self.deny.contains(d.code) {
                d.severity = Severity::Error;
            }
        }
        before - report.diagnostics.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Diagnostic;

    fn report() -> LintReport {
        let finding = |code, file: Option<&str>| Diagnostic {
            severity: Severity::Warn,
            code,
            message: String::new(),
            file: file.map(str::to_string),
            hint: None,
        };
        LintReport {
            project_root: String::new(),
            unity_version: None,
            avatar_sdk_version: None,
            packages: Vec::new(),
            parameter_assets: 0,
            menu_assets: 0,
            descriptors: 0,
            controllers: 0,
            clips: 0,
            diagnostics: vec![
                finding("VRC001", None),
                finding("VRC044", Some("Assets/Shop/Hat/FX.controller")),
                finding("VRC044", Some("Assets/ShopMine/FX.controller")),
            ],
        }
    }

    fn apply(allow: &[&str], deny: &[&str]) -> (usize, Vec<(&'static str, Severity)>) {
        let own = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let mut report = report();
        let control = RuleControl::new(&own(allow), &own(deny)).unwrap();
        let dropped = control.apply(&mut report);
        let left = report.diagnostics.iter().map(|d| (d.code, d.severity));
        (dropped, left.collect())
    }

    #[test]
    fn rules_can_be_allowed_and_denied() {
        use Severity::{Error, Warn};
        assert_eq!(apply(&["vrc044"], &[]), (2, vec![("VRC001", Warn)]));
        // A path covers whole folders, not names that merely start the same.
        for path in ["VRC044=Assets/Shop", "VRC044=./Assets\\Shop/"] {
            let left = vec![("VRC001", Warn), ("VRC044", Error)];
            assert_eq!(apply(&[path], &["VRC044"]), (1, left));
        }
        assert_eq!(apply(&["VRC001=Assets"], &[]).0, 0);
    }

    #[test]
    fn mistakes_in_rule_control_are_errors() {
        let new = |allow: &str, deny: &str| {
            let own = |s: &str| s.split_whitespace().map(str::to_string).collect::<Vec<_>>();
            RuleControl::new(&own(allow), &own(deny))
        };
        assert!(new("VRC999", "").is_err());
        assert!(new("", "044").is_err());
        assert!(new("VRC044=", "").is_err());
        assert!(new("VRC044", "VRC044").is_err());
        assert!(new("VRC044 VRC001", "VRC010").is_ok());
    }

    /// The docs table and this registry list the same rules, at the same severities.
    #[test]
    fn the_docs_list_every_rule() {
        let docs = include_str!("../../../docs/reference/sdk3-lint-rules.md");
        let documented: Vec<(&str, &str)> = docs
            .lines()
            .filter_map(|l| l.strip_prefix("| `VRC")?.split_once("` | "))
            .map(|(code, rest)| (code, rest.split(' ').next().unwrap_or_default()))
            .collect();
        let registered: Vec<(&str, &str)> = RULES
            .iter()
            .map(|r| (&r.code[3..], r.severity.label()))
            .collect();
        assert_eq!(documented, registered);
    }
}

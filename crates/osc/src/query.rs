//! Parsing of VRChat's per-avatar **OSC config JSON** and of live OSCQuery node trees.
//!
//! When VRChat loads an avatar it writes a JSON file to
//! `…/VRChat/VRChat/OSC/<usr_id>/Avatars/<avtr_id>.json` describing every parameter the avatar
//! exposes over OSC — its full address, its OSC type tag, and whether the game reads/writes it.
//! Parsing that file lets a daemon know an avatar's parameter schema **offline**, without probing
//! the live OSCQuery HTTP endpoint ([`crate::discover`] does that).
//!
//! The file lists `parameters`, each with an `input` (address and type VRChat accepts) and/or an
//! `output` (address and type it sends). Both can be edited by the user.
//!
//! The live endpoint serves an OSCQuery node tree instead, and [`AvatarConfig`] reads that too. Each
//! node may carry `FULL_PATH`, `TYPE` (an OSC type-tag string like `"f"`), `ACCESS` (a bitmask:
//! 1 = read, 2 = write, 3 = read/write), `VALUE` (the current values), and further `CONTENTS`. The
//! parameters we care about are the leaves under `/avatar/parameters`.
//!
//! References: <https://docs.vrchat.com/docs/osc-avatar-parameters>,
//! <https://github.com/Vidvox/OSCQueryProposal>.

use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Read/write access a node declares, mirroring OSCQuery's `ACCESS` bitmask
/// (1 = read-only, 2 = write-only, 3 = read/write, 0 = no value / container).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    None,
    Read,
    Write,
    ReadWrite,
}

impl Access {
    fn from_bits(bits: u8) -> Access {
        match bits & 0b11 {
            0 => Access::None,
            1 => Access::Read,
            2 => Access::Write,
            _ => Access::ReadWrite,
        }
    }

    /// Whether VRChat will *send* this parameter's value to us (the daemon can read it).
    pub fn is_readable(self) -> bool {
        matches!(self, Access::Read | Access::ReadWrite)
    }

    /// Whether VRChat will *accept* our writes to this parameter.
    pub fn is_writable(self) -> bool {
        matches!(self, Access::Write | Access::ReadWrite)
    }
}

/// A current value carried by a node of a live OSCQuery tree.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum OscValue {
    Bool(bool),
    Int(i32),
    Float(f32),
    String(String),
}

impl OscValue {
    /// Read `value` as the type `tag` declares; `None` if it is something else.
    fn typed(tag: char, value: &Value) -> Option<OscValue> {
        Some(match tag {
            // Either bool tag declares a bool; the value says which.
            'T' | 'F' => OscValue::Bool(value.as_bool()?),
            'i' => OscValue::Int(value.as_i64()?.try_into().ok()?),
            'f' | 'd' => OscValue::Float(value.as_f64()? as f32),
            's' => OscValue::String(value.as_str()?.to_string()),
            _ => return None,
        })
    }
}

/// One avatar parameter, from a config file or flattened out of an OSCQuery node tree.
#[derive(Debug, Clone, PartialEq)]
pub struct AvatarParam {
    /// Full OSC address, e.g. `/avatar/parameters/VRCEmote`.
    pub full_path: String,
    /// The parameter name: as listed in a config file, or the bit after `/avatar/parameters/` of a
    /// tree node (`None` for a node that is not a parameter).
    pub name: Option<String>,
    /// OSC type tag string: `"f"`, `"i"`, `"T"`/`"F"` (bool), etc. Empty for containers.
    pub type_tag: String,
    /// Declared read/write access.
    pub access: Access,
    /// The current value, one entry per type tag. Empty in a config file, and when a node reports
    /// none or one that does not match its type.
    pub value: Vec<OscValue>,
}

impl AvatarParam {
    /// Whether this leaf is an `/avatar/parameters/<Name>` entry (vs. a structural container or a
    /// non-parameter node such as `/avatar/change`).
    pub fn is_avatar_parameter(&self) -> bool {
        self.name.is_some()
    }
}

/// An avatar's full OSC parameter schema, parsed from its OSC config JSON.
#[derive(Debug, Clone, PartialEq)]
pub struct AvatarConfig {
    /// The avatar's name (`name` at the root; empty if there is none).
    pub name: String,
    /// The listed parameters in file order, or every value-bearing leaf of a tree. A parameter whose
    /// input and output were edited to differ is listed once for each.
    pub params: Vec<AvatarParam>,
}

impl AvatarConfig {
    /// Parse from the JSON text of an avatar OSC config file, or of an OSCQuery node tree.
    pub fn from_json(text: &str) -> Result<AvatarConfig> {
        let root: Root =
            serde_json::from_str(strip_bom(text)).context("parsing avatar OSC config JSON")?;
        let mut params = Vec::new();
        for p in root.parameters {
            p.collect(&mut params);
        }
        collect(&root.node, &mut params);
        Ok(AvatarConfig {
            name: root.name.unwrap_or_default(),
            params,
        })
    }

    /// Read and parse an avatar OSC config file from disk.
    pub fn from_path(path: impl AsRef<Path>) -> Result<AvatarConfig> {
        let path = path.as_ref();
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading avatar OSC config {}", path.display()))?;
        AvatarConfig::from_json(&text)
    }

    /// Look up a parameter by its name.
    pub fn param(&self, name: &str) -> Option<&AvatarParam> {
        self.params.iter().find(|p| p.name.as_deref() == Some(name))
    }

    /// Just the `/avatar/parameters/*` leaves (filtering out containers and `/avatar/change`).
    pub fn avatar_parameters(&self) -> impl Iterator<Item = &AvatarParam> {
        self.params.iter().filter(|p| p.is_avatar_parameter())
    }
}

/// VRChat writes its config files with a UTF-8 byte order mark, which JSON does not allow.
pub(crate) fn strip_bom(text: &str) -> &str {
    text.strip_prefix('\u{feff}').unwrap_or(text)
}

/// Flatten the JSON of a live OSCQuery node tree into its value-bearing nodes.
pub fn parse_tree(text: &str) -> Result<Vec<AvatarParam>> {
    let root: Node = serde_json::from_str(strip_bom(text)).context("parsing OSCQuery node tree")?;
    let mut params = Vec::new();
    collect(&root, &mut params);
    Ok(params)
}

/// The top level of either format.
#[derive(Debug, Deserialize)]
struct Root {
    name: Option<String>,
    #[serde(default)]
    parameters: Vec<ConfigParam>,
    #[serde(flatten)]
    node: Node,
}

/// One `parameters` entry of a config file.
#[derive(Debug, Deserialize)]
struct ConfigParam {
    name: String,
    input: Option<ConfigEndpoint>,
    output: Option<ConfigEndpoint>,
}

#[derive(Debug, PartialEq, Deserialize)]
struct ConfigEndpoint {
    address: String,
    #[serde(rename = "type")]
    kind: String,
}

impl ConfigParam {
    fn collect(self, out: &mut Vec<AvatarParam>) {
        let mut push = |endpoint: ConfigEndpoint, access| {
            // Spelled "Bool" and "bool" in VRChat's own documentation.
            let type_tag = match endpoint.kind.to_ascii_lowercase().as_str() {
                "bool" => "T".to_string(),
                "int" => "i".to_string(),
                "float" => "f".to_string(),
                _ => endpoint.kind,
            };
            out.push(AvatarParam {
                full_path: endpoint.address,
                name: Some(self.name.clone()),
                type_tag,
                access,
                value: Vec::new(),
            });
        };
        match (self.input, self.output) {
            (Some(input), Some(output)) if input == output => push(input, Access::ReadWrite),
            (input, output) => {
                if let Some(input) = input {
                    push(input, Access::Write);
                }
                if let Some(output) = output {
                    push(output, Access::Read);
                }
            }
        }
    }
}

/// Raw OSCQuery node as it appears in the JSON. Field names are SCREAMING_SNAKE_CASE there;
/// `serde(rename)` maps them.
#[derive(Debug, Deserialize)]
struct Node {
    #[serde(rename = "FULL_PATH")]
    full_path: Option<String>,
    #[serde(rename = "TYPE")]
    type_tag: Option<String>,
    #[serde(rename = "ACCESS")]
    access: Option<u8>,
    #[serde(rename = "CONTENTS")]
    contents: Option<std::collections::BTreeMap<String, Node>>,
    #[serde(rename = "VALUE")]
    value: Option<Value>,
}

impl Node {
    /// The current value, if it matches the declared type.
    fn values(&self, type_tag: &str) -> Vec<OscValue> {
        // One entry per type tag; some servers leave the array out for a single value.
        let values = match &self.value {
            Some(Value::Array(values)) => &values[..],
            Some(value) => std::slice::from_ref(value),
            None => return Vec::new(),
        };
        if values.len() != type_tag.chars().count() {
            return Vec::new();
        }
        let typed = type_tag.chars().zip(values);
        let typed: Option<Vec<OscValue>> = typed.map(|(t, v)| OscValue::typed(t, v)).collect();
        typed.unwrap_or_default()
    }
}

/// The address prefix avatar parameters live under in the config tree.
const PARAM_PREFIX: &str = "/avatar/parameters/";

/// Depth-first flatten: emit a leaf for any node that declares a `TYPE` (i.e. carries a value), and
/// recurse into `CONTENTS`. Container-only nodes (no `TYPE`) are skipped as parameters but still
/// walked. `BTreeMap` gives a stable (alphabetical) order so output is deterministic.
fn collect(node: &Node, out: &mut Vec<AvatarParam>) {
    if let (Some(full_path), Some(type_tag)) = (&node.full_path, &node.type_tag) {
        let name = full_path
            .strip_prefix(PARAM_PREFIX)
            .map(str::to_string)
            .filter(|n| !n.is_empty());
        out.push(AvatarParam {
            full_path: full_path.clone(),
            name,
            type_tag: type_tag.clone(),
            access: Access::from_bits(node.access.unwrap_or(0)),
            value: node.values(type_tag),
        });
    }
    if let Some(contents) = &node.contents {
        for child in contents.values() {
            collect(child, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What VRChat writes to disk, byte order mark included. `Face` has an edited output, as in
    /// VRChat's documentation.
    const CONFIG_FILE: &str =
        "\u{feff}{\r\n  \"id\": \"avtr_0\", \"name\": \"Avatar\", \"hash\": -2093, \"parameters\": [
        {\"name\": \"Hat\",
         \"input\": {\"address\": \"/avatar/parameters/Hat\", \"type\": \"Bool\"},
         \"output\": {\"address\": \"/avatar/parameters/Hat\", \"type\": \"Bool\"}},
        {\"name\": \"Face\",
         \"input\": {\"address\": \"/avatar/parameters/Face\", \"type\": \"Int\"},
         \"output\": {\"address\": \"/ableton/trackselect\", \"type\": \"Float\"}},
        {\"name\": \"VelocityZ\",
         \"output\": {\"address\": \"/avatar/parameters/VelocityZ\", \"type\": \"Float\"}}]}";

    #[test]
    fn reads_the_file_vrchat_writes() {
        let cfg = AvatarConfig::from_json(CONFIG_FILE).unwrap();
        assert_eq!(cfg.name, "Avatar");
        let got: Vec<_> = cfg
            .avatar_parameters()
            .map(|p| (p.full_path.as_str(), p.type_tag.as_str(), p.access))
            .collect();
        assert_eq!(
            got,
            [
                ("/avatar/parameters/Hat", "T", Access::ReadWrite),
                ("/avatar/parameters/Face", "i", Access::Write),
                ("/ableton/trackselect", "f", Access::Read),
                ("/avatar/parameters/VelocityZ", "f", Access::Read),
            ]
        );
        assert_eq!(cfg.params[2].name.as_deref(), Some("Face"));
    }

    #[test]
    fn tree_values_are_typed_by_their_tag() {
        let value = |tag: &str, value: &str| {
            let node = format!(r#"{{"FULL_PATH":"/x","TYPE":"{tag}","VALUE":{value}}}"#);
            parse_tree(&node).unwrap().remove(0).value
        };
        assert_eq!(value("T", "[false]"), [OscValue::Bool(false)]);
        assert_eq!(value("i", "[7]"), [OscValue::Int(7)]);
        assert_eq!(value("f", "[1]"), [OscValue::Float(1.0)]);
        assert_eq!(value("f", "0.5"), [OscValue::Float(0.5)]);
        assert_eq!(value("s", r#"["a"]"#), [OscValue::String("a".into())]);
        assert_eq!(value("ff", "[1,2]").len(), 2);
        // Missing or contradicting its type.
        for (tag, v) in [
            ("i", "null"),
            ("i", "[4294967296]"),
            ("ff", "[1]"),
            ("s", "[{}]"),
        ] {
            assert!(value(tag, v).is_empty(), "{tag} {v}");
        }
    }

    /// A trimmed OSCQuery node tree as the live endpoint serves it: a root container → `avatar` →
    /// `change` (string) + `parameters` container → three typed leaves.
    const SAMPLE: &str = r#"{
        "name": "TestAvatar",
        "FULL_PATH": "/",
        "ACCESS": 0,
        "CONTENTS": {
            "avatar": {
                "FULL_PATH": "/avatar",
                "ACCESS": 0,
                "CONTENTS": {
                    "change": {
                        "FULL_PATH": "/avatar/change",
                        "TYPE": "s",
                        "ACCESS": 1,
                        "VALUE": ["avtr_0000"]
                    },
                    "parameters": {
                        "FULL_PATH": "/avatar/parameters",
                        "ACCESS": 0,
                        "CONTENTS": {
                            "VRCEmote": {
                                "FULL_PATH": "/avatar/parameters/VRCEmote",
                                "TYPE": "i",
                                "ACCESS": 3,
                                "VALUE": [0]
                            },
                            "GestureLeftWeight": {
                                "FULL_PATH": "/avatar/parameters/GestureLeftWeight",
                                "TYPE": "f",
                                "ACCESS": 1,
                                "VALUE": [0.0]
                            },
                            "Grounded": {
                                "FULL_PATH": "/avatar/parameters/Grounded",
                                "TYPE": "T",
                                "ACCESS": 1,
                                "VALUE": [true]
                            }
                        }
                    }
                }
            }
        }
    }"#;

    #[test]
    fn parses_name_and_param_count() {
        let cfg = AvatarConfig::from_json(SAMPLE).unwrap();
        assert_eq!(cfg.name, "TestAvatar");
        // change + 3 parameter leaves carry a TYPE; containers don't.
        assert_eq!(cfg.params.len(), 4);
        assert_eq!(cfg.avatar_parameters().count(), 3);
    }

    #[test]
    fn resolves_param_types_and_access() {
        let cfg = AvatarConfig::from_json(SAMPLE).unwrap();
        let emote = cfg.param("VRCEmote").unwrap();
        assert_eq!(emote.full_path, "/avatar/parameters/VRCEmote");
        assert_eq!(emote.type_tag, "i");
        assert_eq!(emote.access, Access::ReadWrite);
        assert!(emote.access.is_readable() && emote.access.is_writable());

        let weight = cfg.param("GestureLeftWeight").unwrap();
        assert_eq!(weight.type_tag, "f");
        assert_eq!(weight.access, Access::Read);
        assert!(weight.access.is_readable() && !weight.access.is_writable());
    }

    #[test]
    fn change_node_is_not_an_avatar_parameter() {
        let cfg = AvatarConfig::from_json(SAMPLE).unwrap();
        let change = cfg
            .params
            .iter()
            .find(|p| p.full_path == "/avatar/change")
            .unwrap();
        assert!(change.name.is_none());
        assert!(!change.is_avatar_parameter());
        assert!(cfg.param("change").is_none());
    }

    #[test]
    fn access_bitmask_decodes() {
        assert_eq!(Access::from_bits(0), Access::None);
        assert_eq!(Access::from_bits(1), Access::Read);
        assert_eq!(Access::from_bits(2), Access::Write);
        assert_eq!(Access::from_bits(3), Access::ReadWrite);
    }

    #[test]
    fn malformed_json_errors() {
        assert!(AvatarConfig::from_json("{ not json").is_err());
    }

    #[test]
    fn empty_tree_yields_no_params() {
        let cfg = AvatarConfig::from_json(r#"{"name":"X","FULL_PATH":"/","ACCESS":0}"#).unwrap();
        assert_eq!(cfg.name, "X");
        assert!(cfg.params.is_empty());
    }
}

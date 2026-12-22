//! `avatar asset list|get|set` — look inside a Unity YAML asset and surgically edit a value in it,
//! preserving fileIDs, GUID references, key order, and formatting byte-for-byte everywhere the edit
//! doesn't touch. `list` and `get` are read-only and share `set`'s document/path addressing.
//!
//! `set` is the *modify* counterpart to `lint`/`stats`/`describe` (which only read): an agent can
//! diagnose a problem, then apply the fix to the existing asset without re-emitting (and churning)
//! the whole file. Writes go through the shared [`WriteGuard`](crate::cmd::WriteGuard) — by default
//! the edited asset is printed to stdout (a pure preview); `-o <file>` writes it (refusing to
//! clobber without `--force`), and `--dry-run` reports without touching the filesystem.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use avatar_unity_yaml::{EditableUnityFile, Scalar, Seg, ValueKind, parse_path};
use clap::{Args, Subcommand};
use serde_json::json;

use crate::cmd::{WriteGuard, write_out_guarded};

#[derive(Subcommand, Debug)]
pub enum AssetCommand {
    /// List the documents in a Unity YAML asset: fileID, class id, type, name.
    List(ListArgs),
    /// Print the value at a path inside a Unity YAML asset (same addressing as `set`).
    Get(GetArgs),
    /// Set a scalar value (or re-target a reference) at a path inside a Unity YAML asset.
    Set(SetArgs),
}

#[derive(Args, Debug)]
pub struct ListArgs {
    /// The Unity YAML asset to read.
    file: PathBuf,
    /// Print a machine-readable JSON report.
    #[arg(long)]
    json: bool,
}

#[derive(Args, Debug)]
pub struct GetArgs {
    /// The Unity YAML asset to read.
    file: PathBuf,
    /// Select the document by its `&fileID` anchor (see `avatar asset list`). Optional when the
    /// file has exactly one document.
    #[arg(long, value_name = "FILEID", allow_negative_numbers = true)]
    doc: Option<i64>,
    /// Path to the value, as for `avatar asset set`; it may also name a whole list, list element
    /// or nested block. Omit it to print the whole document body.
    #[arg(long)]
    path: Option<String>,
    /// Print a machine-readable JSON report (kind, unquoted scalar value, raw text).
    #[arg(long)]
    json: bool,
}

#[derive(Args, Debug)]
pub struct SetArgs {
    /// The Unity YAML asset to edit (`.asset`, `.controller`, `.prefab`, `.anim`, `.unity`).
    file: PathBuf,
    /// Select the document to edit by its `&fileID` anchor. Optional when the file has exactly one
    /// document.
    #[arg(long, value_name = "FILEID", allow_negative_numbers = true)]
    doc: Option<i64>,
    /// Path to the value, `/`-separated. Keys descend into mappings; a numeric segment indexes a
    /// sequence; a final segment may name a subfield of an inline reference. Examples:
    /// `m_Name`, `parameters/0/saved`, `m_Script/guid`.
    #[arg(long)]
    path: String,
    /// The new scalar value, written exactly as typed (quoted only where YAML needs it), except that
    /// `true`/`false` over a `0`/`1` is stored as `1`/`0`. Mutually exclusive with `--ref`. Pass
    /// `--type` to choose the conversion yourself.
    #[arg(
        long,
        value_name = "VALUE",
        conflicts_with = "ref_file_id",
        allow_hyphen_values = true
    )]
    value: Option<String>,
    /// Convert `--value` to how Unity stores this type (`true` -> `1`, `1.0` -> `1`). A `guid` is
    /// always written as typed.
    #[arg(long = "type", value_enum)]
    value_type: Option<ScalarType>,
    /// Re-target the reference at `--path`: its new `fileID`. Combine with `--ref-guid`/`--ref-type`
    /// for a cross-asset reference; omit them for a local `{fileID: N}` reference.
    #[arg(long = "ref", value_name = "FILEID", allow_negative_numbers = true)]
    ref_file_id: Option<i64>,
    /// The GUID for a `--ref` cross-asset reference.
    #[arg(long, requires = "ref_file_id")]
    ref_guid: Option<String>,
    /// The Unity asset `type` for a `--ref` cross-asset reference (2 = imported asset, 3 = script).
    #[arg(long, requires = "ref_guid", default_value_t = 2)]
    ref_type: i64,
    /// Write the edited asset here instead of stdout. Pass the input path (with `--force`) to edit
    /// in place.
    #[arg(short, long)]
    output: Option<PathBuf>,
    /// Print a machine-readable JSON report (path, selected doc, the edit, the edited text) instead
    /// of the raw asset. `-o` still controls where the asset is written.
    #[arg(long)]
    json: bool,
    #[command(flatten)]
    guard: WriteGuard,
}

#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq)]
pub enum ScalarType {
    Int,
    Float,
    Bool,
    String,
}

/// Run one of the `avatar asset` actions.
pub fn run(command: &AssetCommand) -> Result<()> {
    match command {
        AssetCommand::List(args) => list(args),
        AssetCommand::Get(args) => get(args),
        AssetCommand::Set(args) => set(args),
    }
}

fn load(path: &Path) -> Result<EditableUnityFile> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    EditableUnityFile::parse(&text)
        .with_context(|| format!("parsing {} as Unity YAML", path.display()))
}

/// Resolve `--doc` to a document index; optional when there is only one document.
fn select_doc(file: &EditableUnityFile, doc: Option<i64>, path: &Path) -> Result<usize> {
    if let Some(file_id) = doc {
        return file
            .doc_by_file_id(file_id)
            .with_context(|| format!("no document with fileID {file_id} in {}", path.display()));
    }
    if file.documents().len() != 1 {
        bail!(
            "{} has {} documents; pass --doc <fileID> to choose one ({})",
            path.display(),
            file.documents().len(),
            file.documents()
                .iter()
                .map(|d| d.file_id.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    Ok(0)
}

fn list(args: &ListArgs) -> Result<()> {
    let file = load(&args.file)?;
    let name_of = |doc: usize| {
        file.get(doc, &parse_path("m_Name"))
            .ok()
            .and_then(|v| v.scalar())
            .filter(|n| !n.is_empty())
    };
    if args.json {
        let docs: Vec<_> = file
            .documents()
            .iter()
            .enumerate()
            .map(|(i, d)| {
                json!({
                    "file_id": d.file_id,
                    "class_id": d.class_id,
                    "type": d.type_name,
                    "name": name_of(i),
                    "stripped": d.stripped,
                })
            })
            .collect();
        let report = json!({
            "kind": "asset-list",
            "file": args.file.display().to_string(),
            "documents": docs,
        });
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    println!("{:>20}  {:>5}  {:<28}  NAME", "FILEID", "CLASS", "TYPE");
    for (i, d) in file.documents().iter().enumerate() {
        let stripped = if d.stripped { " (stripped)" } else { "" };
        let line = format!(
            "{:>20}  {:>5}  {:<28}  {}",
            d.file_id,
            d.class_id,
            format!("{}{stripped}", d.type_name),
            name_of(i).unwrap_or_default()
        );
        println!("{}", line.trim_end());
    }
    Ok(())
}

fn get(args: &GetArgs) -> Result<()> {
    let file = load(&args.file)?;
    let doc = select_doc(&file, args.doc, &args.file)?;
    let value = file.get(doc, &parse_path(args.path.as_deref().unwrap_or_default()))?;
    let scalar = value.scalar();
    if args.json {
        let report = json!({
            "kind": "asset-get",
            "file": args.file.display().to_string(),
            "doc_file_id": file.documents()[doc].file_id,
            "path": args.path,
            "value_kind": value.kind.as_str(),
            "value": scalar,
            "raw": value.raw,
        });
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!("{}", scalar.unwrap_or(value.raw));
    }
    Ok(())
}

fn set(args: &SetArgs) -> Result<()> {
    let mut file = load(&args.file)?;
    let doc = select_doc(&file, args.doc, &args.file)?;
    let doc_file_id = file.documents()[doc].file_id;
    let path = parse_path(&args.path);
    if path.is_empty() {
        bail!("--path is empty");
    }

    // Apply the edit: a reference re-target, or a scalar set.
    let edit_summary = if let Some(ref_id) = args.ref_file_id {
        file.set_reference(doc, &path, ref_id, args.ref_guid.as_deref(), args.ref_type)?;
        match &args.ref_guid {
            Some(g) => format!(
                "reference -> {{fileID: {ref_id}, guid: {g}, type: {}}}",
                args.ref_type
            ),
            None => format!("reference -> {{fileID: {ref_id}}}"),
        }
    } else {
        let raw = args
            .value
            .as_deref()
            .context("provide --value <VALUE> (a scalar) or --ref <FILEID> (a reference)")?;
        let is_guid = matches!(path.last(), Some(Seg::Key(k)) if k == "guid");
        let mut value_type = args.value_type.filter(|_| !is_guid);
        if value_type.is_none() && matches!(raw, "true" | "false") {
            // Unity stores booleans as 1/0, so over a 0/1 the literal word is almost surely wrong.
            let current = file.get(doc, &path)?;
            if current.kind == ValueKind::Scalar && matches!(current.raw.as_str(), "0" | "1") {
                value_type = Some(ScalarType::Bool);
                eprintln!(
                    "note: storing `{raw}` the way Unity does, as {}; pass --type string for the word",
                    u8::from(raw == "true")
                );
            }
        }
        let scalar = make_scalar(raw, value_type)?;
        file.set_scalar(doc, &path, scalar)?;
        format!("scalar -> {raw}")
    };

    let edited = file.into_string();
    let wrote = if args.output.is_some() || !args.json {
        write_out_guarded(args.output.as_deref(), &edited, args.guard)?
    } else {
        false
    };

    if args.json {
        let report = json!({
            "kind": "asset-set",
            "file": args.file.display().to_string(),
            "doc_file_id": doc_file_id,
            "path": args.path,
            "edit": edit_summary,
            "output": args.output.as_ref().map(|p| p.display().to_string()),
            "written": wrote,
            "asset": edited,
        });
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else if wrote {
        // The asset was written to a file; report the edit on stderr so a piped asset stays clean.
        eprintln!(
            "edited {} (doc {doc_file_id}, {}): {edit_summary}",
            args.file.display(),
            args.path
        );
    }

    Ok(())
}

/// Build a [`Scalar`] from the raw string and an optional explicit type. Without a type the text is
/// written as given: a number that would render differently (`007`, `1e3`, an all-digit guid) must not
/// be reinterpreted, and one that renders identically is the same text either way.
fn make_scalar(raw: &str, ty: Option<ScalarType>) -> Result<Scalar<'_>> {
    Ok(match ty {
        Some(ScalarType::Int) => Scalar::Int(
            raw.parse()
                .with_context(|| format!("'{raw}' is not an integer"))?,
        ),
        Some(ScalarType::Float) => Scalar::Float(
            raw.parse()
                .with_context(|| format!("'{raw}' is not a number"))?,
        ),
        Some(ScalarType::Bool) => Scalar::Bool(
            crate::cmd::parse_bool(raw).context("--type bool needs a boolean --value")?,
        ),
        Some(ScalarType::String) | None => Scalar::Str(raw),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Command;
    use crate::cmd::testutil::{TempDir, parse};

    const ASSET: &str = "\
%YAML 1.1
%TAG !u! tag:unity3d.com,2011:
--- !u!137 &100
SkinnedMeshRenderer:
  m_Name: Body
  m_Mesh: {fileID: 4300000, guid: abcdef0123456789abcdef0123456789,
    type: 3}
  m_Enabled: 1
";

    fn run(args: &[&str]) -> Result<()> {
        let Command::Asset(command) = parse(args) else {
            unreachable!()
        };
        super::run(&command)
    }

    /// Run `asset set` in place on `ASSET` and return the edited text.
    fn edit(path: &str, extra: &[&str]) -> Result<String> {
        let dir = TempDir::new();
        let f = dir.file("a.asset", ASSET);
        let mut args = vec!["asset", "set", &f, "--path", path, "-o", &f, "--force"];
        args.extend(extra);
        run(&args)?;
        Ok(std::fs::read_to_string(&f)?)
    }

    #[test]
    fn guids_are_written_verbatim() {
        for guid in [
            "0000000000000000e000000000000000",
            "12345678901234567890123456789012",
            "00000000000000000000000000000007",
        ] {
            let out = edit("m_Mesh/guid", &["--value", guid]).unwrap();
            assert!(
                out.contains(&format!("guid: {guid},\n    type: 3}}")),
                "{out}"
            );
        }
    }

    #[test]
    fn inferred_values_are_written_as_typed() {
        for v in [
            "On", "007", "1e3", "1.50", "+5", "nan", "yes", "0.25", "-3", "12",
        ] {
            let out = edit("m_Name", &["--value", v]).unwrap();
            assert!(out.contains(&format!("  m_Name: {v}\n")), "{v}: {out}");
        }
        // An explicit type still converts.
        let out = edit("m_Enabled", &["--value", "off", "--type", "bool"]).unwrap();
        assert!(out.contains("  m_Enabled: 0\n"));
        assert!(edit("m_Enabled", &["--value", "nan", "--type", "float"]).is_err());
    }

    #[test]
    fn true_over_a_zero_or_one_is_stored_as_unity_stores_it() {
        let set = |path, extra: &[&str]| edit(path, extra).unwrap();
        assert!(set("m_Enabled", &["--value", "false"]).contains("  m_Enabled: 0\n"));
        // A text field keeps the word, and an explicit type always wins.
        assert!(set("m_Name", &["--value", "true"]).contains("  m_Name: true\n"));
        let word = set("m_Enabled", &["--value", "true", "--type", "string"]);
        assert!(word.contains("  m_Enabled: true\n"));
    }

    #[test]
    fn list_and_get_accept_what_set_does_and_leave_the_file_alone() {
        let dir = TempDir::new();
        let f = dir.file("a.asset", ASSET);
        run(&["asset", "list", &f]).unwrap();
        run(&["asset", "list", &f, "--json"]).unwrap();
        for path in ["m_Name", "m_Mesh", "m_Mesh/guid"] {
            run(&["asset", "get", &f, "--path", path]).unwrap();
            run(&["asset", "get", &f, "--doc", "100", "--path", path, "--json"]).unwrap();
        }
        run(&["asset", "get", &f]).unwrap();
        assert!(run(&["asset", "get", &f, "--path", "m_Nope"]).is_err());
        assert!(run(&["asset", "get", &f, "--doc", "5"]).is_err());
        assert_eq!(std::fs::read_to_string(&f).unwrap(), ASSET);
        assert_eq!(dir.entries(), ["a.asset"]);
    }
}

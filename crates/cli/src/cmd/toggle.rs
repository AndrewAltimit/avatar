//! `avatar toggle` — generate a complete, self-consistent toggle bundle: On/Off `.anim` clips,
//! a two-state FX `.controller`, a `VRCExpressionParameters` asset, a `VRCExpressionsMenu` asset,
//! and `.meta` sidecars pinning the GUIDs the bundle's cross-references use.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use avatar_anim_gen::{ToggleSpec, ToggleTarget, generate_toggle, validate_bundle_name};
use clap::Args;
use serde_json::json;

use crate::cmd::{WriteGuard, write_files_guarded};

#[derive(Args, Debug)]
pub struct ToggleArgs {
    /// Bundle name — seeds every file name, fileID range, and pinned GUID (e.g. `Hat`). Must be
    /// usable in a file name; `--menu-label` and `--param` may be any text.
    #[arg(long)]
    name: String,
    /// A GameObject to toggle, by hierarchy path (e.g. `Armature/Head/Hat`). Repeatable.
    #[arg(long = "toggle", value_name = "PATH")]
    toggles: Vec<String>,
    /// A blendshape to drive as `PATH:SHAPE:VALUE` (VALUE when on, 0 when off). Repeatable.
    #[arg(long = "blendshape", value_name = "PATH:SHAPE:VALUE")]
    blendshapes: Vec<String>,
    /// The Bool animator + expression parameter (defaults to the bundle name).
    #[arg(long)]
    param: Option<String>,
    /// Label on the generated menu control (defaults to the bundle name).
    #[arg(long)]
    menu_label: Option<String>,
    /// Don't persist the parameter across avatar loads (`saved: 0`).
    #[arg(long)]
    unsaved: bool,
    /// Start toggled on: the parameter defaults to 1 and the On state is the layer default.
    #[arg(long)]
    default_on: bool,
    /// Directory to write the bundle into (created if missing). Required unless --json/--dry-run.
    #[arg(short, long, value_name = "DIR")]
    output: Option<PathBuf>,
    /// Print a machine-readable JSON report (files, GUIDs, wiring note, contents) on stdout.
    /// With no `-o`, the bundle exists only inside the report.
    #[arg(long)]
    json: bool,
    #[command(flatten)]
    guard: WriteGuard,
}

pub fn toggle(args: &ToggleArgs) -> Result<()> {
    if let Err(e) = validate_bundle_name(&args.name) {
        bail!("--name: {e} (use --param / --menu-label for the in-game names)");
    }
    let mut targets: Vec<ToggleTarget> = args
        .toggles
        .iter()
        .map(|path| ToggleTarget::GameObject { path: path.clone() })
        .collect();
    for spec in &args.blendshapes {
        let (path, shape, on_value) = super::anim_gen::parse_blendshape_spec(spec)?;
        targets.push(ToggleTarget::Blendshape {
            path,
            shape,
            on_value,
        });
    }
    if targets.is_empty() {
        bail!(
            "nothing to toggle: pass at least one --toggle PATH or --blendshape PATH:SHAPE:VALUE"
        );
    }
    if args.output.is_none() && !args.json && !args.guard.dry_run {
        bail!(
            "a toggle bundle is multiple files: pass -o DIR to write it, --json to embed it in a \
             report, or --dry-run to preview"
        );
    }

    let spec = ToggleSpec {
        name: args.name.clone(),
        parameter: args.param.clone().unwrap_or_else(|| args.name.clone()),
        targets,
        saved: !args.unsaved,
        default_on: args.default_on,
        menu_label: args.menu_label.clone().unwrap_or_else(|| args.name.clone()),
    };
    let bundle = generate_toggle(&spec);

    let mut written = Vec::new();
    if let Some(dir) = &args.output {
        if !args.guard.dry_run {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("creating output directory {}", dir.display()))?;
        }
        // Refuse-before-write across the whole bundle: either every file lands or none does.
        let paths: Vec<PathBuf> = bundle
            .files
            .iter()
            .map(|f| dir.join(&f.file_name))
            .collect();
        let files: Vec<(&Path, &str)> = paths
            .iter()
            .zip(&bundle.files)
            .map(|(p, f)| (p.as_path(), f.content.as_str()))
            .collect();
        if write_files_guarded(&files, args.guard)? {
            written.extend(paths.iter().map(|p| p.display().to_string()));
        }
    } else if args.guard.dry_run && !args.json {
        for f in &bundle.files {
            eprintln!(
                "dry run: would emit {} ({} byte(s))",
                f.file_name,
                f.content.len()
            );
        }
    }

    if args.json {
        let report = json!({
            "kind": "toggle",
            "name": args.name,
            "parameter": bundle.parameter,
            "sync_bits": bundle.sync_bits,
            "controller_guid": bundle.controller_guid,
            "params_guid": bundle.params_guid,
            "menu_guid": bundle.menu_guid,
            "wiring_note": bundle.wiring_note,
            "output": args.output.as_ref().map(|p| p.display().to_string()),
            "written": written,
            "files": bundle.files,
        });
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        eprintln!("note: {}", bundle.wiring_note);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::Command;
    use crate::cmd::testutil::{TempDir, parse};

    fn run(name: &str, extra: &[&str]) -> anyhow::Result<()> {
        let mut args = vec!["toggle", "--name", name, "--toggle", "Armature/Hat"];
        args.extend(extra);
        let Command::Toggle(a) = parse(&args) else {
            unreachable!()
        };
        super::toggle(&a)
    }

    #[test]
    fn names_that_are_not_file_names_are_refused_before_writing() {
        let dir = TempDir::new();
        let out = dir.path().join("bundle");
        for name in [
            "Hat: red", "a<b", "a>b", "a\"b", "a/b", "a\\b", "a|b", "a?b", "a*b", "a\tb", "Hat.",
            "Hat ", "CON", "nul", "Com1", "LPT9.x", "aux .y", "",
        ] {
            let e = run(name, &["-o", out.to_str().unwrap()]).expect_err(name);
            assert!(e.to_string().contains("--name"), "{name:?}: {e}");
            assert!(!out.exists(), "{name:?} wrote something");
        }
    }

    #[test]
    fn ordinary_names_and_awkward_labels_are_accepted() {
        let dir = TempDir::new();
        for name in ["Hat #1", "Console", "COM10", "v1.2", "\u{5e3d}\u{5b50}"] {
            let out = dir.path().join(name);
            run(
                name,
                &["-o", out.to_str().unwrap(), "--menu-label", "Hat: red"],
            )
            .unwrap();
            assert_eq!(std::fs::read_dir(&out).unwrap().count(), 10);
        }
    }
}

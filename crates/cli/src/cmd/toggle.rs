//! `avatar toggle` — generate a complete, self-consistent toggle bundle: On/Off `.anim` clips,
//! a two-state FX `.controller`, a `VRCExpressionParameters` asset, a `VRCExpressionsMenu` asset,
//! and `.meta` sidecars pinning the GUIDs the bundle's cross-references use. With `--controller` the
//! toggle goes into the assets the avatar already has instead, and only the two clips are new files.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use avatar_anim_gen::{
    MenuControlSpec, ToggleHost, ToggleSpec, ToggleTarget, generate_toggle, graft_menu_control,
    graft_toggle, validate_bundle_name,
};
use clap::Args;
use serde_json::json;

use crate::cmd::{WriteGuard, same_file, write_files_guarded};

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
    /// Add the toggle to this existing FX `.controller` instead of generating a separate bundle: a
    /// new layer and Bool parameter, plus the two clips. Edited in place, and only with `--force`;
    /// without it the command checks everything and reports what it would do.
    #[arg(long, value_name = "FILE")]
    controller: Option<PathBuf>,
    /// With `--controller`: the avatar's `VRCExpressionParameters` asset to declare the parameter in.
    #[arg(long, value_name = "FILE", requires = "controller")]
    parameters: Option<PathBuf>,
    /// With `--controller`: the `VRCExpressionsMenu` asset (or sub-menu) to add the control to.
    #[arg(long, value_name = "FILE", requires = "controller")]
    menu: Option<PathBuf>,
    /// With `--controller`: Write Defaults on the new states. `auto` does what most of the
    /// controller's states do, since mixing them breaks avatars.
    #[arg(long, value_enum, default_value = "auto", requires = "controller")]
    write_defaults: WriteDefaults,
    /// Directory to write the bundle into (created if missing). Required unless --json/--dry-run.
    /// With `--controller`, where the two clips go (default: next to the controller).
    #[arg(short, long, value_name = "DIR")]
    output: Option<PathBuf>,
    /// Print a machine-readable JSON report (files, GUIDs, wiring note, contents) on stdout.
    /// With no `-o`, the bundle exists only inside the report.
    #[arg(long)]
    json: bool,
    #[command(flatten)]
    guard: WriteGuard,
}

#[derive(clap::ValueEnum, Clone, Copy, Debug)]
enum WriteDefaults {
    Auto,
    On,
    Off,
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
    let spec = ToggleSpec {
        name: args.name.clone(),
        parameter: args.param.clone().unwrap_or_else(|| args.name.clone()),
        targets,
        saved: !args.unsaved,
        default_on: args.default_on,
        menu_label: args.menu_label.clone().unwrap_or_else(|| args.name.clone()),
    };
    if let Some(controller) = &args.controller {
        return graft(args, &spec, controller);
    }
    if args.output.is_none() && !args.json && !args.guard.dry_run {
        bail!(
            "a toggle bundle is multiple files: pass -o DIR to write it, --json to embed it in a \
             report, or --dry-run to preview"
        );
    }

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

/// Add the toggle to the avatar's own controller, parameters and menu.
fn graft(args: &ToggleArgs, spec: &ToggleSpec, controller: &Path) -> Result<()> {
    let read = |path: &Path| {
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))
    };
    let fx = read(controller)?;
    let parameters = args.parameters.as_deref().map(read).transpose()?;
    let menu = args.menu.as_deref().map(read).transpose()?;
    let scope = std::fs::read_to_string(avatar_unity_yaml::meta_path(controller))
        .ok()
        .and_then(|meta| avatar_unity_yaml::meta_guid(&meta))
        .unwrap_or_else(|| {
            let name = controller.file_name().unwrap_or_default();
            name.to_string_lossy().into_owned()
        });
    // Both assets can be in one file; then the menu is added to the text the parameter went into.
    let shared = match (&args.parameters, &args.menu) {
        (Some(parameters), Some(menu)) => same_file(parameters, menu),
        _ => false,
    };
    let mut result = graft_toggle(
        spec,
        ToggleHost {
            controller: &fx,
            parameters: parameters.as_deref(),
            menu: menu.as_deref().filter(|_| !shared),
        },
        match args.write_defaults {
            WriteDefaults::Auto => None,
            WriteDefaults::On => Some(true),
            WriteDefaults::Off => Some(false),
        },
        &scope,
    )?;
    if shared && let Some(text) = &result.parameters {
        let control = MenuControlSpec::toggle(&spec.menu_label, &spec.parameter);
        result.parameters = Some(graft_menu_control(text, &control).context("the menu")?);
    }

    let dir = match &args.output {
        Some(dir) => dir.as_path(),
        None => controller.parent().unwrap_or(Path::new("")),
    };
    let mut files: Vec<(PathBuf, &str)> = Vec::new();
    for clip in &result.clips {
        let path = dir.join(&clip.file_name);
        // --force is about the assets named on the command line, not a clip that happens to be here.
        if path.exists() && std::fs::read(&path).ok().as_deref() != Some(clip.content.as_bytes()) {
            bail!(
                "{} already exists and is a different clip; use another --name or -o DIR",
                path.display()
            );
        }
        files.push((path, &clip.content));
    }
    files.push((controller.to_path_buf(), &result.controller));
    if let (Some(path), Some(text)) = (&args.parameters, &result.parameters) {
        files.push((path.clone(), text));
    }
    if let (Some(path), Some(text)) = (&args.menu, &result.menu) {
        files.push((path.clone(), text));
    }

    let set: Vec<(&Path, &str)> = files.iter().map(|(p, t)| (p.as_path(), *t)).collect();
    let preview = args.guard.dry_run || !args.guard.force;
    if !preview {
        std::fs::create_dir_all(if dir == Path::new("") {
            Path::new(".")
        } else {
            dir
        })
        .with_context(|| format!("creating {}", dir.display()))?;
    }
    let guard = WriteGuard {
        dry_run: preview,
        force: args.guard.force,
    };
    let written = write_files_guarded(&set, guard)?;
    if preview && !args.guard.dry_run {
        eprintln!("nothing was written; pass --force to make these edits");
    }

    let mut to_do = Vec::new();
    if args.parameters.is_none() {
        to_do.push(format!(
            "declare the Bool '{}' in the avatar's expression parameters (--parameters)",
            spec.parameter
        ));
    }
    if args.menu.is_none() {
        to_do.push(format!(
            "add a toggle for '{}' to an expressions menu (--menu)",
            spec.parameter
        ));
    }
    if args.json {
        let paths: Vec<String> = files.iter().map(|(p, _)| p.display().to_string()).collect();
        let report = json!({
            "kind": "toggle-graft",
            "name": spec.name,
            "parameter": spec.parameter,
            "layer": spec.name,
            "menu_control": args.menu.as_ref().map(|_| &spec.menu_label),
            "state_machine_file_id": result.state_machine_file_id,
            "write_defaults": result.write_defaults,
            "synced_bits": result.synced_bits,
            "files": paths,
            "written": if written { paths.clone() } else { Vec::new() },
            "to_do": to_do,
        });
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        eprintln!(
            "toggle '{}': layer '{}' on Bool '{}', Write Defaults {}{}",
            spec.name,
            spec.name,
            spec.parameter,
            if result.write_defaults { "on" } else { "off" },
            result
                .synced_bits
                .map(|b| format!("; {b} of 256 sync bits used"))
                .unwrap_or_default()
        );
        for t in &to_do {
            eprintln!("still to do: {t}");
        }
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

    /// A project whose avatar has a working one-dial FX controller, parameters and menu.
    struct Avatar {
        dir: TempDir,
        files: [String; 3],
    }

    impl Avatar {
        fn new() -> Self {
            use avatar_anim_gen::*;
            let dir = TempDir::new();
            std::fs::create_dir_all(dir.path().join("Assets")).unwrap();
            let clip = AnimationClip::new("Rest").float_curve(FloatCurve::blendshape(
                "Body",
                "Smile",
                vec![Keyframe::flat(0.0, 0.0)],
            ));
            let guid = "abcdefabcdefabcdefabcdefabcdefab";
            dir.file("Assets/Rest.anim", &clip.to_unity_yaml(CLIP_MAIN_FILE_ID));
            dir.file("Assets/Rest.anim.meta", &format!("guid: {guid}\n"));
            let tree = BlendTree::analog_gesture("Dial", "Dial")
                .clip(guid, 0.0)
                .clip(guid, 1.0);
            let fx = fx_blend_tree("FX", "Dial", &tree, &mut IdGen::new("FX"));
            let params = ExpressionParams::new("P").parameter(ExpressionParamSpec::float("Dial"));
            let menu = ExpressionsMenu::new("M").control(MenuControlSpec::radial("Dial", "Dial"));
            let files = [
                dir.file("Assets/FX.controller", &fx),
                dir.file("Assets/P.asset", &params.to_unity_yaml(11400000)),
                dir.file("Assets/M.asset", &menu.to_unity_yaml(11400000)),
            ];
            dir.file(
                "Assets/FX.controller.meta",
                "guid: fedcfedcfedcfedcfedcfedcfedcfedc\n",
            );
            Avatar { dir, files }
        }

        fn graft(&self, name: &str, extra: &[&str]) -> anyhow::Result<()> {
            let [fx, params, menu] = &self.files;
            let mut args = vec!["--controller", fx, "--parameters", params, "--menu", menu];
            args.extend(extra);
            run(name, &args)
        }

        /// Every file under `Assets/` with its contents.
        fn state(&self) -> Vec<(std::path::PathBuf, String)> {
            avatar_unity_yaml::walk_assets(&self.dir.path().join("Assets"))
                .into_iter()
                .map(|p| (p.clone(), std::fs::read_to_string(&p).unwrap()))
                .collect()
        }

        fn findings(&self) -> Vec<String> {
            let report = avatar_lint::run(self.dir.path()).unwrap();
            let mut v: Vec<String> = report
                .diagnostics
                .iter()
                .map(|d| d.code.to_string())
                .collect();
            v.sort();
            v
        }
    }

    #[test]
    fn a_grafted_toggle_adds_no_lint_findings() {
        let a = Avatar::new();
        let before = a.findings();
        a.graft("Hat", &["--force"]).unwrap();
        a.graft("Scarf", &["--force", "--default-on"]).unwrap();
        assert_eq!(a.findings(), before);
        assert_eq!(a.state().len(), 6 + 8);
    }

    #[test]
    fn parameters_and_menu_can_share_a_file() {
        let mut a = Avatar::new();
        let params = std::fs::read_to_string(&a.files[1]).unwrap();
        let menu = std::fs::read_to_string(&a.files[2]).unwrap();
        let menu = &menu[menu.find("--- ").unwrap()..];
        let both = params + &menu.replace("&11400000", "&-5");
        a.files[1] = a.dir.file("Assets/Both.asset", &both);
        a.files[2] = a.files[1].replace("Both.asset", "./Both.asset");
        a.graft("Hat", &["--force"]).unwrap();
        let text = std::fs::read_to_string(&a.files[1]).unwrap();
        let (params, menu) = text.split_at(text.find("&-5").unwrap());
        assert!(params.contains("name: Hat\n") && menu.contains("name: Hat\n"));
        // A puppet takes the same route.
        let clip = "abcdefabcdefabcdefabcdefabcdefab";
        let (rest, full) = (format!("{clip}@0"), format!("{clip}@1"));
        let [fx, params, menu] = &a.files;
        let args = [
            "anim-gen",
            "puppet",
            "--param",
            "Tail",
            "--clip",
            &rest,
            "--clip",
            &full,
            "--force",
            "--controller",
            fx,
            "--parameters",
            params,
            "--menu",
            menu,
        ];
        let Command::AnimGen(crate::cmd::anim_gen::AnimGenCommand::Puppet(p)) = parse(&args) else {
            unreachable!()
        };
        crate::cmd::anim_gen::puppet(&p).unwrap();
        let text = std::fs::read_to_string(&a.files[1]).unwrap();
        let (params, menu) = text.split_at(text.find("&-5").unwrap());
        for name in ["Hat", "Tail"] {
            let name = format!("name: {name}\n");
            assert!(params.contains(&name) && menu.contains(&name), "{name}");
        }
    }

    #[test]
    fn a_graft_without_force_only_looks() {
        let a = Avatar::new();
        let before = a.state();
        a.graft("Hat", &[]).unwrap();
        a.graft("Hat", &["--force", "--dry-run"]).unwrap();
        assert_eq!(a.state(), before);
    }

    #[test]
    fn a_graft_that_cannot_be_completed_changes_nothing() {
        let a = Avatar::new();
        for i in 0..7 {
            let mut m = std::fs::read_to_string(&a.files[2]).unwrap();
            m.push_str(&format!(
                "  - name: c{i}\n    type: 101\n    parameter:\n      name: Dial\n"
            ));
            std::fs::write(&a.files[2], m).unwrap();
        }
        let before = a.state();
        let e = format!("{:#}", a.graft("Hat", &["--force"]).unwrap_err());
        assert!(e.contains("at most 8"), "{e}");
        assert_eq!(a.state(), before);

        // Someone else's clip of that name is not --force's to overwrite.
        let a = Avatar::new();
        a.dir.file("Assets/Hat_Off.anim", "mine");
        let before = a.state();
        assert!(a.graft("Hat", &["--force"]).is_err());
        assert_eq!(a.state(), before);
    }
}

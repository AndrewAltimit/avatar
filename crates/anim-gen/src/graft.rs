//! Splicing generated layers, parameters and menu controls into the assets an avatar already has.
//!
//! Everything else in this crate writes new files. A real avatar has an FX controller, an expression
//! parameters asset and a menu, and wants one more toggle in them. These functions take the text of
//! an asset and return the edited text ([`EditableUnityFile`]: every untouched byte, fileID and
//! reference survives); they touch no files, so a caller can build all of its edits before writing any.
//!
//! Each refuses what would leave a broken avatar: a parameter, layer or control name that is taken,
//! a ninth menu control, more than 256 synced bits.

use anyhow::{Context, Result, bail};
use avatar_unity_yaml::{EditableUnityFile, Scalar, Seg, UnityFile, parse_path};
use avatar_vrc_descriptor::{MAX_MENU_CONTROLS, SYNC_BUDGET_BITS, VrcAsset, classify};

use crate::IdGen;
use crate::controller::{AnimatorParameter, emit_layer_item, emit_parameter_item};
use crate::expressions::{
    ExpressionParamSpec, MenuControlSpec, emit_control_item, emit_expression_param_item,
};
use crate::toggle::{
    GeneratedFile, ToggleSpec, deterministic_guid, native_asset_meta, toggle_clips,
    toggle_state_fragment,
};
use crate::yaml_emit::{Emitter, ObjectRef, UNITY_PREAMBLE};

/// The fileID Unity gives the clip in every `.anim` it writes, and so the one references to a clip
/// known only by its GUID have to use.
pub const CLIP_MAIN_FILE_ID: i64 = 7400000;

/// `m_BlendType` of a Direct blend tree.
const BLEND_TYPE_DIRECT: &str = "4";

/// Append a layer to the controller in `text`, and declare the parameter that drives it (starting at
/// `default`). `build` emits the layer's state-machine documents and returns them with the state
/// machine's fileID; it is given ids derived from `seed`, again with others if any is taken.
/// Returns the edited text and the state machine's fileID.
pub fn graft_layer(
    text: &str,
    layer: &str,
    parameter: &AnimatorParameter,
    default: f32,
    seed: &str,
    build: impl Fn(&mut IdGen) -> (String, i64),
) -> Result<(String, i64)> {
    let mut fx = EditableUnityFile::parse(text)?;
    let root = fx
        .documents()
        .iter()
        .position(|d| d.class_id == 91)
        .context("no AnimatorController (class 91) document")?;
    let parameters = parse_path("m_AnimatorParameters");
    let layers = parse_path("m_AnimatorLayers");
    if names(&fx, root, &parameters)?.contains(&parameter.name) {
        bail!("parameter '{}' is already declared", parameter.name);
    }
    if names(&fx, root, &layers)?.iter().any(|n| n == layer) {
        bail!("there is already a layer named '{layer}'");
    }

    let (fragment, state_machine) = (0..100)
        .find_map(|attempt| {
            let mut ids = match attempt {
                0 => IdGen::new(seed),
                n => IdGen::new(&format!("{seed}#{n}")),
            };
            let (body, id) = build(&mut ids);
            let fragment = EditableUnityFile::parse(&format!("{UNITY_PREAMBLE}{body}"));
            match fragment {
                Ok(f)
                    if f.documents()
                        .iter()
                        .any(|d| fx.doc_by_file_id(d.file_id).is_some()) =>
                {
                    None
                }
                parsed => Some(parsed.map(|f| (f, id))),
            }
        })
        .context("no free fileIDs found")??;

    let controller = ObjectRef::local(fx.documents()[root].file_id);
    fx.append_sequence_item(
        root,
        &parameters,
        &item(|e| emit_parameter_item(e, parameter, default, &controller)),
    )?;
    fx.append_sequence_item(
        root,
        &layers,
        &item(|e| emit_layer_item(e, layer, state_machine, &controller)),
    )?;
    for d in fragment.documents() {
        fx.append_document(d.class_id, d.file_id, &fragment.text()[d.body_range()])?;
    }
    Ok((fx.into_string(), state_machine))
}

/// Append a parameter to the `VRCExpressionParameters` asset in `text`. Returns the edited text and
/// the sync bits the asset uses afterwards.
pub fn graft_expression_parameter(
    text: &str,
    parameter: &ExpressionParamSpec,
) -> Result<(String, u32)> {
    let (file_id, existing) = find_asset(text, |asset| match asset {
        VrcAsset::Parameters(p) => Some(p),
        _ => None,
    })?
    .context("not an Expression Parameters asset")?;
    let used = existing.synced_bits();
    let bits = used + parameter.sync_cost_bits();
    if bits > SYNC_BUDGET_BITS && parameter.sync_cost_bits() > 0 {
        bail!(
            "'{}' needs {} synced bit(s), but {used} of {SYNC_BUDGET_BITS} are already used",
            parameter.name,
            parameter.sync_cost_bits()
        );
    }
    let mut file = EditableUnityFile::parse(text)?;
    let doc = file.doc_by_file_id(file_id).context("no such document")?;
    let list = parse_path("parameters");
    // By the text: as a YAML value, a parameter called `007` would read `7`.
    if names(&file, doc, &list)?.contains(&parameter.name) {
        bail!("parameter '{}' is already declared", parameter.name);
    }
    file.append_sequence_item(
        doc,
        &list,
        &item(|e| emit_expression_param_item(e, parameter)),
    )?;
    // The SDK's own marker for a list that was emptied on purpose.
    let marker = parse_path("isEmpty");
    if file.get(doc, &marker).is_ok_and(|v| v.raw == "1") {
        file.set_scalar(doc, &marker, Scalar::Int(0))?;
    }
    Ok((file.into_string(), bits))
}

/// Append a control to the `VRCExpressionsMenu` asset in `text`.
pub fn graft_menu_control(text: &str, control: &MenuControlSpec) -> Result<String> {
    let (file_id, existing) = find_asset(text, |asset| match asset {
        VrcAsset::Menu(m) => Some(m),
        _ => None,
    })?
    .context("not an Expressions Menu asset")?;
    let count = existing.controls.len();
    if count >= MAX_MENU_CONTROLS {
        bail!(
            "the menu already has {count} controls and a VRChat expressions menu holds at most \
             {MAX_MENU_CONTROLS}; use a sub-menu instead"
        );
    }
    let mut file = EditableUnityFile::parse(text)?;
    let doc = file.doc_by_file_id(file_id).context("no such document")?;
    let controls = parse_path("controls");
    if names(&file, doc, &controls)?.contains(&control.name) {
        bail!(
            "the menu already has a control named '{}'; choose another label",
            control.name
        );
    }
    file.append_sequence_item(doc, &controls, &item(|e| emit_control_item(e, control)))?;
    Ok(file.into_string())
}

/// Whether most states of the controller in `text` have Write Defaults on; `None` if it has no
/// states to go by. Mixing the two is what breaks avatars, so a new layer should follow suit.
/// States playing a Direct blend tree don't count: those need it on whatever the rest does.
pub fn write_defaults_convention(text: &str) -> Result<Option<bool>> {
    let file = EditableUnityFile::parse(text)?;
    let field = |doc: usize, path: &str| {
        let value = file.get(doc, &parse_path(path)).ok()?;
        value.scalar()
    };
    let (mut on, mut off) = (0usize, 0usize);
    for (i, d) in file.documents().iter().enumerate() {
        if d.class_id != 1102 {
            continue;
        }
        let direct = field(i, "m_Motion/fileID")
            .and_then(|id| file.doc_by_file_id(id.parse().ok()?))
            .and_then(|tree| field(tree, "m_BlendType"))
            .is_some_and(|t| t == BLEND_TYPE_DIRECT);
        match field(i, "m_WriteDefaultValues").as_deref() {
            _ if direct => {}
            Some("1") => on += 1,
            Some("0") => off += 1,
            _ => {}
        }
    }
    Ok((on + off > 0).then_some(on > off))
}

/// The texts of the assets [`graft_toggle`] adds a toggle to.
#[derive(Debug, Clone, Copy)]
pub struct ToggleHost<'a> {
    /// The FX `.controller`.
    pub controller: &'a str,
    /// The `VRCExpressionParameters` asset.
    pub parameters: Option<&'a str>,
    /// The `VRCExpressionsMenu` asset.
    pub menu: Option<&'a str>,
}

/// The output of [`graft_toggle`]: the edited texts, and the new clips the layer plays.
#[derive(Debug, Clone)]
pub struct ToggleGraft {
    pub controller: String,
    pub parameters: Option<String>,
    pub menu: Option<String>,
    /// The On and Off clips with their `.meta`s.
    pub clips: Vec<GeneratedFile>,
    pub state_machine_file_id: i64,
    /// Write Defaults on the new states.
    pub write_defaults: bool,
    /// Sync bits in use afterwards, if a parameters asset was given.
    pub synced_bits: Option<u32>,
}

/// Add the toggle `spec` to an avatar's existing assets: two clips, a layer named `spec.name`, the
/// `Bool` parameter, and the menu control. `write_defaults` is `None` to follow the controller.
///
/// `scope` keeps the clips' GUIDs, which are derived from the names, from being the same as those of
/// a toggle of that name on another avatar in the project; pass the controller's own GUID.
pub fn graft_toggle(
    spec: &ToggleSpec,
    host: ToggleHost,
    write_defaults: Option<bool>,
    scope: &str,
) -> Result<ToggleGraft> {
    let write_defaults = match write_defaults {
        Some(wd) => wd,
        None => write_defaults_convention(host.controller)
            .context("the controller")?
            .unwrap_or(false),
    };
    let mut clips = Vec::new();
    let [on, off] = toggle_clips(spec).map(|clip| {
        let guid = deterministic_guid(&format!("{scope}/{}", clip.name));
        clips.push(GeneratedFile {
            file_name: format!("{}.anim", clip.name),
            content: clip.to_unity_yaml(CLIP_MAIN_FILE_ID),
        });
        clips.push(GeneratedFile {
            file_name: format!("{}.anim.meta", clip.name),
            content: native_asset_meta(&guid, CLIP_MAIN_FILE_ID),
        });
        ObjectRef::external(CLIP_MAIN_FILE_ID, guid, 2)
    });

    let default = f32::from(u8::from(spec.default_on));
    let (controller, state_machine_file_id) = graft_layer(
        host.controller,
        &spec.name,
        &AnimatorParameter::bool(&spec.parameter),
        default,
        &format!("{} toggle", spec.name),
        |ids| {
            toggle_state_fragment(
                &spec.name,
                &spec.parameter,
                &on,
                &off,
                spec.default_on,
                write_defaults,
                ids,
            )
        },
    )
    .context("the controller")?;

    let parameter = ExpressionParamSpec::bool(&spec.parameter)
        .saved(spec.saved)
        .default_value(default);
    let parameters = host
        .parameters
        .map(|text| graft_expression_parameter(text, &parameter))
        .transpose()
        .context("the parameters asset")?;
    let menu = host
        .menu
        .map(|text| {
            graft_menu_control(
                text,
                &MenuControlSpec::toggle(&spec.menu_label, &spec.parameter),
            )
        })
        .transpose()
        .context("the menu")?;
    let (parameters, synced_bits) = parameters.unzip();
    Ok(ToggleGraft {
        controller,
        parameters,
        menu,
        clips,
        state_machine_file_id,
        write_defaults,
        synced_bits,
    })
}

/// The document of `text` that `pick` recognises, with its fileID. Of several, such as a menu with
/// its sub-menus stored inside it, the main one; it is an error if none is that.
fn find_asset<T>(text: &str, pick: impl Fn(VrcAsset) -> Option<T>) -> Result<Option<(i64, T)>> {
    let file = UnityFile::parse(text)?;
    let mut found: Vec<(i64, T)> = file
        .documents
        .iter()
        .filter_map(|d| Some((d.file_id, classify(d).and_then(&pick)?)))
        .collect();
    let main = found
        .iter()
        .position(|(id, _)| *id == crate::expressions::EXPRESSIONS_MAIN_FILE_ID);
    match (main, found.len()) {
        (Some(i), _) => Ok(Some(found.swap_remove(i))),
        (None, 0 | 1) => Ok(found.pop()),
        (None, n) => bail!("the file holds {n} assets of this kind and none is its main one"),
    }
}

/// The names of the elements of a list, by whichever name field they have.
fn names(file: &EditableUnityFile, doc: usize, list: &[Seg]) -> Result<Vec<String>> {
    let count = file.sequence_len(doc, list)?;
    let name = |i: usize, key: &str| {
        let mut at = list.to_vec();
        at.extend([Seg::Index(i), Seg::Key(key.into())]);
        file.get(doc, &at).ok()?.scalar()
    };
    Ok((0..count)
        .filter_map(|i| name(i, "m_Name").or_else(|| name(i, "name")))
        .collect())
}

/// One sequence element as [`EditableUnityFile::append_sequence_item`] takes it: without its `- `
/// and the indent that goes with it.
fn item(emit: impl FnOnce(&mut Emitter)) -> String {
    let mut e = Emitter::new();
    emit(&mut e);
    e.into_string()
        .lines()
        .map(|l| l.get(2..).unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::expressions::{EXPRESSIONS_MAIN_FILE_ID, ExpressionParams, ExpressionsMenu};
    use crate::toggle::ToggleTarget;
    use crate::{BlendTree, fx_blend_tree};
    use avatar_unity_asset::{AnimationClip, AnimatorController};

    fn spec(name: &str) -> ToggleSpec {
        ToggleSpec {
            name: name.into(),
            parameter: name.into(),
            targets: vec![ToggleTarget::GameObject { path: "Hat".into() }],
            saved: true,
            default_on: false,
            menu_label: name.into(),
        }
    }

    /// A controller with one analog-gesture layer, its states' Write Defaults set to `wd`.
    fn controller(wd: bool) -> String {
        let tree = BlendTree::analog_gesture("Fist", "GestureLeftWeight")
            .clip("a".repeat(32), 0.0)
            .clip("b".repeat(32), 1.0);
        fx_blend_tree("FX", "Base Layer", &tree, &mut IdGen::new("FX")).replace(
            "m_WriteDefaultValues: 0",
            &format!("m_WriteDefaultValues: {}", wd as u8),
        )
    }

    fn host(controller: &str) -> ToggleHost<'_> {
        ToggleHost {
            controller,
            parameters: None,
            menu: None,
        }
    }

    fn write_defaults(text: &str) -> Vec<Option<i64>> {
        let file = UnityFile::parse(text).unwrap();
        let states = file.documents.iter().filter(|d| d.class_id == 1102);
        states
            .map(|d| d.body["m_WriteDefaultValues"].as_i64())
            .collect()
    }

    #[test]
    fn a_grafted_toggle_reads_back_wired_up() {
        let fx = controller(false);
        let params = ExpressionParams::new("P")
            .parameter(ExpressionParamSpec::float("Dial"))
            .to_unity_yaml(EXPRESSIONS_MAIN_FILE_ID);
        let menu = ExpressionsMenu::new("M").to_unity_yaml(EXPRESSIONS_MAIN_FILE_ID);
        let mut toggle = spec("Hat: red");
        toggle.default_on = true;
        let host = ToggleHost {
            controller: &fx,
            parameters: Some(&params),
            menu: Some(&menu),
        };
        let out = graft_toggle(&toggle, host, None, "scope").unwrap();

        let file = UnityFile::parse(&out.controller).unwrap();
        let c = AnimatorController::from_file(&file).unwrap();
        assert_eq!(c.parameters.last().unwrap().name, "Hat: red");
        let root = &file.documents[0].body;
        assert_eq!(
            root["m_AnimatorParameters"][1]["m_DefaultBool"].as_i64(),
            Some(1)
        );
        let layer = &root["m_AnimatorLayers"][1];
        assert_eq!(layer["m_Name"].as_str(), Some("Hat: red"));
        // Layer -> state machine -> On (the default) -> the On clip, by the GUID its .meta pins.
        let doc = |id: Option<i64>| {
            let mut docs = file.documents.iter();
            &docs.find(|d| Some(d.file_id) == id).unwrap().body
        };
        let machine = doc(layer["m_StateMachine"]["fileID"].as_i64());
        let on = doc(machine["m_DefaultState"]["fileID"].as_i64());
        assert_eq!(on["m_Name"].as_str(), Some("On"));
        let guid = on["m_Motion"]["guid"].as_str().unwrap();
        assert!(out.clips[1].content.contains(guid));
        let clip = UnityFile::parse(&out.clips[0].content).unwrap();
        assert_eq!(
            Some(clip.documents[0].file_id),
            on["m_Motion"]["fileID"].as_i64()
        );
        let clip = AnimationClip::from_file(&clip).unwrap();
        assert_eq!(clip.float_curves[0].final_value(), Some(1.0));

        // Everything that was there is there still, in order.
        let mut after = out.controller.lines();
        assert!(fx.lines().all(|l| after.any(|a| a == l)));

        assert_eq!(out.synced_bits, Some(9));
        let (_, p) = find_asset(&out.parameters.unwrap(), |a| match a {
            VrcAsset::Parameters(p) => Some(p),
            _ => None,
        })
        .unwrap()
        .unwrap();
        assert_eq!(p.parameters[1].name, "Hat: red");
        assert_eq!(p.parameters[1].default_value, 1.0);
        assert!(out.menu.unwrap().contains("    name: 'Hat: red'"));
    }

    #[test]
    fn the_main_asset_of_several_is_edited() {
        let main = ExpressionsMenu::new("M").to_unity_yaml(EXPRESSIONS_MAIN_FILE_ID);
        let (preamble, body) = main.split_at(main.find("--- ").unwrap());
        let sub = |id: i64| {
            body.replace(&format!("&{EXPRESSIONS_MAIN_FILE_ID}"), &format!("&{id}"))
                .replace("m_Name: M", "m_Name: Sub")
        };
        let control = MenuControlSpec::toggle("Hat", "Hat");
        let text = format!("{preamble}{}{body}", sub(-81));
        let edited = graft_menu_control(&text, &control).unwrap();
        assert!(edited.find("name: Hat").unwrap() > edited.find("m_Name: M\n").unwrap());
        let text = format!("{preamble}{}{}", sub(-81), sub(-82));
        assert!(graft_menu_control(&text, &control).is_err());
    }

    #[test]
    fn a_number_like_parameter_is_found() {
        let parameter = ExpressionParamSpec::float("007");
        let text = ExpressionParams::new("P")
            .parameter(parameter.clone())
            .to_unity_yaml(EXPRESSIONS_MAIN_FILE_ID)
            .replace("'007'", "007");
        assert!(text.contains("name: 007\n"));
        assert!(graft_expression_parameter(&text, &parameter).is_err());
    }

    #[test]
    fn write_defaults_follow_the_controller() {
        for wd in [false, true] {
            let fx = controller(wd);
            let auto = graft_toggle(&spec("Hat"), host(&fx), None, "s").unwrap();
            assert_eq!(write_defaults(&auto.controller), [Some(wd as i64); 3]);
            let forced = graft_toggle(&spec("Hat"), host(&fx), Some(!wd), "s").unwrap();
            assert_eq!(forced.write_defaults, !wd);
        }
        // A Direct blend tree has Write Defaults on in avatars that otherwise leave it off.
        let direct = controller(true).replace("m_BlendType: 0", "m_BlendType: 4");
        assert_eq!(write_defaults_convention(&direct).unwrap(), None);
    }

    /// Two toggles whose ids would start at the same place, and one name used on two avatars.
    #[test]
    fn ids_and_guids_do_not_collide() {
        let fx = controller(false);
        let first = graft_toggle(&spec("Hat"), host(&fx), None, "avatar one").unwrap();
        // The same documents under another layer and parameter name.
        let renamed = first.controller.replace("m_Name: Hat\n", "m_Name: Old\n");
        let second = graft_toggle(&spec("Hat"), host(&renamed), None, "avatar two").unwrap();
        let file = EditableUnityFile::parse(&second.controller).unwrap();
        let ids: std::collections::HashSet<i64> =
            file.documents().iter().map(|d| d.file_id).collect();
        assert_eq!(ids.len(), file.documents().len());
        assert_ne!(first.state_machine_file_id, second.state_machine_file_id);
        assert_ne!(first.clips[1].content, second.clips[1].content);
        let again = graft_toggle(&spec("Hat"), host(&renamed), None, "avatar two").unwrap();
        assert_eq!(second.controller, again.controller);
    }

    #[test]
    fn taken_names_and_wrong_assets_are_refused() {
        let fx = controller(false);
        let done = graft_toggle(&spec("Hat"), host(&fx), None, "s")
            .unwrap()
            .controller;
        let refused = |s: ToggleSpec, h: ToggleHost| {
            format!("{:#}", graft_toggle(&s, h, None, "s").unwrap_err())
        };
        assert!(refused(spec("Hat"), host(&done)).contains("already declared"));
        let mut other = spec("Hat");
        other.parameter = "Other".into();
        assert!(refused(other, host(&done)).contains("layer named 'Hat'"));

        let params = ExpressionParams::new("P").to_unity_yaml(1);
        let menu = ExpressionsMenu::new("M")
            .control(MenuControlSpec::toggle("Hat", "X"))
            .to_unity_yaml(1);
        let swapped = ToggleHost {
            parameters: Some(&menu),
            ..host(&fx)
        };
        assert!(refused(spec("Hat"), swapped).contains("not an Expression Parameters asset"));
        let swapped = ToggleHost {
            menu: Some(&params),
            ..host(&fx)
        };
        assert!(refused(spec("Hat"), swapped).contains("not an Expressions Menu asset"));
        let labelled = ToggleHost {
            menu: Some(&menu),
            ..host(&fx)
        };
        assert!(refused(spec("Hat"), labelled).contains("control named 'Hat'"));
    }

    #[test]
    fn the_sync_budget_is_kept() {
        let mut full = ExpressionParams::new("P");
        for i in 0..32 {
            full = full.parameter(ExpressionParamSpec::int(format!("i{i}")));
        }
        let text = full.to_unity_yaml(1);
        let hat = ExpressionParamSpec::bool("Hat");
        let e = graft_expression_parameter(&text, &hat).unwrap_err();
        assert!(e.to_string().contains("256 of 256"), "{e}");
        // An unsynced parameter costs nothing.
        let (_, bits) = graft_expression_parameter(&text, &hat.clone().synced(false)).unwrap();
        assert_eq!(bits, 256);
        // A list the user emptied is no longer empty.
        let empty = ExpressionParams::new("P").to_unity_yaml(1);
        let empty = empty.replace("  parameters:", "  isEmpty: 1\n  parameters:");
        let (text, _) = graft_expression_parameter(&empty, &hat).unwrap();
        assert!(text.contains("isEmpty: 0"), "{text}");
    }
}

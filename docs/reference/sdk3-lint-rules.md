# SDK3 lint rules

Rules emitted by `avatar lint <project>` (the `avatar-lint` crate). Errors are things VRChat
will reject or that break the avatar; warnings are likely-but-not-certain problems.

Codes are grouped: `VRC00x` project, `VRC01x` parameters, `VRC02x` menus, `VRC03x` Avatar
Descriptor, `VRC04x` animator controllers + animation clips, `VRC05x` PhysBones / Avatar Dynamics,
`VRC06x` project hygiene / Android (Quest), `VRC07x` state behaviours.

| Code | Severity | Rule | Source |
|------|----------|------|--------|
| `VRC001` | warn | VRChat avatar SDK (`com.vrchat.avatars`) not found in `vpm-manifest.json` | [VPM](https://vcc.docs.vrchat.com/vpm/) |
| `VRC002` | info | No VRC Avatar Descriptor found in any scene/prefab under `Assets/` (only emitted when the avatar SDK is present) | [descriptor](https://creators.vrchat.com/avatars/) |
| `VRC010` | error | Synced expression parameters exceed the **256-bit** budget (Bool = 1 bit; Int/Float = their `bitWidth`, 8 by default and at least 2; only `networkSynced` params count) | [parameters](https://creators.vrchat.com/avatars/animator-parameters/) |
| `VRC011` | warn | Duplicate expression parameter name within one asset (unnamed rows are ignored) | — |
| `VRC012` | info | An Expression Parameter is referenced by **no** menu control, animator condition, blend tree, state (motion time, speed, …), or parameter driver **anywhere in the project** — a project-wide superset of `VRC036`. Advisory only (high false-positive rate: a name can be supplied by OSC/contacts/Modular Avatar/VRCFury). Built-ins and default-layer params (`VRCEmote`, `VRCFaceBlendH/V`) are excluded | — |
| `VRC013` | error | More than **8192** expression parameters in one asset, synced or not (built-ins don't count) | [parameters](https://creators.vrchat.com/avatars/animator-parameters/) |
| `VRC020` | error | Expression menu has more than **8** controls | [menus](https://creators.vrchat.com/avatars/expression-menu-and-controls/) |
| `VRC021` | warn | Menu control references a parameter not declared in any Expression Parameters asset (and not a [built-in](https://creators.vrchat.com/avatars/animator-parameters/)). May be generated at build time (e.g. Modular Avatar) | — |
| `VRC022` | warn | A menu control drives nothing — no `parameter`, no `subParameters`, and no sub-menu | [menus](https://creators.vrchat.com/avatars/expression-menu-and-controls/) |
| `VRC023` | warn | A sub-menu control (`type: 103`) whose `subMenu` is unassigned, or points at a guid not in the project — selecting it opens nothing | [menus](https://creators.vrchat.com/avatars/expression-menu-and-controls/) |
| `VRC024` | warn | A menu control sets one of VRChat's built-in parameters (`AFK`, `GestureLeft`, …). Those are read-only, so the control does nothing | [built-in parameters](https://creators.vrchat.com/avatars/animator-parameters/#built-in-parameters) |
| `VRC025` | error | A puppet control (two-axis, four-axis, radial) moves a parameter that every Expression Parameters asset declaring it makes a Bool. Puppets take Floats, and the SDK's builder refuses to upload with a Bool. The control's own `parameter`, set while the puppet is open, may be one | [control types](https://creators.vrchat.com/avatars/expression-menu-and-controls/#types-of-controls) |
| `VRC030` | warn | Descriptor uses custom expressions but its **Expression Parameters** reference is unassigned, points at a missing asset (guid not in the project), or resolves to something that isn't an Expression Parameters asset | — |
| `VRC031` | warn | Same as `VRC030`, for the descriptor's **Expression Menu** reference | — |
| `VRC032` | warn | A custom (non-default) playable layer references an animator controller whose guid is not present in the project | [playable layers](https://creators.vrchat.com/avatars/playable-layers/) |
| `VRC033` | warn | Lip-sync is set to Viseme Blend Shape but the viseme mesh is unassigned, or the viseme blend-shape count is not 15 | [lip sync](https://creators.vrchat.com/avatars/avatar-descriptor/#lipsync) |
| `VRC034` | warn | Eye Look is enabled but no eye bones are assigned | [eye look](https://creators.vrchat.com/avatars/avatar-descriptor/#eye-look) |
| `VRC035` | warn | Eyelid Type is Blendshapes but no eyelid skinned mesh is assigned | [eye look](https://creators.vrchat.com/avatars/avatar-descriptor/#eye-look) |
| `VRC036` | warn | An Expression Parameter is used by none of the avatar's (resolvable, non-default) playable-layer animator controllers — likely a forgotten wiring, unless driven by OSC/contacts/Modular Avatar/VRCFury. Default-layer params (`VRCEmote`, `VRCFaceBlendH/V`) and built-ins are excluded | — |
| `VRC037` | info | An Expression Parameter shares a name with an animator parameter of a different type. Supported — VRChat converts the value, and the message says how (e.g. Float → Int rounds) — so only worth a look if unintended | [conversion](https://creators.vrchat.com/avatars/animator-parameters/#mismatched-parameter-type-conversion) |
| `VRC038` | warn | When lip-sync uses viseme blend shapes and the entry count is correct (15), a viseme entry is empty/`-none-`, or two entries name the same blend shape — complements `VRC033` (which only checks the mesh + count) | [lip sync](https://creators.vrchat.com/avatars/avatar-descriptor/#lipsync) |
| `VRC039` | warn | A viseme blendshape name doesn't exist on the viseme mesh's **source FBX** (its morph channels) — the cross-layer descriptor↔mesh check; silently broken lip-sync in-game. Resolves descriptor → SkinnedMeshRenderer → `m_Mesh` guid → `.fbx`; every unresolvable step (unassigned mesh = `VRC033`, missing guid, non-FBX mesh) returns quietly | [lip sync](https://creators.vrchat.com/avatars/avatar-descriptor/#lipsync) |
| `VRC040` | warn | A transition condition references an animator parameter not declared in that controller (Unity requires the parameter to exist, so the transition silently never fires) | [animator](https://docs.unity3d.com/Manual/class-AnimatorController.html) |
| `VRC041` | warn | A blend tree reads an animator parameter not declared in that controller (respects blend type: 1D reads X, 2D reads X+Y, Direct reads each child's direct parameter) | [blend trees](https://docs.unity3d.com/Manual/class-BlendTree.html) |
| `VRC042` | warn | A state machine has child states but no default state set (it never enters any state) | [animator](https://docs.unity3d.com/Manual/class-AnimatorController.html) |
| `VRC043` | warn | Duplicate animator parameter name within a controller | — |
| `VRC044` | warn | States in **one** controller mix Write Defaults on and off — a common cause of broken/sticky VRChat animations | [write defaults](https://creators.vrchat.com/avatars/best-practices/migrating-existing-avatars-to-write-defaults-off/) |
| `VRC045` | warn | Write Defaults is inconsistent **across** the avatar's resolvable, non-default playable-layer controllers (e.g. one layer all-on, another all-off) — the avatar-level counterpart to `VRC044`. Needs ≥2 resolvable controllers | [write defaults](https://creators.vrchat.com/avatars/best-practices/migrating-existing-avatars-to-write-defaults-off/) |
| `VRC046` | warn | A state's `m_Motion` (or a blend-tree child's) references a motion by a guid not present in the project — the clip was moved or deleted, so the state silently plays nothing | — |
| `VRC047` | warn | A clip played by the avatar's **FX** playable layer animates transform (position/rotation/scale) or humanoid-muscle curves; the FX layer is for non-transform animation (blendshapes, toggles, materials). Curves driving an animator *parameter* bind to the same class as muscles but are fine on FX, and are told apart by name. Only standalone `.anim` assets are inspectable; FBX-embedded clips are skipped | [playable layers](https://creators.vrchat.com/avatars/playable-layers/) |
| `VRC048` | info | A state has no Motion assigned at all (plays nothing). Advisory — empty states are a common intentional idiom (e.g. a Write-Defaults-off buffer state) | — |
| `VRC049` | info | An animation clip has **no curves** — a no-op asset, usually an authoring slip | — |
| `VRC050` | warn | A PhysBone's root transform can't be resolved in the file — `rootTransform` (or, when unset, the transform on the PhysBone's own GameObject) doesn't point at a transform present here . A root inside a nested prefab/model instance is normal, so it is not flagged (nor judged by `VRC051`) | [PhysBones](https://creators.vrchat.com/common-components/physbones/) |
| `VRC051` | warn | A PhysBone's root resolves but it moves **zero** transforms (no child bones under the root and no endpoint; or several childless ones, no endpoint, and Multi Child Type on Ignore) — it simulates nothing | [PhysBones](https://creators.vrchat.com/common-components/physbones/) |
| `VRC052` | warn | A PhysBone's `colliders` list has slots but **every** slot is a null reference. A genuinely empty `colliders: []` is fine | [PhysBone colliders](https://creators.vrchat.com/common-components/physbones/#colliders) |
| `VRC053` | info | The avatar exceeds a **mobile hard cap**: 8 PhysBones, 64 affected transforms, 16 PhysBone colliders, 64 collision checks, 16 contacts, 150 constraints, or constraint depth 50. Past any of them VRChat removes *all* PhysBones, contacts, and constraints on Android/iOS, even with "Show Avatar". Counts only what is under each avatar's own GameObject, not the rest of the scene | [mobile limits](https://creators.vrchat.com/avatars/avatar-performance-ranking-system/#mobile-avatar-component-limits) |
| `VRC054` | error | Over a **hard limit** that applies on every platform: 256 contacts on an avatar ("Local Only" ones included; it can't be uploaded past that), 80 `VRCRaycast`s, 16 `VRCHeadChop`s, or 256 transforms under one PhysBone (root included). The 80 is shared with FinalIK, which isn't counted here | [contacts](https://creators.vrchat.com/common-components/contacts/#filtering-1), [raycast](https://creators.vrchat.com/avatars/avatar-components/raycast/#performance), [head chop](https://creators.vrchat.com/avatars/avatar-components/vrc-headchop/), [PhysBones](https://creators.vrchat.com/common-components/physbones/#per-component-limitations) |
| `VRC055` | warn | A contact sender or receiver has no collision tags. The two sides react only if they share a tag, so it never touches anything | [filtering](https://creators.vrchat.com/common-components/contacts/#filtering) |
| `VRC056` | warn | A contact has more than 16 collision tags; VRChat uses the first 16 | [filtering](https://creators.vrchat.com/common-components/contacts/#filtering) |
| `VRC057` | warn | A contact receiver has no parameter, so a hit does nothing. One that writes to shaders ("Material Contacts") doesn't need one | [receivers](https://creators.vrchat.com/common-components/contacts/#receivers-on-avatars) |
| `VRC058` | warn | A **Proximity** receiver sets a parameter that the avatar's controllers declare, but none as a Float. Proximity is a 0.0–1.0 distance ("You must use a Float") | [receivers](https://creators.vrchat.com/common-components/contacts/#receivers-on-avatars) |
| `VRC059` | warn | A contact receiver sets a parameter that no animator controller and no Expression Parameters asset **anywhere in the project** declares (often a typo; names are case-sensitive). Needs every custom playable layer's controller to be readable. A declared `{parameter}_…` companion ("Advanced Parameters") counts as use | [receivers](https://creators.vrchat.com/common-components/contacts/#receivers-on-avatars) |
| `VRC060` | warn | A MonoBehaviour's `m_Script` is the null reference — Unity's "Missing (Mono Script)". The SDK's build validation refuses to upload with missing scripts present. Stripped prefab-instance placeholders and docs without an `m_Script` field are not counted | — |
| `VRC061` | info | A material on one of the avatar's renderers uses a shader that is not in VRChat's Android/Quest mobile whitelist (`VRChat/Mobile/*`, minus the world-only Lightmapped, Skybox, and Supersampled UI). Covers mesh, particle, trail, and line renderers — fine for a PC-only avatar (hence Info; the build target isn't knowable offline), blocks a Quest upload. Conservative: flags only positively-identified non-mobile shaders (built-in Unity shaders, or a project `.shader` whose declared name lacks the prefix); unresolvable guids (e.g. shaders from a Unity registry package) are skipped | [Quest content limits](https://creators.vrchat.com/platforms/android/quest-content-limitations/) |
| `VRC062` | warn | A custom-layer animation drives a blendshape the descriptor **registers as an eyelid** (`eyelidType: Blendshapes` + `eyelidsBlendshapes` index) — VRChat's eyelid driver writes registered shapes *after* the animators every frame, so the animation is silently overridden in-game (the classic "my blink expression does nothing"). Fires regardless of `enableEyeLook`. Resolves eyelid mesh → `m_Mesh` guid → source FBX → morph channels in **import order** (how Unity numbers blendshapes) → names at the registered indices, then scans the custom layers' clips (state motions + blend-tree children) for non-zero `blendShape.<name>` curves; unresolvable steps return quietly. Note the SDK enum: `eyelidType` 0 None, 1 Bones, **2 Blendshapes** | [eye look](https://creators.vrchat.com/avatars/avatar-descriptor/#eye-look) |
| `VRC063` | warn | A file, or some objects in it, couldn't be read, so findings may be incomplete: unparseable YAML (the rest of the file is still linted) or Unity's binary serialization. Binary prefabs/scenes/controllers/clips share one warning, since the cause is one project setting; a binary `.asset` (normal for lighting data, navmeshes, terrain, …) is only reported if an avatar uses it as its menu or parameters | — |
| `VRC064` | info | Unity constraint components on an avatar, which VRChat disables on Android/Quest (use VRChat Constraints there) | [Quest limits](https://creators.vrchat.com/platforms/android/quest-content-limitations/) |
| `VRC065` | warn | DynamicBone components on an avatar. VRChat has deprecated them, they don't exist on Android, and current SDKs' builder refuses them until they are converted to PhysBones | [allowed components](https://creators.vrchat.com/avatars/whitelisted-avatar-components/#dynamicbone) |
| `VRC066` | info | Components VRChat disables on Android/Quest avatars: cameras, lights, audio sources, cloth, rigidbodies, colliders, joints | [Quest limits](https://creators.vrchat.com/platforms/android/quest-content-limitations/#components) |
| `VRC070` | warn | An **Avatar Parameter Driver** writes to a built-in parameter, or copies from one. VRChat documents both as not working | [parameter driver](https://creators.vrchat.com/avatars/state-behaviors/#avatar-parameter-driver) |

## Choosing what fails a build

`avatar lint` exits 1 if it reports any error, and 0 otherwise. These change what counts:

| Option | Effect |
|--------|--------|
| `--deny-warnings` | Any remaining warning fails too. |
| `--deny VRC021` | Report this rule's findings as errors. |
| `--allow VRC044` | Drop this rule's findings. |
| `--allow VRC044=Assets/ShopHat` | Drop them for one project-relative file or folder, e.g. an asset you bought and won't edit. |

`--deny` and `--allow` can be repeated or take a comma-separated list. A code that doesn't exist is an
error, so a typo can't silently disable a check. The text report ends with how many findings were
allowed. `VRC063` (unreadable file) is worth denying in CI, since it means part of the project was
not checked.

`--format sarif` writes [SARIF 2.1.0](https://docs.oasis-open.org/sarif/sarif/v2.1.0/sarif-v2.1.0.html),
which GitHub code scanning turns into annotations. Paths are relative to the directory the command
runs in, so run it from the repository root:

```yaml
permissions:
  security-events: write
steps:
  - uses: actions/checkout@v4
  - run: avatar lint UnityProject --format sarif -o lint.sarif
  - uses: github/codeql-action/upload-sarif@v3
    if: always()   # the lint step fails when there are errors
    with:
      sarif_file: lint.sarif
```

SARIF needs a line and most findings concern a whole asset, so they all point at line 1. A finding
with no file points at the project's VPM manifest; one inside a `.unitypackage` points at the package.

## How assets are identified

VRChat assets are recognized **structurally** (an Expression Parameters asset has a `parameters`
list whose entries carry `valueType`/`name`; an Expression Menu has a `controls` list whose
entries carry `type`/`parameter`; an Avatar Descriptor MonoBehaviour carries `baseAnimationLayers`
+ `ViewPosition`), not by a hardcoded script GUID. This keeps the linter working across SDK
versions. The `m_Script` GUID is still captured for reference.

`.asset` ScriptableObjects, `.prefab`, and `.unity` scenes are all scanned. Cross-asset
references (e.g. a descriptor's `expressionParameters`/`expressionsMenu`/`animatorController`) are
resolved by building a guid→path index from the `.meta` files under `Assets/` and `Packages/`.
Package contents are not linted, but the menu, parameters, and controllers a descriptor uses from a
package are read so the cross-checks see them. Packages from Unity's own registry live in `Library/`
and aren't indexed. Note: a Unity guid is 32
hex characters and is parsed as a *string*; a reference with only a local `fileID` (no guid)
cannot be resolved across files and is skipped rather than flagged.

`.controller` files are parsed by `avatar-unity-asset` into a typed `AnimatorController`. A
controller is one Unity-YAML stream of objects linked by local `fileID`s — the controller itself
(class 91), its state machines (1107), states (1102), transitions (1101/1109) and blend trees
(206). The animator rules (`VRC04x`) aggregate the relevant fields across those objects by class
id rather than rebuilding the full graph, which keeps them robust to SDK drift. The parameter
checks are controller-internal (Unity itself requires a referenced parameter to be declared), so
they don't need a built-in allow-list.

## valueType encoding

`valueType` in `VRCExpressionParameters`: `0 = Int`, `1 = Float`, `2 = Bool`.

## Scope / not yet covered

Current scope: Expression Parameters/Menus (`*.asset`); the VRC Avatar Descriptor in
prefabs/scenes (expression + playable-layer references, viseme lip-sync incl. per-entry checks
and the viseme↔source-FBX morph-channel cross-check, eye-look config, a cross-check that
expression parameters are actually wired to the avatar's animator controllers,
and avatar-level Write-Defaults consistency); animator
controllers (`.controller`: parameter references, default states, Write Defaults consistency,
duplicate parameters); **animation clips** (`.anim`: missing/unassigned state motions, FX-layer
transform/muscle curves, empty clips — `VRC046`–`VRC049`); and **PhysBones / Avatar Dynamics** in
prefabs/scenes (`VRC05x`: root resolution, zero-transform PhysBones, unwired collider slots, mobile
hard caps); **contacts** and other components of an avatar (`VRC054`–`VRC059`, `VRC065`, `VRC066`);
and **parameter drivers** (`VRC070`), plus project/VPM info. See `PLAN.md` for the roadmap.

### Contacts (`VRC054`–`VRC059`)

A contact is a `MonoBehaviour` with `collisionTags`; only receivers carry `receiverType`. These rules
look at an avatar's own contacts, not at every prefab or scene: in a world, Udon can set the tags at
runtime and a receiver raises events rather than setting a parameter. Objects tagged `EditorOnly`,
which Unity leaves out of a build, are not part of the avatar here or in `avatar stats`.

### PhysBone (Avatar-Dynamics) recognition (`VRC05x`)

PhysBones are recognized **structurally** (a `MonoBehaviour` carrying `endpointPosition` or
`multiChildType`), never by `m_Script` guid — the same code `avatar stats` uses
(`avatar_vrc_descriptor::dynamics`). A PhysBone's root
is its `rootTransform` when set, else the transform on its own GameObject; the affected-transform
count walks the transform hierarchy under that root (descendants minus `ignoreTransforms`, plus one
endpoint per chain tip when `endpointPosition` is non-zero), mirroring the stats estimate. These
checks read the prefab/scene's class-114 PhysBone bodies and class-4 transforms directly (the things
the descriptor/menu/parameter `extract` step discards).

### The expression-parameter ↔ animator cross-check (`VRC036`/`037`)

The descriptor's playable layers point at animator controllers by guid; `VRC036`/`037` resolve
those (skipping `isDefault` layers, which use VRChat's built-in controllers that aren't in the
project) and compare the union of their declared parameters against the avatar's Expression
Parameters. A name with no match anywhere is `VRC036` (forgotten wiring — hedged, since OSC/contacts
or build-time tools can supply it); a name that matches with a different type is `VRC037` (advisory,
since VRChat converts between them). The
check is skipped entirely when no playable-layer controller resolves (nothing to conclude from).

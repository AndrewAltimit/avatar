# Armature repair (`avatar armature fix`)

`avatar armature fix <model.fbx>` plans — and, with `-o`, writes — repairs that make a non-standard
humanoid rig import cleanly into Unity. It is implemented by the `repair` module of
`avatar-armature` (planning) over the `FbxDocument` write API of `avatar-fbx` (mutation +
serialization).

```sh
avatar armature fix model.fbx                 # dry run: print the plan
avatar armature fix model.fbx -o fixed.fbx    # apply native repairs and write fixed.fbx
avatar armature fix model.fbx --json          # machine-readable plan
```

The command is a **dry run by default**: without `-o` it only prints the plan. It refuses to
overwrite the input file unless `--force` is given.

## What it repairs

Repairs are tiered by how confidently they can be applied without re-transforming geometry.

| Class | Applied? | What it does |
|-------|----------|--------------|
| **Rename** | natively | Renames each uniquely-mapped bone to its canonical Unity humanoid name (e.g. `mixamorig:LeftArm` → `LeftUpperArm`). This is what makes Unity's humanoid auto-mapper succeed. |
| **Reparent** | **flagged only** | Detects a bone wired onto the wrong humanoid parent (see below) and reports it. Conservative — most clean rigs flag zero reparents. |
| **Normalize** (scale / orientation) | **flagged only** | A `UnitScaleFactor` that is no standard unit of length, or a non-Y-up `UpAxis` is *reported* but not changed. |

For a stock Mixamo skeleton (correct hierarchy, non-canonical names) the renames alone are what
Unity's humanoid auto-mapper keys on, so `fix -o` produces a directly importable rig.

### Why renaming is safe

FBX skin clusters and animation curves reference bones by **object id** (through the `Connections`
graph), never by name. `rename_object` rewrites only a `Model`'s `Name\0\1Class` attribute, so
skinning and animation inside the file are untouched — only the human-facing bone name (the one
Unity's avatar mapper reads) changes.

### Why reparenting is flagged, not applied

The mapper already knows which bone occupies each humanoid slot. For each slot, `fix` computes the
*expected* humanoid parent from a fixed topology table (with the standard fallbacks: no shoulder →
the arm hangs off the upper torso; no upper chest → chest/spine; etc.). It reports a reparent
**only** when:

- the expected parent bone is itself present and unambiguous, **and**
- the bone's current parent is either missing, or a *different* mapped humanoid bone (clearly wrong
  wiring) — never an unmapped intermediate (a twist or accessory bone we shouldn't cut through).

But unlike a rename, a reparent is **not auto-applied**. In FBX a bone's world rest position is its
parent's world transform composed with the bone's own *local* transform. Re-pointing only the `OO`
connection leaves that local transform untouched — it was authored against the *old* parent — so the
bone's world rest pose shifts, which breaks the bind pose Unity reads to build the humanoid. A
correct reparent recomposes the local transform against the new parent, including the
`PreRotation` / pivot stack Mixamo/Maya rigs emit. That is a geometry transform (Blender territory,
`PLAN.md` §8), not a metadata relabel, so `fix` surfaces the mis-wiring as a flag and leaves it for a
DCC tool. (The low-level `FbxDocument::reparent_object` primitive exists and is correct as a raw
connection edit — it is simply not wired into `apply_plan` until transform recomposition lands.)

A correctly-built rig (e.g. a stock Mixamo skeleton) flags **no** reparents.

### Which unit scales are flagged

`UnitScaleFactor` is the size of one file unit in **centimetres**
([Autodesk](https://help.autodesk.com/cloudhelp/2020/ENU/FBX-API-Reference/cpp_ref/class_fbx_system_unit.html)).
`1` (centimetres: Maya, Mixamo, Blender's default *All Local* scaling) and `100` (metres: Blender's
*FBX All*) are both everyday exports, as are millimetres, inches, decimetres, feet, and yards. Unity's
**Convert Units** turns whichever it is into metres
([`fileScale`](https://docs.unity3d.com/ScriptReference/ModelImporter-fileScale.html)), so none of
them is flagged. Any other value usually means an export scale was folded into the unit, and the
model is likely to come in at an unexpected size.

### Why scale / orientation are only flagged

`UnitScaleFactor` and `UpAxis` are *metadata that describes the coordinate data*. Flipping the flag
without re-transforming vertices, bind poses, and keyframes would misrepresent the model (it would
import at the wrong size or lying on its side). A correct fix re-transforms the skinned geometry —
the kind of mutation that belongs in a Blender headless pass (see `PLAN.md` §8), not a metadata
edit. So `fix` surfaces these as flags and leaves them for you to resolve in your DCC tool.

## The Blender-script route (`--blender-script`)

The flagged repairs aren't a dead end: `avatar armature fix model.fbx --blender-script fix.py`
emits a **headless Blender Python script** that applies the *whole* plan — renames, geometry-aware
reparents, and scale/orientation baking — in one pass (`avatar_armature::blender_script`, the
PLAN §7 **[decided]** fallback). Run it with:

```sh
blender --background --python fix.py
```

Why Blender can apply what the FBX writer only flags:

- **Reparents** — Blender edit-bones store *absolute* rest transforms, so setting
  `edit_bones[b].parent` preserves the bone's world rest pose by construction; that is exactly the
  "recompose the local transform against the new parent" a bare `OO` connection edit cannot do.
- **Scale / orientation** — the importer normalizes into Blender's meter/Z-up world;
  `transform_apply` bakes that conversion into the data (emitted only when a normalization flag is
  present), and the export uses Unity-friendly settings (`FBX_SCALE_ALL`, no leaf bones).
- **Renames** run first inside the script (Blender propagates them to skin vertex groups), so the
  script is self-contained on the *original* FBX — no prior `-o` pass needed — and the reparent
  list can use canonical humanoid names.

`--blender-output OUT.fbx` sets the script's export path (default `<input>.fixed.fbx`). The script
is deterministic text and is never executed by the tool; like the native writer, its final
acceptance (the exported FBX importing as a valid humanoid) is the Unity/Blender manual step or
the Unity-acceptance workflow.

## The FBX writer

`FbxDocument` (in `avatar-fbx`) keeps the file's bytes next to `fbxcel`'s decoded node `Tree`. Edits
go to the tree by object id; saving copies the original bytes, replaces only the edited attributes,
and shifts the node offsets behind them (`splice.rs`). An unedited document is written back byte for
byte. Arrays keep their compression, so a repaired file is about the size of the original.

**The footer code.** Every binary FBX ends with a 16-byte code computed from its `CreationTime`.
Autodesk's FBX SDK, which Unity's importer is built on, checks it and refuses a file where it doesn't
match with "File is corrupted". Until 2026-12 this crate serialized through `fbxcel`'s `write_tree`,
which writes a constant there, so **every FBX it wrote was unreadable to the SDK**; that is the
likely cause of the rewritten avatar that imported invisible in Unity 2022.3 (2026-08-18). `fbxcel`
itself, Blender and this repo's own readers don't check the code, so nothing here noticed. To heal a
file written back then, save it again with any edit command: the constant is recognized and
replaced with the right code.

**What is verified.** A Blender 5.0 export with a skinned, blendshaped, two-material mesh, put through
`armature fix` and `fbx reslot`, loads in FBX SDK 2020.2 and passes its scene check with the same
geometry, skin weights and shapes as the original, and in Blender. In the test suite, edits are
compared byte for byte with a from-scratch serialization of the edited tree, for 32- and 64-bit
files (`crates/fbx/tests/write_back.rs`); `avatar-armature`'s `tests/synthetic_fix.rs` runs
plan → apply → write → reload; an `AVATAR_SAMPLE_FBX`-gated test does so on a real file.
**Not yet repeated:** the import into the Unity editor itself. Look at the avatar there before
replacing the original.

## Beyond the armature: `avatar fbx reslot` (per-polygon material slots)

The same writer carries the one *mesh* edit that keeps coming up on converted avatars: a region
of polygons on the wrong material — an MMD-conversion strand on the hair material whose emission
map makes it glow where the rest of the scalp is black. `avatar fbx reslot <fbx> --mesh <Model>
--to-slot N [--from-slot M] [--near-bone BONE --radius R] [--min-z Z] [--max-z Z] [--exclude-bone
GLOB [--exclude-weight W]] [--brighter-than TEXTURE.png:LUM] [--any-corner] -o out.fbx` selects
triangles (all given criteria must hold: currently on slot M; centroid — or, with `--any-corner`,
nearest corner — within R of a bone's bind position; height band; not skinned to an excluded
bone; brighter than LUM at any corner or the centroid of the given texture, i.e. "the ones lit
by this emission map") and rewrites their polygons' entries in `LayerElementMaterial` to slot N
(`FbxDocument::set_polygon_materials`; `RawMesh::polygon_of_triangle` maps triangles back to
polygons; an `AllSame` layer is expanded to `ByPolygon`). Slots index the materials connected to
the model in connection order — the same order Unity's renderer lists them, so `--to-slot 10` on
a mesh whose 11th material is a plain black one is a pure "make this black" with no texture or
mesh-topology change. Nothing else in the file is touched (materials, skin, blendshapes, the
armature). Preview the selection before writing: `avatar render --avatar out.fbx
--material-texture "HairMat=Hair_Emission.png" --material-texture "BlackMat=black.png"` draws
each material with the given image, so the glow map itself becomes the diffuse and the moved
polygons show black exactly where in-game will.

**`--uv-mask MASK.png [--uv-mask-size N]`** writes, instead of (or as well as) the FBX, a mask
of the selected triangles' UV footprint — white where they sample — and reports every
*unselected* triangle **on the same material slot** that overlaps it (with centroid position),
i.e. exactly what a texture edit under the mask would also hit. That is the texture-side route
when the FBX can't be rewritten: rasterize the offending polygons, check the overlap list is
geometry you're happy to change too, dilate a couple of pixels, paint the map (black in an
emission map) under it. Different slots sample different textures, so only same-slot overlaps
matter. This is how the mikunpc crown was fixed after the FBX route failed to import.

**`avatar fbx blendshapes <fbx> [--filter NAME] [--uv-mask DIR [--uv-mask-size N]] [--json]`**
is the read-only companion for emote shading bugs: it lists every blendshape channel with the
**material slots its target vertices render with** (`FbxDocument::blendshape_target_indexes` —
the union of the channel's `Shape` geometries' `Indexes` arrays — joined to
`RawMesh::material_of_triangle`); `--uv-mask` also writes, per channel and slot, a PNG of the
touched triangles' UV footprint — exactly which texels of that slot's texture the shape's
geometry samples (how the mikunpc blush band was pinned to the overlay sheet's stroke strip, and
its triangle count exposed as stacked MMD layer quads). A shape that slides
hidden geometry into view (an MMD cheek-blush or tear overlay) renders with whatever material
that geometry's slot carries; when the emote shows an opaque white patch, this command names the
material to fix (on mikunpc: `Cheek Blush`/`Blue Fading`/`Cold Sweat` all sit on the one overlay
slot, whose Unity material had lost its transparent preset in the unitypackage export).

## Acceptance: what's proven, and the last mile

Confidence in `armature fix` comes in three layers:

1. **Automated, in-repo (green in CI).** The Rust tests above prove the writer produces a parseable
   binary FBX, that renames persist by object id, that re-planning is idempotent, and that flagged
   edits are never silently applied. The `avatar-cli` exit-code tests (`tests/exit_codes.rs`) drive
   the real binary and assert `armature check` exits non-zero when a required bone is missing — so a
   repaired rig can gate a pipeline. None of this needs Unity.

2. **Automated Unity acceptance (opt-in CI).** The `Unity acceptance` workflow
   (`.github/workflows/unity-acceptance.yml`) runs the *last mile* headlessly: it emits a broken
   Mixamo-named rig (`cargo run -p avatar-fbx --example emit_broken_rig`), repairs it with
   `armature fix`, then imports the result into a real Unity editor (GameCI's x86_64 Docker image)
   and asserts the generated avatar is a valid Humanoid (`Avatar.isValid && isHuman`) with no manual
   bone assignment, via `acceptance/unity/Assets/Editor/HumanoidAcceptance.cs`. It runs on
   `ubuntu-latest` (amd64) — no local Unity of any architecture is involved — and self-skips until a
   `UNITY_LICENSE` secret is configured. Unity retired web activation for *Personal* (free)
   licenses and ships no arm64 Linux Hub, so `scripts/acquire-unity-license.sh` mints the `.ulf`
   locally (your account credentials never touch a runner; only the expiring `.ulf` is uploaded).
   The acceptance fixture is a *skeleton only*: if a Unity run rejects a mesh-less skeleton, the
   follow-up is to extend `emit_broken_rig` with a one-triangle skinned mesh.

3. **The interactive last mile remains yours.** Confirming a *specific real avatar* imports cleanly,
   and the VRChat SDK upload itself, still belong to the Unity editor and an interactive VRChat
   login, which these tools deliberately don't own (see `PLAN.md` §1, §5). The manual procedure
   below reproduces the automated check by hand; record real runs in the ledger.

### Reproducing the manual acceptance check

```sh
# 1. Produce a repaired FBX from a non-standard rig (e.g. a raw Mixamo export).
cargo run -p avatar-cli -- armature fix path/to/raw.fbx -o /tmp/fixed.fbx

# 2. Sanity-check the artifact before touching Unity: it should now be humanoid-ready (exit 0),
#    with canonical bone names.
cargo run -p avatar-cli -- armature check /tmp/fixed.fbx
```

Then, in Unity (with the VRChat SDK present):

3. Import `/tmp/fixed.fbx`. In the model importer, set **Rig → Animation Type → Humanoid**,
   **Avatar Definition → Create From This Model**, and click **Apply**.
4. Open **Configure…** and confirm Unity mapped the full required bone set (Hips, Spine, Head, both
   arms/hands, both legs/feet) **with no manual assignment** and reports a valid avatar.
5. Record the outcome in the ledger below (Unity version, SDK version, source rig, result, notes).

> Note on **scale**: leave the importer's **Convert Units** on and **Scale Factor** at `1`. Stock
> Mixamo is a centimetre file (`UnitScaleFactor` `1`) and imports at human size that way. `fix` never
> changes `UnitScaleFactor`; correcting an odd one is the geometry transform it deliberately leaves
> to Blender (`PLAN.md` §8).

### Acceptance ledger

Record each verified import here so the proof is durable and not re-litigated. The `Unity acceptance`
workflow above is the standing automated proof once `UNITY_LICENSE` is set; this table is for the
first green run of that workflow and for any manual imports of *real* avatars.

| Date | Unity | VRChat SDK | Source rig | Result | Notes |
|------|-------|------------|------------|--------|-------|
| _pending_ | 2022.3.22f1 | — | `emit_broken_rig` → `fix -o` (CI) | _not yet run_ | First target: the headless `Unity acceptance` workflow. Skeleton-only fixture. |
| _pending_ | — | — | `samples/SambaDancing.fbx` → `fix -o` | _not yet run_ | Manual import of a real rig. Renames applied (24). |

When you record a row, also update `PLAN.md` §8 (the residual "manual Unity import" risk note) to
point at it.

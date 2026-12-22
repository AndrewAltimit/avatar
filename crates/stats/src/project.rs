//! Component- and geometry-side performance stats from a Unity project: walk the prefabs/scenes,
//! find the ones that define an avatar (carry a VRC Avatar Descriptor), and rank the avatar against
//! VRChat's limits.
//!
//! Three things are measured per avatar:
//! - **Components**, counted by stable Unity **class id** (renderers, particles, lights, …) and —
//!   for the VRChat dynamics `MonoBehaviour`s, like `avatar-vrc-descriptor` — **structurally** by
//!   their distinctive serialized fields ([`avatar_vrc_descriptor::dynamics`]).
//! - **Triangles**, by resolving each renderer's mesh reference (`m_Mesh` guid) through the
//!   project's `.meta` index to its **source FBX**, loading it, and summing its triangles. Distinct
//!   source files are counted once (so an avatar split into several renderers over one body FBX
//!   counts that FBX's geometry once). Meshes that don't resolve to an FBX (built-in/baked `.asset`
//!   meshes) are reported as unresolved rather than silently dropped.
//! - **Bones**, from the union of distinct `m_Bones` transforms across the skinned mesh renderers —
//!   exactly what VRChat counts, straight from the prefab.
//!
//! - **PhysBone affected-transform & collision-check counts**, by walking the transform hierarchy
//!   under each PhysBone's `rootTransform` (its descendants, minus `ignoreTransforms` subtrees, plus
//!   an endpoint per chain tip when `endpointPosition` is set) and multiplying by the colliders
//!   assigned to that PhysBone — VRChat's two Avatar-Dynamics cost metrics.
//!
//! - **Total particle count**, the sum of every `ParticleSystem`'s max particles.
//! - **Constraint count & depth**, by tallying Unity and VRChat constraints and walking the
//!   constraint→source graph for the longest chain of constraints that drive one another.
//!
//! Scope: each avatar is counted over the whole file that declares it — accurate for the common
//! "one avatar per prefab" case. Nested prefab/model instances are *not* expanded: their content is
//! in other assets, so a report on a file that nests any says so in `not_evaluated`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::Result;
use avatar_unity_yaml::{
    DiskSource, ProjectSource, UnityFile, Yaml, build_project_guid_index, field_i64, meta_path,
    par_map, relative,
};
use avatar_vpm::UnityProject;
use avatar_vrc_descriptor::dynamics::{
    Constraints, PhysBoneDynamics, VrcComponent, nested_instance_count, resolve_constraints,
    resolve_physbone_dynamics,
};
use avatar_vrc_descriptor::{AssetRef, VrcAsset, extract};

use crate::texture::estimate_bytes;
use crate::{Metric, MetricStat, PerfReport, Platform};

/// Metrics VRChat ranks that the project view never measures. An individual metric also *adds* a
/// note when its inputs were incomplete (a lower bound), via [`Counts::into_report`].
const PROJECT_NOT_EVALUATED: &[&str] = &[
    "Bounds Size",
    "Face Tracking Operations",
    "Forwarded Parameters",
];

/// Maps each asset GUID to the file it describes (`.meta` minus the `.meta` suffix).
type GuidIndex = HashMap<String, PathBuf>;
/// Caches triangle counts per source FBX path, so a body FBX shared by several renderers /
/// several avatars in one project is loaded once.
type TriangleCache = HashMap<PathBuf, Option<u64>>;
/// Caches the texture GUIDs referenced by each material (keyed by material GUID).
type MaterialCache = HashMap<String, Vec<String>>;
/// Caches estimated `(PC, Android)` VRAM bytes per texture (keyed by texture GUID; `None` =
/// couldn't estimate).
type TextureCache = HashMap<String, Option<(u64, u64)>>;

/// The shared, per-project resolution caches threaded through every avatar in one analysis.
struct Resolver<'a> {
    source: &'a dyn ProjectSource,
    triangles: TriangleCache,
    materials: MaterialCache,
    textures: TextureCache,
}

impl<'a> Resolver<'a> {
    fn new(source: &'a dyn ProjectSource) -> Self {
        Resolver {
            source,
            triangles: TriangleCache::default(),
            materials: MaterialCache::default(),
            textures: TextureCache::default(),
        }
    }

    /// Triangle count of an FBX, loaded at most once per path.
    fn fbx_triangles(&mut self, path: &Path) -> Option<u64> {
        if let Some(cached) = self.triangles.get(path) {
            return *cached;
        }
        let count =
            self.source.open(path).ok().and_then(|file| {
                avatar_fbx::count_triangles(file, &path.display().to_string()).ok()
            });
        self.triangles.insert(path.to_path_buf(), count);
        count
    }

    /// The texture GUIDs a material (by guid) references, via its `m_SavedProperties.m_TexEnvs`.
    fn material_textures(&mut self, mat_guid: &str, guids: &GuidIndex) -> &[String] {
        let source = self.source;
        self.materials
            .entry(mat_guid.to_string())
            .or_insert_with(|| {
                guids
                    .get(mat_guid)
                    .and_then(|path| source.read_text(path))
                    .and_then(|text| UnityFile::parse(&text).ok())
                    .map(|file| texture_guids_of_material(&file))
                    .unwrap_or_default()
            })
    }

    /// Estimated `(PC, Android)` VRAM (bytes) for a texture by guid, computed once and cached.
    fn texture_bytes(&mut self, tex_guid: &str, guids: &GuidIndex) -> Option<(u64, u64)> {
        if let Some(cached) = self.textures.get(tex_guid) {
            return *cached;
        }
        let bytes = guids.get(tex_guid).and_then(|image_path| {
            // The import settings live in the sibling `<image>.meta`; defaults if it's absent.
            let meta = self
                .source
                .read_text(&meta_path(image_path))
                .unwrap_or_default();
            let image = self.source.read(image_path).ok()?;
            // Both platforms share the same image; they differ only in compression format.
            let pc = estimate_bytes(image_path, &image, &meta, Platform::Pc)?;
            let android = estimate_bytes(image_path, &image, &meta, Platform::Android)?;
            Some((pc, android))
        });
        self.textures.insert(tex_guid.to_string(), bytes);
        bytes
    }
}

/// Compute performance stats for every avatar in the Unity project at or above `path`. Returns one
/// [`PerfReport`] per prefab/scene that contains a VRC Avatar Descriptor; empty if none are found.
pub fn analyze_project(path: &Path) -> Result<Vec<PerfReport>> {
    analyze_project_in(&DiskSource, &UnityProject::discover(path)?)
}

/// [`analyze_project`] over any [`ProjectSource`] — e.g. an unextracted `.unitypackage`.
pub fn analyze_project_in(
    source: &dyn ProjectSource,
    project: &UnityProject,
) -> Result<Vec<PerfReport>> {
    let files = source.walk(&project.assets_dir());
    let guids = build_project_guid_index(source, &project.root, &files);
    let mut resolver = Resolver::new(source);

    let candidates: Vec<&PathBuf> = files.iter().filter(|p| is_scene_or_prefab(p)).collect();
    // Only avatar-defining files are kept; the rest are dropped as soon as they are parsed.
    let avatars = par_map(&candidates, |path| {
        // One bad byte shouldn't hide an avatar, so decode leniently, as lint does.
        let bytes = source.read(path).ok()?;
        let text = String::from_utf8_lossy(&bytes);
        // Few files declare an avatar, and parsing a big scene to find that out is slow. These are
        // the fields a descriptor is recognized by.
        if !(text.contains("baseAnimationLayers") && text.contains("ViewPosition")) {
            return None;
        }
        let (file, failures) = UnityFile::parse_reporting(&text);
        let label = avatar_label(&file)?;
        Some((*path, file, failures.len(), label))
    });

    let mut reports = Vec::new();
    for (file_path, file, skipped, avatar) in avatars.into_iter().flatten() {
        let mut counts = Counts::of(&file);
        counts.unparsed_objects = skipped;
        let geometry = resolve_geometry(&file, &guids, &mut resolver);
        let texture_memory = resolve_texture_memory(&file, &guids, &mut resolver);
        let bones = bone_count(&file);
        let dynamics = resolve_physbone_dynamics(&file);
        let particles = resolve_particles(&file, &guids, &mut resolver);
        let constraints = resolve_constraints(&file);
        let source = format!("{} ({avatar})", relative(&project.root, file_path));
        reports.push(counts.into_report(
            source,
            &geometry,
            &texture_memory,
            bones,
            &dynamics,
            &particles,
            &constraints,
        ));
    }

    Ok(reports)
}

/// The avatar's name if this file declares one (carries a VRC Avatar Descriptor), else `None`.
fn avatar_label(file: &UnityFile) -> Option<String> {
    extract(file).into_iter().find_map(|asset| match asset {
        VrcAsset::Descriptor(d) => Some(
            d.asset_name
                .unwrap_or_else(|| "Avatar Descriptor".to_string()),
        ),
        _ => None,
    })
}

/// The triangle side of an avatar, resolved through the project's mesh references.
struct Geometry {
    /// Triangles summed across the distinct source FBX files the avatar's meshes resolve to.
    triangles: u64,
    /// Mesh references that did not resolve to a readable FBX (built-in / baked `.asset` meshes, or
    /// a missing guid) — their triangles are not included, so `triangles` is a lower bound.
    unresolved_meshes: usize,
}

/// Resolve every renderer's mesh reference to its source FBX and sum triangles. Skinned mesh
/// renderers (class 137) carry `m_Mesh` directly; mesh renderers (class 23) read it from the
/// sibling mesh filter (class 33), so both `m_Mesh`-bearing classes are gathered.
fn resolve_geometry(file: &UnityFile, guids: &GuidIndex, resolver: &mut Resolver) -> Geometry {
    let mut seen_files: HashSet<PathBuf> = HashSet::new();
    let mut triangles = 0u64;
    let mut unresolved = 0usize;

    for doc in &file.documents {
        if !matches!(doc.class_id, 137 | 33) {
            continue;
        }
        let mesh = AssetRef::parse(&doc.body["m_Mesh"]);
        if !mesh.is_set() {
            continue; // no mesh assigned on this renderer.
        }
        match mesh.guid.as_deref().and_then(|g| guids.get(g)) {
            Some(path) if is_fbx(path) => {
                // Count each distinct source FBX once (its triangles cover all its sub-meshes).
                if seen_files.insert(path.clone()) {
                    match resolver.fbx_triangles(path) {
                        Some(n) => triangles += n,
                        None => unresolved += 1, // FBX failed to load/parse.
                    }
                }
            }
            _ => unresolved += 1, // unknown guid, or a non-FBX (baked/built-in) mesh.
        }
    }

    Geometry {
        triangles,
        unresolved_meshes: unresolved,
    }
}

/// VRChat's bone count: distinct bone transforms across all skinned mesh renderers (`m_Bones`).
fn bone_count(file: &UnityFile) -> u64 {
    let mut bones: HashSet<i64> = HashSet::new();
    for doc in &file.documents {
        if doc.class_id != 137 {
            continue;
        }
        let Some(list) = doc.body["m_Bones"].as_vec() else {
            continue;
        };
        for bone in list {
            match field_i64(bone, "fileID") {
                Some(id) if id != 0 => {
                    bones.insert(id);
                }
                _ => {}
            }
        }
    }
    bones.len() as u64
}

fn is_fbx(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("fbx"))
}

/// The total particle count across the avatar's particle systems, plus the mesh-particle polygon
/// cost and the trail/collision tallies.
struct Particles {
    /// Σ over `ParticleSystem`s of `maxNumParticles`.
    total: u64,
    /// Particle systems with no readable `InitialModule` — they contribute nothing, so `total` is
    /// a lower bound.
    unparsed: usize,
    /// Σ over mesh-mode particle renderers of `mesh triangles × the sibling system's max
    /// particles` — VRChat's "Mesh Particle Active Polys".
    mesh_particle_triangles: u64,
    /// Particle systems with a `TrailModule.enabled: 1`.
    trail_systems: u64,
    /// Particle systems with a `CollisionModule.enabled: 1`.
    collision_systems: u64,
    /// Mesh-mode particle renderers whose mesh reference didn't resolve to a readable FBX — their
    /// polygons are omitted, so `mesh_particle_triangles` is a lower bound.
    unresolved_mesh_particles: usize,
}

/// Sum the avatar's particles. VRChat ranks "the sum of maxParticles across all particle systems"
/// (<https://creators.vrchat.com/avatars/avatar-performance-ranking-system/>), whatever the emission
/// rate would actually keep alive.
///
/// It also tallies the **mesh-particle polygon cost** and the **trail/collision modules**. The
/// `ParticleSystem` (class 198) and its `ParticleSystemRenderer` (class 199) sit on the same
/// GameObject; they're paired by GameObject fileID. For each mesh-mode renderer
/// (`m_RenderMode: 4`), the polygon cost is the triangles of its `m_Mesh` (resolved to a source FBX
/// via the `.meta` index, like [`resolve_geometry`]) × the sibling system's max particles.
/// `TrailModule`/`CollisionModule` `enabled: 1` increment the flag counters.
fn resolve_particles(file: &UnityFile, guids: &GuidIndex, resolver: &mut Resolver) -> Particles {
    let mut total = 0u64;
    let mut unparsed = 0usize;
    let mut trail_systems = 0u64;
    let mut collision_systems = 0u64;
    // GameObject fileID → that system's max particles (for the renderer pairing).
    let mut particles_on_gameobject: HashMap<i64, u64> = HashMap::new();

    for doc in &file.documents {
        if doc.class_id != 198 {
            continue; // not a ParticleSystem.
        }
        let max = max_particles(&doc.body);
        match max {
            Some(n) => total += n,
            None => unparsed += 1,
        }
        if let Some(go) = field_i64(&doc.body["m_GameObject"], "fileID") {
            particles_on_gameobject.insert(go, max.unwrap_or(0));
        }
        if module_enabled(&doc.body["TrailModule"]) {
            trail_systems += 1;
        }
        if module_enabled(&doc.body["CollisionModule"]) {
            collision_systems += 1;
        }
    }

    // Mesh-particle polygons: pair each mesh-mode ParticleSystemRenderer (199) with its sibling
    // system (198) by GameObject, resolve the renderer's mesh to an FBX, and weight by particles.
    let mut mesh_particle_triangles = 0u64;
    let mut unresolved_mesh_particles = 0usize;
    for doc in &file.documents {
        if doc.class_id != 199 {
            continue; // not a ParticleSystemRenderer.
        }
        // m_RenderMode is a bare scalar (4 = Mesh); only Mesh mode contributes polygons.
        if doc.body["m_RenderMode"].as_i64() != Some(4) {
            continue;
        }
        // The mesh: `m_Mesh`, falling back to the first non-null `m_Meshes` entry.
        let mut mesh = AssetRef::parse(&doc.body["m_Mesh"]);
        if !mesh.is_set()
            && let Some(list) = doc.body["m_Meshes"].as_vec()
            && let Some(found) = list.iter().map(AssetRef::parse).find(|m| m.is_set())
        {
            mesh = found;
        }
        if !mesh.is_set() {
            continue; // no mesh assigned — nothing to count.
        }
        let particles = field_i64(&doc.body["m_GameObject"], "fileID")
            .and_then(|go| particles_on_gameobject.get(&go).copied())
            .unwrap_or(0);
        match mesh.guid.as_deref().and_then(|g| guids.get(g)) {
            Some(path) if is_fbx(path) => match resolver.fbx_triangles(path) {
                Some(tris) => mesh_particle_triangles += tris.saturating_mul(particles),
                None => unresolved_mesh_particles += 1, // FBX failed to load/parse.
            },
            _ => unresolved_mesh_particles += 1, // unknown guid, or a non-FBX (baked/built-in) mesh.
        }
    }

    Particles {
        total,
        unparsed,
        mesh_particle_triangles,
        trail_systems,
        collision_systems,
        unresolved_mesh_particles,
    }
}

/// `true` if a particle sub-module (e.g. `TrailModule`/`CollisionModule`) is present with
/// `enabled: 1`.
fn module_enabled(module: &Yaml) -> bool {
    !module.is_badvalue() && field_i64(module, "enabled") == Some(1)
}

/// A `ParticleSystem`'s `maxNumParticles`, or `None` without a readable `InitialModule`.
fn max_particles(body: &Yaml) -> Option<u64> {
    let init = &body["InitialModule"];
    init.as_hash()?;
    // Unity's own default is 1000.
    Some(field_i64(init, "maxNumParticles").unwrap_or(1000).max(0) as u64)
}

/// The texture-memory side of an avatar (PC + Android), resolved through its materials' textures.
struct TextureMemory {
    /// Estimated PC VRAM (bytes) summed over the avatar's distinct textures.
    pc_bytes: u64,
    /// Estimated Android VRAM (bytes) — same textures, recompressed to ASTC/ETC2.
    android_bytes: u64,
    /// Distinct textures whose VRAM couldn't be estimated (unreadable/unsupported image, missing
    /// guid) — their bytes are omitted, so the totals are a lower bound.
    unresolved: usize,
}

/// Walk renderer → material guid → `.mat` texture refs → texture file, estimating per-platform VRAM
/// for each distinct texture (deduped across materials, so a texture shared by several materials
/// counts once — as VRChat counts unique texture objects).
fn resolve_texture_memory(
    file: &UnityFile,
    guids: &GuidIndex,
    resolver: &mut Resolver,
) -> TextureMemory {
    // Distinct material guids referenced by the avatar's renderers.
    let mut material_guids: HashSet<String> = HashSet::new();
    for doc in &file.documents {
        if !matches!(doc.class_id, 137 | 23) {
            continue;
        }
        if let Some(list) = doc.body["m_Materials"].as_vec() {
            for m in list {
                if let Some(g) = AssetRef::parse(m).guid {
                    material_guids.insert(g);
                }
            }
        }
    }

    // Distinct textures across those materials.
    let mut texture_guids: HashSet<String> = HashSet::new();
    for mat_guid in &material_guids {
        for tex in resolver.material_textures(mat_guid, guids) {
            texture_guids.insert(tex.clone());
        }
    }

    let mut pc_bytes = 0u64;
    let mut android_bytes = 0u64;
    let mut unresolved = 0usize;
    for tex_guid in &texture_guids {
        match resolver.texture_bytes(tex_guid, guids) {
            Some((pc, android)) => {
                pc_bytes += pc;
                android_bytes += android;
            }
            None => unresolved += 1,
        }
    }

    TextureMemory {
        pc_bytes,
        android_bytes,
        unresolved,
    }
}

/// Extract every assigned texture's guid from a parsed `.mat` file's `m_TexEnvs`.
fn texture_guids_of_material(file: &UnityFile) -> Vec<String> {
    let mut out = Vec::new();
    for doc in &file.documents {
        if doc.class_id != 21 {
            continue; // not a Material.
        }
        let Some(envs) = doc.body["m_SavedProperties"]["m_TexEnvs"].as_vec() else {
            continue;
        };
        for entry in envs {
            // Each entry is a single-key map `{ _PropName: { m_Texture: {guid}, ... } }`.
            let Some(hash) = entry.as_hash() else {
                continue;
            };
            for value in hash.values() {
                if let Some(guid) =
                    avatar_unity_yaml::ref_guid(value, "m_Texture").filter(|s| !s.is_empty())
                {
                    out.push(guid.to_string());
                }
            }
        }
    }
    out
}

/// Component tallies for one avatar.
#[derive(Default)]
struct Counts {
    skinned_meshes: u64,
    basic_meshes: u64,
    material_slots: u64,
    particle_systems: u64,
    lights: u64,
    audio_sources: u64,
    trail_renderers: u64,
    line_renderers: u64,
    cloths: u64,
    rigidbodies: u64,
    physics_colliders: u64,
    animators: u64,
    physbones: u64,
    physbone_colliders: u64,
    contacts: u64,
    raycasts: u64,
    /// Nested prefab/model instances, whose content isn't in the file.
    nested_instances: usize,
    /// Objects skipped because their YAML didn't parse.
    unparsed_objects: usize,
}

impl Counts {
    fn of(file: &UnityFile) -> Self {
        let mut c = Counts {
            nested_instances: nested_instance_count(file),
            ..Counts::default()
        };
        for doc in &file.documents {
            // Stable Unity class ids (https://docs.unity3d.com/Manual/ClassIDReference.html).
            match doc.class_id {
                137 => {
                    c.skinned_meshes += 1; // SkinnedMeshRenderer
                    c.material_slots += materials_len(&doc.body);
                }
                23 => {
                    c.basic_meshes += 1; // MeshRenderer
                    c.material_slots += materials_len(&doc.body);
                }
                198 => {
                    c.particle_systems += 1; // ParticleSystem
                    // VRChat's definition: "Particle Systems will use one material slot, Particle
                    // System with trails use two, and Line Renderers use one". It is silent on
                    // trail renderers, so those aren't counted.
                    c.material_slots += 1 + u64::from(module_enabled(&doc.body["TrailModule"]));
                }
                108 => c.lights += 1,         // Light
                82 => c.audio_sources += 1,   // AudioSource
                96 => c.trail_renderers += 1, // TrailRenderer
                120 => {
                    c.line_renderers += 1; // LineRenderer
                    c.material_slots += 1;
                }
                183 => c.cloths += 1,     // Cloth
                54 => c.rigidbodies += 1, // Rigidbody
                // BoxCollider / MeshCollider / SphereCollider / CapsuleCollider.
                65 | 64 | 135 | 136 => c.physics_colliders += 1,
                95 => c.animators += 1, // Animator
                114 => c.classify_dynamics(&doc.body),
                _ => {}
            }
        }
        c
    }

    /// Recognize a VRChat dynamics `MonoBehaviour` by its distinctive serialized fields.
    fn classify_dynamics(&mut self, body: &Yaml) {
        match VrcComponent::of(body) {
            Some(VrcComponent::Contact) => self.contacts += 1,
            Some(VrcComponent::PhysBoneCollider) => self.physbone_colliders += 1,
            Some(VrcComponent::PhysBone) => self.physbones += 1,
            Some(VrcComponent::Raycast) => self.raycasts += 1,
            // Constraints are tallied by `resolve_constraints`.
            Some(VrcComponent::LocalOnlyReceiver | VrcComponent::Constraint) | None => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn into_report(
        self,
        source: String,
        geometry: &Geometry,
        texture_memory: &TextureMemory,
        bones: u64,
        dynamics: &PhysBoneDynamics,
        particles: &Particles,
        constraints: &Constraints,
    ) -> PerfReport {
        // Geometry first (matching the FBX report), then components.
        let mut stats = vec![
            MetricStat::new(Metric::Triangles, geometry.triangles),
            MetricStat::with_values(
                Metric::TextureMemory,
                texture_memory.pc_bytes,
                texture_memory.android_bytes,
            ),
            MetricStat::new(Metric::SkinnedMeshes, self.skinned_meshes),
            MetricStat::new(Metric::BasicMeshes, self.basic_meshes),
            MetricStat::new(Metric::MaterialSlots, self.material_slots),
            MetricStat::new(Metric::Bones, bones),
            MetricStat::new(Metric::PhysBoneComponents, self.physbones),
            MetricStat::new(Metric::PhysBoneColliders, self.physbone_colliders),
            MetricStat::new(Metric::PhysBoneTransforms, dynamics.affected_transforms),
            MetricStat::new(Metric::PhysBoneCollisionChecks, dynamics.collision_checks),
            MetricStat::new(Metric::Contacts, self.contacts),
            MetricStat::new(Metric::ParticleSystems, self.particle_systems),
            MetricStat::new(Metric::TotalParticles, particles.total),
            MetricStat::new(
                Metric::MeshParticlePolygons,
                particles.mesh_particle_triangles,
            ),
            // These two are booleans: does *any* system have the module enabled?
            MetricStat::new(
                Metric::ParticleTrailsEnabled,
                particles.trail_systems.min(1),
            ),
            MetricStat::new(
                Metric::ParticleCollisionEnabled,
                particles.collision_systems.min(1),
            ),
            MetricStat::new(Metric::Raycasts, self.raycasts),
            MetricStat::new(Metric::Constraints, constraints.count),
            MetricStat::new(Metric::Lights, self.lights),
            MetricStat::new(Metric::AudioSources, self.audio_sources),
            MetricStat::new(Metric::TrailRenderers, self.trail_renderers),
            MetricStat::new(Metric::LineRenderers, self.line_renderers),
            MetricStat::new(Metric::Cloths, self.cloths),
            MetricStat::new(Metric::PhysicsColliders, self.physics_colliders),
            MetricStat::new(Metric::PhysicsRigidbodies, self.rigidbodies),
            MetricStat::new(Metric::Animators, self.animators),
        ];
        // Constraint depth is only ranked when the constraint graph resolved (otherwise count only).
        if let Some(depth) = constraints.depth {
            stats.push(MetricStat::new(Metric::ConstraintDepth, depth));
        }

        let mut not_evaluated: Vec<String> = Vec::new();
        // First, because it undermines every metric rather than one.
        if self.nested_instances > 0 {
            not_evaluated.push(format!(
                "Contents of {} nested prefab/model instance(s) (not expanded: their meshes, materials, bones, and components are not counted, so the real rank may be worse)",
                self.nested_instances
            ));
        }
        if self.unparsed_objects > 0 {
            not_evaluated.push(format!(
                "{} object(s) with unparseable YAML (not counted)",
                self.unparsed_objects
            ));
        }
        not_evaluated.extend(PROJECT_NOT_EVALUATED.iter().map(|s| s.to_string()));
        // Without a Cloth component the vertex count is a known 0.
        if self.cloths > 0 {
            not_evaluated.push("Total Cloth Vertices".to_string());
        }
        // Triangles is a lower bound when some meshes didn't resolve to a readable FBX; say so.
        if geometry.unresolved_meshes > 0 {
            not_evaluated.push(format!(
                "Triangles of {} mesh(es) (built-in or non-FBX source)",
                geometry.unresolved_meshes
            ));
        }
        // Texture memory is a lower bound when some textures couldn't be read.
        if texture_memory.unresolved > 0 {
            not_evaluated.push(format!(
                "Texture Memory of {} texture(s) (unreadable image format)",
                texture_memory.unresolved
            ));
        }
        // PhysBone transform/collision counts are a lower bound when a chain leaves the file.
        if dynamics.unresolved > 0 {
            not_evaluated.push(format!(
                "PhysBone transforms of {} component(s) (root or child bones not in this file)",
                dynamics.unresolved
            ));
        }
        // Total particles is a lower bound when some systems' modules couldn't be parsed.
        if particles.unparsed > 0 {
            not_evaluated.push(format!(
                "Total Particles of {} system(s) (unreadable particle module)",
                particles.unparsed
            ));
        }
        // Mesh-particle polygons are a lower bound when a mesh-mode renderer's mesh didn't resolve.
        if particles.unresolved_mesh_particles > 0 {
            not_evaluated.push(format!(
                "Mesh Particle Polygons of {} renderer(s) (built-in or non-FBX source)",
                particles.unresolved_mesh_particles
            ));
        }
        // Constraint depth couldn't be resolved (no usable source refs) — count is still ranked.
        if constraints.count > 0 && constraints.depth.is_none() {
            not_evaluated.push("Constraint Depth (sources unresolved)".to_string());
        }

        PerfReport::new(source, "avatar", stats, not_evaluated)
    }
}

/// Length of a renderer's `m_Materials` list (its material slots), 0 if absent.
fn materials_len(body: &Yaml) -> u64 {
    body["m_Materials"].as_vec().map_or(0, |v| v.len() as u64)
}

fn is_scene_or_prefab(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|e| e.to_str()),
        Some("prefab" | "unity")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Platform, Rank};

    // A prefab-ish stream: a descriptor (so it counts as an avatar), two skinned meshes (5 material
    // slots total) sharing a 3-bone skeleton, a particle system, a light, a PhysBone, a PhysBone
    // collider, and one of each contact kind.
    const AVATAR: &str = "\
--- !u!114 &1
MonoBehaviour:
  m_Name: Avatar
  ViewPosition: {x: 0, y: 1.2, z: 0.1}
  baseAnimationLayers:
  - type: 4
    isDefault: 0
--- !u!137 &2
SkinnedMeshRenderer:
  m_Materials:
  - {fileID: 1}
  - {fileID: 2}
  - {fileID: 3}
  m_Bones:
  - {fileID: 100}
  - {fileID: 101}
--- !u!137 &3
SkinnedMeshRenderer:
  m_Materials:
  - {fileID: 4}
  - {fileID: 5}
  m_Bones:
  - {fileID: 101}
  - {fileID: 102}
--- !u!198 &4
ParticleSystem: {}
--- !u!108 &5
Light: {}
--- !u!114 &6
MonoBehaviour:
  rootTransform: {fileID: 0}
  endpointPosition: {x: 0, y: 0.1, z: 0}
  multiChildType: 0
--- !u!114 &7
MonoBehaviour:
  shapeType: 0
  radius: 0.1
  bonesAsSpheres: 0
  insideBounds: 0
--- !u!114 &8
MonoBehaviour:
  shapeType: 0
  radius: 0.1
  collisionTags: []
  receiverType: 1
  parameter: Touch
--- !u!114 &9
MonoBehaviour:
  shapeType: 0
  collisionTags: []
";

    fn report() -> PerfReport {
        let file = UnityFile::parse(AVATAR).unwrap();
        assert!(
            avatar_label(&file).is_some(),
            "should detect the descriptor"
        );
        // No mesh/material guids in this fixture, so geometry and textures resolve to zero.
        let geometry = Geometry {
            triangles: 0,
            unresolved_meshes: 0,
        };
        let texture_memory = TextureMemory {
            pc_bytes: 0,
            android_bytes: 0,
            unresolved: 0,
        };
        let bones = bone_count(&file);
        let dynamics = resolve_physbone_dynamics(&file);
        let particles =
            resolve_particles(&file, &GuidIndex::new(), &mut Resolver::new(&DiskSource));
        let constraints = resolve_constraints(&file);
        Counts::of(&file).into_report(
            "Avatar.prefab (Avatar)".into(),
            &geometry,
            &texture_memory,
            bones,
            &dynamics,
            &particles,
            &constraints,
        )
    }

    fn value(r: &PerfReport, name: &str) -> u64 {
        r.stats.iter().find(|s| s.name == name).unwrap().value
    }

    #[test]
    fn counts_renderers_and_material_slots() {
        let r = report();
        assert_eq!(value(&r, "Skinned Meshes"), 2);
        assert_eq!(
            value(&r, "Material Slots"),
            6,
            "3 + 2 across the two renderers, + 1 for the particle system"
        );
        assert_eq!(value(&r, "Particle Systems"), 1);
        assert_eq!(value(&r, "Lights"), 1);
    }

    #[test]
    fn recognizes_vrc_dynamics_structurally() {
        let r = report();
        assert_eq!(value(&r, "PhysBone Components"), 1);
        assert_eq!(value(&r, "PhysBone Colliders"), 1);
        assert_eq!(value(&r, "Contacts"), 2, "sender + receiver both count");
    }

    #[test]
    fn counts_distinct_bones_across_skinned_renderers() {
        let r = report();
        // Bones {100, 101} ∪ {101, 102} = {100, 101, 102} -> 3 distinct.
        assert_eq!(value(&r, "Bones"), 3);
    }

    #[test]
    fn overall_rank_reflects_worst_metric() {
        let r = report();
        // One light is already Poor on PC (0/0/0/1), and that's the worst here.
        assert_eq!(r.overall(Platform::Pc), Rank::Poor);
        assert!(
            r.not_evaluated.iter().any(|m| m.contains("PhysBone")),
            "project view should still flag the component counts it can't measure: {:?}",
            r.not_evaluated
        );
    }

    // A 4-transform chain root(10) -> A(11) -> B(12) -> C(13), with a PhysBone whose root is the
    // chain root, an endpoint set, and two colliders.
    const CHAIN: &str = "\
--- !u!4 &10
Transform:
  m_GameObject: {fileID: 100}
  m_Children:
  - {fileID: 11}
--- !u!4 &11
Transform:
  m_GameObject: {fileID: 101}
  m_Children:
  - {fileID: 12}
--- !u!4 &12
Transform:
  m_GameObject: {fileID: 102}
  m_Children:
  - {fileID: 13}
--- !u!4 &13
Transform:
  m_GameObject: {fileID: 103}
  m_Children: []
--- !u!114 &20
MonoBehaviour:
  m_GameObject: {fileID: 100}
  rootTransform: {fileID: 10}
  endpointPosition: {x: 0, y: 0.05, z: 0}
  multiChildType: 0
  ignoreTransforms: []
  colliders:
  - {fileID: 200}
  - {fileID: 201}
";

    #[test]
    fn affected_transforms_excludes_root_and_adds_endpoint() {
        let file = UnityFile::parse(CHAIN).unwrap();
        let d = resolve_physbone_dynamics(&file);
        // Subtree {10,11,12,13}: 3 descendants of the root + 1 endpoint at the single tip = 4.
        assert_eq!(d.affected_transforms, 4);
        // 4 affected × 2 colliders = 8 collision checks.
        assert_eq!(d.collision_checks, 8);
        assert_eq!(d.unresolved, 0);
    }

    #[test]
    fn endpoint_off_drops_the_tip_bone() {
        // Same chain, endpointPosition zeroed.
        let file = UnityFile::parse(&CHAIN.replace("y: 0.05", "y: 0")).unwrap();
        let d = resolve_physbone_dynamics(&file);
        assert_eq!(d.affected_transforms, 3, "3 descendants, no endpoint");
        assert_eq!(d.collision_checks, 6);
    }

    #[test]
    fn ignore_transforms_prunes_the_subtree() {
        // Ignore B(12): B and its child C(13) drop out; A(11) becomes the tip.
        let file = UnityFile::parse(&CHAIN.replace(
            "ignoreTransforms: []",
            "ignoreTransforms:\n  - {fileID: 12}",
        ))
        .unwrap();
        let d = resolve_physbone_dynamics(&file);
        // Subtree {10,11}: 1 descendant + 1 endpoint at the new tip A = 2.
        assert_eq!(d.affected_transforms, 2);
        assert_eq!(d.collision_checks, 4);
    }

    #[test]
    fn rootless_physbone_resolves_via_its_gameobject() {
        // rootTransform unset (fileID 0): fall back to the transform on the PhysBone's GameObject.
        let file = UnityFile::parse(
            &CHAIN.replace("rootTransform: {fileID: 10}", "rootTransform: {fileID: 0}"),
        )
        .unwrap();
        let d = resolve_physbone_dynamics(&file);
        assert_eq!(
            d.affected_transforms, 4,
            "GO 100 -> transform 10, same chain"
        );
        assert_eq!(d.unresolved, 0);
    }

    #[test]
    fn unresolved_root_is_flagged_not_counted() {
        // rootTransform points at a transform absent from the file (a stripped nested prefab).
        let file = UnityFile::parse(&CHAIN.replace(
            "rootTransform: {fileID: 10}",
            "rootTransform: {fileID: 999}",
        ))
        .unwrap();
        let d = resolve_physbone_dynamics(&file);
        assert_eq!(d.affected_transforms, 0);
        assert_eq!(d.unresolved, 1);
    }

    #[test]
    fn file_without_descriptor_is_not_an_avatar() {
        let plain = "--- !u!137 &2\nSkinnedMeshRenderer:\n  m_Materials: []\n";
        let file = UnityFile::parse(plain).unwrap();
        assert!(avatar_label(&file).is_none());
    }

    // Two particle systems capped at 1000 and 200 — the first would only ever keep 30 alive, which
    // VRChat ignores — plus a third missing InitialModule (flagged, contributes 0). Total = 1200.
    const PARTICLES: &str = "\
--- !u!198 &1
ParticleSystem:
  InitialModule:
    maxNumParticles: 1000
    startLifetime:
      scalar: 3
  EmissionModule:
    rateOverTime:
      scalar: 10
    rateOverDistance:
      scalar: 0
--- !u!198 &2
ParticleSystem:
  InitialModule:
    maxNumParticles: 200
    startLifetime:
      scalar: 100
  EmissionModule:
    rateOverTime:
      scalar: 50
--- !u!198 &3
ParticleSystem:
  EmissionModule:
    rateOverTime:
      scalar: 5
";

    /// Resolve particles with no project context (empty guid index + fresh cache) — used by the
    /// tests that exercise only the live-particle estimate and the flag tallies.
    fn particles_of(file: &UnityFile) -> Particles {
        resolve_particles(file, &GuidIndex::new(), &mut Resolver::new(&DiskSource))
    }

    #[test]
    fn total_particles_sums_max_particles() {
        let file = UnityFile::parse(PARTICLES).unwrap();
        let p = particles_of(&file);
        assert_eq!(p.total, 1200);
        assert_eq!(p.unparsed, 1, "the system with no InitialModule is flagged");
    }

    #[test]
    fn mesh_particle_polygons_weight_triangles_by_particle_count() {
        // A system on GO 100 capped at 50 particles, paired with a mesh-mode renderer whose mesh
        // resolves (via the guid index) to an FBX cached at 12 triangles. Cost = 12 × 50 = 600.
        let yaml = "\
--- !u!198 &1
ParticleSystem:
  m_GameObject: {fileID: 100}
  InitialModule:
    maxNumParticles: 50
    startLifetime:
      scalar: 2
  EmissionModule:
    rateOverTime:
      scalar: 10
--- !u!199 &2
ParticleSystemRenderer:
  m_GameObject: {fileID: 100}
  m_RenderMode: 4
  m_Mesh: {fileID: 4300000, guid: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa, type: 3}
";
        let file = UnityFile::parse(yaml).unwrap();
        // Seed the triangle cache + a one-entry guid index pointing the mesh guid at an FBX path.
        let fbx = PathBuf::from("/Assets/particle.fbx");
        let mut guids = GuidIndex::new();
        guids.insert("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(), fbx.clone());
        let mut resolver = Resolver::new(&DiskSource);
        resolver.triangles.insert(fbx, Some(12));

        let p = resolve_particles(&file, &guids, &mut resolver);
        assert_eq!(p.total, 50);
        assert_eq!(p.mesh_particle_triangles, 600);
        assert_eq!(p.unresolved_mesh_particles, 0);
    }

    #[test]
    fn trail_and_collision_modules_increment_the_flag_counters() {
        let yaml = "\
--- !u!198 &1
ParticleSystem:
  m_GameObject: {fileID: 100}
  InitialModule:
    maxNumParticles: 1000
    startLifetime:
      scalar: 1
  EmissionModule:
    rateOverTime:
      scalar: 5
  TrailModule:
    enabled: 1
  CollisionModule:
    enabled: 1
--- !u!198 &2
ParticleSystem:
  m_GameObject: {fileID: 101}
  InitialModule:
    maxNumParticles: 1000
    startLifetime:
      scalar: 1
  EmissionModule:
    rateOverTime:
      scalar: 5
  TrailModule:
    enabled: 0
";
        let file = UnityFile::parse(yaml).unwrap();
        let p = particles_of(&file);
        assert_eq!(p.trail_systems, 1, "only the system with enabled: 1");
        assert_eq!(p.collision_systems, 1);
    }

    #[test]
    fn unresolved_mesh_particle_is_flagged_not_counted() {
        // A mesh-mode renderer whose mesh guid isn't in the (empty) index: flagged, adds nothing.
        let yaml = "\
--- !u!114 &1
MonoBehaviour:
  m_Name: Avatar
  ViewPosition: {x: 0, y: 1.2, z: 0.1}
  baseAnimationLayers:
  - type: 4
    isDefault: 0
--- !u!198 &2
ParticleSystem:
  m_GameObject: {fileID: 100}
  InitialModule:
    maxNumParticles: 1000
    startLifetime:
      scalar: 2
  EmissionModule:
    rateOverTime:
      scalar: 10
--- !u!199 &3
ParticleSystemRenderer:
  m_GameObject: {fileID: 100}
  m_RenderMode: 4
  m_Mesh: {fileID: 4300000, guid: bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb, type: 3}
";
        let file = UnityFile::parse(yaml).unwrap();
        let p = particles_of(&file);
        assert_eq!(p.mesh_particle_triangles, 0, "mesh didn't resolve");
        assert_eq!(p.unresolved_mesh_particles, 1);

        // It also surfaces a not_evaluated note via into_report.
        let geometry = Geometry {
            triangles: 0,
            unresolved_meshes: 0,
        };
        let texture_memory = TextureMemory {
            pc_bytes: 0,
            android_bytes: 0,
            unresolved: 0,
        };
        let dynamics = resolve_physbone_dynamics(&file);
        let constraints = resolve_constraints(&file);
        let r = Counts::of(&file).into_report(
            "A.prefab (Avatar)".into(),
            &geometry,
            &texture_memory,
            0,
            &dynamics,
            &p,
            &constraints,
        );
        assert!(
            r.not_evaluated
                .iter()
                .any(|m| m.contains("Mesh Particle Polygons")),
            "unresolved mesh particle flagged: {:?}",
            r.not_evaluated
        );
    }

    // A 3-deep constraint chain: constraint C1 (on GO 1000, transform 10) is driven by C2 (on GO
    // 1001, transform 11), which is driven by C3 (on GO 1002, transform 12). C1 reads its source
    // from transform 11 (GO 1001 → C2); C2 reads from transform 12 (GO 1002 → C3). Depth = 3.
    const CONSTRAINT_CHAIN: &str = "\
--- !u!4 &10
Transform:
  m_GameObject: {fileID: 1000}
--- !u!4 &11
Transform:
  m_GameObject: {fileID: 1001}
--- !u!4 &12
Transform:
  m_GameObject: {fileID: 1002}
--- !u!1773428102 &20
ParentConstraint:
  m_GameObject: {fileID: 1000}
  m_Sources:
  - sourceTransform: {fileID: 11}
    weight: 1
--- !u!1773428102 &21
ParentConstraint:
  m_GameObject: {fileID: 1001}
  m_Sources:
  - sourceTransform: {fileID: 12}
    weight: 1
--- !u!1773428102 &22
ParentConstraint:
  m_GameObject: {fileID: 1002}
  m_Sources: []
";

    #[test]
    fn constraint_count_and_depth_walk_the_source_chain() {
        let file = UnityFile::parse(CONSTRAINT_CHAIN).unwrap();
        let c = resolve_constraints(&file);
        assert_eq!(c.count, 3, "three Unity ParentConstraints");
        assert_eq!(c.depth, Some(3), "C1 <- C2 <- C3");
    }

    #[test]
    fn vrc_constraint_recognized_structurally() {
        // A VRChat constraint MonoBehaviour, keyed off Sources + TargetTransform.
        let yaml = "\
--- !u!114 &30
MonoBehaviour:
  m_GameObject: {fileID: 1000}
  TargetTransform: {fileID: 0}
  Sources: {totalLength: 0, overflowList: []}
";
        let file = UnityFile::parse(yaml).unwrap();
        let c = resolve_constraints(&file);
        assert_eq!(c.count, 1, "the VRC constraint is counted");
        // It has no resolvable source refs, so depth is the constraint itself (no chain).
        assert_eq!(c.depth, Some(1));
    }

    #[test]
    fn constraint_with_no_source_refs_reports_count_only() {
        // A standalone constraint whose source is the empty/zero ref: depth unresolved.
        let yaml = "\
--- !u!1818360608 &40
PositionConstraint:
  m_GameObject: {fileID: 1000}
  m_Sources:
  - sourceTransform: {fileID: 0}
    weight: 1
";
        let file = UnityFile::parse(yaml).unwrap();
        let c = resolve_constraints(&file);
        assert_eq!(c.count, 1);
        assert_eq!(c.depth, None, "no usable source ref -> depth unknown");
    }

    #[test]
    fn constraint_count_ranks_and_depth_flagged_when_unresolved() {
        // An avatar with one constraint whose source is unresolvable: count ranked, depth flagged.
        let yaml = "\
--- !u!114 &1
MonoBehaviour:
  m_Name: Avatar
  ViewPosition: {x: 0, y: 1.2, z: 0.1}
  baseAnimationLayers:
  - type: 4
    isDefault: 0
--- !u!1818360608 &40
PositionConstraint:
  m_GameObject: {fileID: 1000}
  m_Sources:
  - sourceTransform: {fileID: 0}
    weight: 1
";
        let file = UnityFile::parse(yaml).unwrap();
        let geometry = Geometry {
            triangles: 0,
            unresolved_meshes: 0,
        };
        let texture_memory = TextureMemory {
            pc_bytes: 0,
            android_bytes: 0,
            unresolved: 0,
        };
        let dynamics = resolve_physbone_dynamics(&file);
        let particles =
            resolve_particles(&file, &GuidIndex::new(), &mut Resolver::new(&DiskSource));
        let constraints = resolve_constraints(&file);
        let r = Counts::of(&file).into_report(
            "A.prefab (Avatar)".into(),
            &geometry,
            &texture_memory,
            0,
            &dynamics,
            &particles,
            &constraints,
        );
        assert_eq!(value(&r, "Constraints"), 1);
        assert!(
            !r.stats.iter().any(|s| s.name == "Constraint Depth"),
            "depth not ranked when unresolved"
        );
        assert!(
            r.not_evaluated
                .iter()
                .any(|m| m.contains("Constraint Depth")),
            "depth flagged as unresolved: {:?}",
            r.not_evaluated
        );
    }
}

//! A model rebuilt from Blender's glTF export of its scene: each mesh replaces the game's shape of the same
//! name, in that shape's vertex formats, skinning and LOD count.
//!
//! - Positions, normals and tangents are taken to the rest pose through the export's own joints and inverse bind
//!   matrices (so the armature's orientation in Blender doesn't matter), then stored as the shape stores them:
//!   in model space for smooth skinning, in the bone's space for rigid (1 influence) and unskinned (0) shapes.
//! - A scene whose skeleton is the game's at another size (a glTF import into a Blender scene with unit scale
//!   0.01 makes it 100 times larger) is taken back to the game's size first, with a warning.
//! - Influences are matched to the game's bones by name. A bone of the scene the game's skeleton doesn't have is
//!   added to it ([`modstudio_formats::bfres_bones`]): its parent the nearest bone above it (the game's root for one
//!   without), its place relative to it as the scene has it. Smooth shapes keep their skin count (the strongest
//!   influences, weights in whole steps that add up exactly); a bone without a smooth matrix gives its weight to
//!   its nearest ancestor that has one. Rigid shapes take each vertex's strongest bone (its nearest ancestor with
//!   a rigid matrix: never a new bone); unskinned shapes follow their bone. A replaced skinned shape lists the bones
//!   its vertices are weighted to, as every one of the game's does.
//! - Every attribute the game's vertex buffer has is written: UVs from TEXCOORD_n, colours `_c<n>` from the
//!   attribute `_C<n>` as they are (scenes made before it: COLOR_n, whose sRGB bytes are the game's; white
//!   where the scene has none), tangents from TANGENT (computed from UV 0 if missing).
//! - Every LOD of the shape gets the scene's version of it (`<mesh>.lod<n>`, which the build makes), or the next more
//!   detailed one; sub-mesh counts stay the game's.
//! - A shape the scene has no mesh for is removed (drawn as nothing), as Switch Toolbox's replace did.
//! - Shapes stored as meshlets (map pieces, objects: [`modstudio_formats::meshlet`]) are unskinned: their vertices
//!   go to their bone's space, with the attributes their buffer has, and are written in meshlets again
//!   ([`bfres_write::write_meshlets`]). Their models don't take new bones.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use modstudio_formats::bfres::{Bfres, Model, Shape, Skeleton};
use modstudio_formats::bfres_bones::{self, NewBone};
use modstudio_formats::bfres_write::{self, LodGeometry, ShapeGeometry};
use modstudio_formats::meshlet::{self, MeshletGeometry, MeshletShape};
use modstudio_formats::romfs::{self, Romfs};
use serde::Serialize;

use crate::gltf::Gltf;
use crate::math::{self, Mat4};
use crate::model::{COLOR_DATA, Loaded, bone_matrices};
use crate::{Context, Error, Result};

#[derive(Debug, Clone, Serialize)]
pub struct ShapeReport {
    pub name: String,
    /// "replaced", "kept" (the scene's mesh is the game's own: the shape and its LODs stay as they are) or
    /// "removed"
    pub status: String,
    pub vertices: u32,
    pub triangles: u32,
}

#[derive(Debug, Default, Serialize)]
pub struct GeometryReport {
    pub shapes: Vec<ShapeReport>,
    pub warnings: Vec<String>,
    /// For a scene at another size than the game's: what took it to the game's size and place (glTF space,
    /// column-major).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scene_to_game: Option<Mat4>,
    /// Bones added to the skeleton: "<name> on <parent>".
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub added_bones: Vec<String>,
    /// The tips of the bones added (their tails in the scene, in the model's space), from `bones.json` beside the
    /// scene's export: what a chain's last joint is when the build simulates it.
    #[serde(skip)]
    pub added_tips: BTreeMap<String, [f32; 3]>,
    /// The bones added with "Simulate as cloth" ticked in the scene (`bones.json`).
    #[serde(skip)]
    pub added_cloth: Vec<String>,
    /// The cloth settings the scene gives bones added (`bones.json`), by bone.
    #[serde(skip)]
    pub added_cloth_settings: BTreeMap<String, crate::cloth_new::SceneClothSettings>,
    /// The names of the bones added, in the skeleton's order.
    #[serde(skip)]
    pub added_names: Vec<String>,
    /// The game's bones given the scene's places ([`ReplaceOptions::moved_bones`]): "<name> <distance> cm".
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub moved_bones: Vec<String>,
}

/// What a build asks of a model's rebuild beyond its meshes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReplaceOptions {
    /// The game's bones the scene moved take the scene's places in the skeleton (the build fits the model's
    /// animations to them, [`crate::retarget`]), instead of being put back with a warning. A scene at another size
    /// than the game's is then taken as it is, unless its size is a power of ten (a glTF import's unit scale).
    pub moved_bones: bool,
}

impl GeometryReport {
    fn warn(&mut self, w: String) {
        if !self.warnings.contains(&w) {
            self.warnings.push(w);
        }
    }
}

fn plain_name(name: &str) -> &str {
    // Blender's duplicate suffix: "Mesh.001" -> "Mesh".
    match name.rsplit_once('.') {
        Some((base, n)) if n.len() == 3 && n.bytes().all(|b| b.is_ascii_digit()) => base,
        _ => name,
    }
}

/// One mesh of the scene, every vertex in the game's model space.
struct SceneMesh {
    positions: Vec<[f32; 3]>,
    normals: Option<Vec<[f32; 3]>>,
    /// xyz, handedness
    tangents: Option<Vec<[f32; 4]>>,
    uvs: Vec<Vec<[f32; 2]>>,
    /// Linear, as glTF stores them (COLOR_n: scenes made before `_C<n>`).
    colors: Vec<Vec<[f32; 4]>>,
    /// Colour set `_c<n>` exactly as the game stores it (the attribute `_C<n>`), by set.
    color_data: BTreeMap<usize, Vec<[f32; 4]>>,
    /// Per vertex: (game bone, weight), strongest first, weights adding up to 1.
    influences: Vec<Vec<(usize, f32)>>,
    indices: Vec<u32>,
}

/// `world`: every node's transform, already taken to the game's size and place (`to_game`, identity for a scene at
/// the game's size).
fn read_mesh(
    gltf: &Gltf,
    node: &crate::gltf::MeshNode,
    world: &[Mat4],
    to_game: &Mat4,
    bones: &BTreeMap<&str, usize>,
    report: &mut GeometryReport,
) -> Result<SceneMesh> {
    let prims = gltf.json["meshes"][node.mesh]["primitives"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if prims.len() > 1 {
        report.warn(format!(
            "{}: {} materials in the scene; the game draws the mesh with its own material",
            node.name,
            prims.len()
        ));
    }
    let skin = node.skin.map(|s| gltf.skin(s)).transpose()?;
    // Each joint's bone: its own (the new bones are in `bones` too), or for a joint that is no bone, its nearest
    // parent that is.
    let parents = gltf.parents();
    let joint_bones: Vec<Option<usize>> = skin
        .as_ref()
        .map(|(joints, _)| {
            joints
                .iter()
                .map(|&j| {
                    let mut n = Some(j);
                    let mut steps = 0;
                    while let Some(k) = n {
                        if let Some(&b) = bones.get(gltf.node_name(k).as_str()) {
                            if k != j {
                                report.warn(format!(
                                    "{} isn't a bone: its weights went to {}",
                                    gltf.node_name(j),
                                    gltf.node_name(k)
                                ));
                            }
                            return Some(b);
                        }
                        n = parents.get(k).copied().flatten();
                        steps += 1;
                        if steps > parents.len() {
                            break;
                        }
                    }
                    None
                })
                .collect()
        })
        .unwrap_or_default();
    let joint_names: Vec<String> = skin
        .as_ref()
        .map(|(joints, _)| joints.iter().map(|&j| gltf.node_name(j)).collect())
        .unwrap_or_default();
    // Joint world * inverse bind: what takes a vertex to the rest pose.
    let joint_mats: Vec<Mat4> = skin
        .as_ref()
        .map(|(joints, ibm)| {
            joints
                .iter()
                .zip(ibm)
                .map(|(&j, m)| math::mul(&world[j], m))
                .collect()
        })
        .unwrap_or_default();

    let mut mesh = SceneMesh {
        positions: Vec::new(),
        normals: Some(Vec::new()),
        tangents: Some(Vec::new()),
        uvs: Vec::new(),
        colors: Vec::new(),
        color_data: BTreeMap::new(),
        influences: Vec::new(),
        indices: Vec::new(),
    };
    for (pi, p) in prims.iter().enumerate() {
        if p["mode"].as_u64().unwrap_or(4) != 4 {
            return Err(Error(format!(
                "{}: primitive {pi} isn't triangles",
                node.name
            )));
        }
        let attrs = &p["attributes"];
        let get = |name: &str| -> Result<Option<(Vec<f32>, usize)>> {
            attrs[name]
                .as_u64()
                .map(|a| gltf.floats(a as usize))
                .transpose()
        };
        let (pos, _) =
            get("POSITION")?.ok_or_else(|| Error(format!("{}: no positions", node.name)))?;
        let n = pos.len() / 3;
        let base = mesh.positions.len() as u32;
        match p["indices"].as_u64() {
            Some(a) => mesh
                .indices
                .extend(gltf.integers(a as usize)?.into_iter().map(|i| i + base)),
            None => mesh.indices.extend(base..base + n as u32),
        }

        // Influences, by game bone.
        let mut infl: Vec<Vec<(usize, f32)>> = vec![Vec::new(); n];
        let mut mats: Vec<Mat4> = vec![
            if skin.is_some() {
                [0.0; 16]
            } else {
                world[node.node]
            };
            n
        ];
        if skin.is_some() {
            for set in 0.. {
                let (Some(j), Some(w)) = (
                    attrs[format!("JOINTS_{set}")].as_u64(),
                    attrs[format!("WEIGHTS_{set}")].as_u64(),
                ) else {
                    break;
                };
                let joints = gltf.integers(j as usize)?;
                let (weights, _) = gltf.floats(w as usize)?;
                for v in 0..n {
                    for c in 0..4 {
                        let (joint, weight) = (joints[v * 4 + c] as usize, weights[v * 4 + c]);
                        if weight <= 0.0 {
                            continue;
                        }
                        let m = joint_mats
                            .get(joint)
                            .ok_or_else(|| Error(format!("{}: joint {joint}", node.name)))?;
                        for k in 0..16 {
                            mats[v][k] += weight * m[k];
                        }
                        match joint_bones.get(joint).copied().flatten() {
                            Some(b) => infl[v].push((b, weight)),
                            None => report.warn(format!(
                                "{}: weights on {}, which neither the game's skeleton nor its parents are in, were dropped",
                                node.name, joint_names[joint]
                            )),
                        }
                    }
                }
            }
            for m in mats.iter_mut() {
                let total: f32 = (0..4).map(|r| m[r * 5]).sum::<f32>() / 4.0;
                if total.abs() < 1e-6 {
                    // No weights: the rest pose is the mesh as stored.
                    *m = *to_game;
                }
            }
        }
        for list in infl.iter_mut() {
            // Duplicates merged, strongest first, adding up to 1.
            let mut merged: BTreeMap<usize, f32> = BTreeMap::new();
            for &(b, w) in list.iter() {
                *merged.entry(b).or_default() += w;
            }
            let mut l: Vec<(usize, f32)> = merged.into_iter().collect();
            l.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
            let total: f32 = l.iter().map(|x| x.1).sum();
            if total > 0.0 {
                l.iter_mut().for_each(|x| x.1 /= total);
            }
            *list = l;
        }

        let normals = get("NORMAL")?;
        let tangents = get("TANGENT")?;
        for v in 0..n {
            let m = &mats[v];
            mesh.positions.push(math::transform_point(
                m,
                [pos[v * 3], pos[v * 3 + 1], pos[v * 3 + 2]],
            ));
        }
        match (&mut mesh.normals, normals) {
            (Some(out), Some((nv, _))) => {
                for v in 0..n {
                    out.push(math::transform_normal(
                        &mats[v],
                        [nv[v * 3], nv[v * 3 + 1], nv[v * 3 + 2]],
                    ));
                }
            }
            (out, _) => *out = None,
        }
        match (&mut mesh.tangents, tangents) {
            (Some(out), Some((tv, 4))) => {
                for v in 0..n {
                    let t =
                        transform_direction(&mats[v], [tv[v * 4], tv[v * 4 + 1], tv[v * 4 + 2]]);
                    out.push([
                        t[0],
                        t[1],
                        t[2],
                        if tv[v * 4 + 3] < 0.0 { -1.0 } else { 1.0 },
                    ]);
                }
            }
            (out, _) => *out = None,
        }
        for set in 0.. {
            let Some((uv, _)) = get(&format!("TEXCOORD_{set}"))? else {
                break;
            };
            if pi == 0 {
                mesh.uvs.push(Vec::new());
            }
            if let Some(out) = mesh.uvs.get_mut(set) {
                out.extend((0..n).map(|v| [uv[v * 2], uv[v * 2 + 1]]));
            }
        }
        for set in 0..8 {
            let Some((c, w)) = get(&format!("{COLOR_DATA}{set}"))? else {
                continue;
            };
            let out = mesh.color_data.entry(set).or_default();
            if out.len() == base as usize {
                out.extend((0..n).map(|v| {
                    let a = if w == 4 { c[v * 4 + 3] } else { 1.0 };
                    [c[v * w], c[v * w + 1], c[v * w + 2], a]
                }));
            }
        }
        for set in 0.. {
            let Some((c, w)) = get(&format!("COLOR_{set}"))? else {
                break;
            };
            if pi == 0 {
                mesh.colors.push(Vec::new());
            }
            if let Some(out) = mesh.colors.get_mut(set) {
                out.extend((0..n).map(|v| {
                    let a = if w == 4 { c[v * 4 + 3] } else { 1.0 };
                    [c[v * w], c[v * w + 1], c[v * w + 2], a]
                }));
            }
        }
        mesh.influences.extend(infl);
    }
    let n = mesh.positions.len();
    mesh.uvs.retain(|u| u.len() == n);
    mesh.colors.retain(|c| c.len() == n);
    mesh.color_data.retain(|_, c| c.len() == n);
    if mesh.indices.iter().any(|&i| i as usize >= n) || !mesh.indices.len().is_multiple_of(3) {
        return Err(Error(format!(
            "{}: indices don't make triangles of its vertices",
            node.name
        )));
    }
    Ok(mesh)
}

fn transform_direction(m: &Mat4, d: [f32; 3]) -> [f32; 3] {
    math::normalize3([0, 1, 2].map(|r| m[r] * d[0] + m[4 + r] * d[1] + m[8 + r] * d[2]))
}

/// Tangents from UV 0, for scenes exported without them: per triangle, then averaged and made orthogonal.
fn compute_tangents(mesh: &SceneMesh, normals: &[[f32; 3]]) -> Vec<[f32; 4]> {
    let n = mesh.positions.len();
    let mut tan = vec![[0f32; 3]; n];
    let mut bit = vec![[0f32; 3]; n];
    if let Some(uv) = mesh.uvs.first() {
        for t in mesh.indices.chunks(3) {
            let [a, b, c] = [t[0] as usize, t[1] as usize, t[2] as usize];
            let (p0, p1, p2) = (mesh.positions[a], mesh.positions[b], mesh.positions[c]);
            let e1 = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
            let e2 = [p2[0] - p0[0], p2[1] - p0[1], p2[2] - p0[2]];
            let (du1, dv1) = (uv[b][0] - uv[a][0], uv[b][1] - uv[a][1]);
            let (du2, dv2) = (uv[c][0] - uv[a][0], uv[c][1] - uv[a][1]);
            let det = du1 * dv2 - du2 * dv1;
            if det.abs() < 1e-12 {
                continue;
            }
            let r = 1.0 / det;
            let s = [0, 1, 2].map(|i| (e1[i] * dv2 - e2[i] * dv1) * r);
            let u = [0, 1, 2].map(|i| (e2[i] * du1 - e1[i] * du2) * r);
            for &v in &[a, b, c] {
                for i in 0..3 {
                    tan[v][i] += s[i];
                    bit[v][i] += u[i];
                }
            }
        }
    }
    (0..n)
        .map(|v| {
            let nv = normals[v];
            let t = tan[v];
            let d = t[0] * nv[0] + t[1] * nv[1] + t[2] * nv[2];
            let mut o = math::normalize3([t[0] - nv[0] * d, t[1] - nv[1] * d, t[2] - nv[2] * d]);
            if o.iter().all(|c| *c == 0.0) || o.iter().any(|c| !c.is_finite()) {
                // Any direction across the normal.
                let a = if nv[0].abs() < 0.9 {
                    [1.0, 0.0, 0.0]
                } else {
                    [0.0, 1.0, 0.0]
                };
                o = math::normalize3(cross(a, nv));
            }
            let w = if dot(cross(nv, o), bit[v]) < 0.0 {
                -1.0
            } else {
                1.0
            };
            [o[0], o[1], o[2], w]
        })
        .collect()
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// Weights as whole steps of `1 / max` that add up to exactly 1 (largest remainders get the leftover steps).
fn quantize_weights(weights: &[f32], max: u32) -> Vec<f32> {
    let scaled: Vec<f32> = weights.iter().map(|w| w * max as f32).collect();
    let mut steps: Vec<u32> = scaled.iter().map(|s| s.floor() as u32).collect();
    let mut left = max.saturating_sub(steps.iter().sum());
    let mut order: Vec<usize> = (0..weights.len()).collect();
    order.sort_by(|&a, &b| {
        (scaled[b] - scaled[b].floor()).total_cmp(&(scaled[a] - scaled[a].floor()))
    });
    for &i in order.iter().cycle().take(weights.len() * 2) {
        if left == 0 {
            break;
        }
        steps[i] += 1;
        left -= 1;
    }
    steps.iter().map(|&s| s as f32 / max as f32).collect()
}

/// The nearest bone up the hierarchy (itself first) that `has` accepts.
fn nearest_with(skeleton: &Skeleton, bone: usize, has: impl Fn(usize) -> bool) -> Option<usize> {
    let mut b = Some(bone);
    while let Some(i) = b {
        if has(i) {
            return Some(i);
        }
        b = skeleton.bones[i].parent;
    }
    None
}

/// One scene mesh as the shape's vertex buffer stores it: one value per vertex for each attribute.
fn mesh_attributes(
    model: &Model,
    skeleton: &Skeleton,
    shape: &Shape,
    mesh: &SceneMesh,
    world: &[Mat4],
    report: &mut GeometryReport,
) -> Result<BTreeMap<String, Vec<[f32; 4]>>> {
    let vb = &model.vertex_buffers[shape.vertex_buffer];
    let bones = &skeleton.bones;
    let n = mesh.positions.len();
    let skin = shape.skin_count as usize;

    // Skinning in the shape's terms: per vertex the matrix indices and weights of its slots, and the bone whose
    // space it is stored in (rigid and unskinned).
    let mut slots: Vec<Vec<(f32, f32)>> = vec![Vec::new(); n];
    let mut space: Vec<Option<usize>> = vec![None; n];
    let weight_max = vb
        .attribute("_w0")
        .and_then(|a| a.format.size().zip(a.format.components()))
        .map_or(
            255,
            |(size, comps)| if size / comps >= 2 { 65535 } else { 255 },
        );
    match skin {
        0 => space.iter_mut().for_each(|s| *s = Some(shape.bone)),
        1 => {
            for v in 0..n {
                let strongest = mesh.influences[v].first().map_or(shape.bone, |x| x.0);
                let bone = nearest_with(skeleton, strongest, |b| bones[b].rigid_matrix.is_some())
                    .ok_or_else(|| {
                    Error(format!(
                        "{}: bone {} has no rigid matrix, nor do its parents",
                        shape.name, bones[strongest].name
                    ))
                })?;
                if bone != strongest {
                    report.warn(format!(
                        "{}: {} can't hold a rigid mesh; its vertices follow {}",
                        shape.name, bones[strongest].name, bones[bone].name
                    ));
                }
                slots[v] = vec![(bones[bone].rigid_matrix.expect("checked") as f32, 1.0)];
                space[v] = Some(bone);
            }
        }
        _ => {
            for (v, slot) in slots.iter_mut().enumerate() {
                let mut merged: Vec<(usize, f32)> = Vec::new();
                for &(b, w) in &mesh.influences[v] {
                    let to = nearest_with(skeleton, b, |x| bones[x].smooth_matrix.is_some())
                        .ok_or_else(|| {
                            Error(format!(
                                "{}: {} has no smooth matrix, nor do its parents",
                                shape.name, bones[b].name
                            ))
                        })?;
                    if to != b {
                        report.warn(format!(
                            "{}: {} isn't skinned in the game; its weights went to {}",
                            shape.name, bones[b].name, bones[to].name
                        ));
                    }
                    match merged.iter_mut().find(|x| x.0 == to) {
                        Some(x) => x.1 += w,
                        None => merged.push((to, w)),
                    }
                }
                merged.sort_by(|a, b| b.1.total_cmp(&a.1));
                if merged.len() > skin {
                    merged.truncate(skin);
                }
                if merged.is_empty() {
                    report.warn(format!(
                        "{}: vertices without weights follow {}",
                        shape.name, bones[shape.bone].name
                    ));
                    let b =
                        nearest_with(skeleton, shape.bone, |x| bones[x].smooth_matrix.is_some())
                            .unwrap_or(0);
                    merged.push((b, 1.0));
                }
                let total: f32 = merged.iter().map(|x| x.1).sum();
                let weights: Vec<f32> = merged.iter().map(|x| x.1 / total).collect();
                let q = quantize_weights(&weights, weight_max);
                *slot = merged
                    .iter()
                    .zip(q)
                    .filter(|(_, w)| *w > 0.0)
                    .map(|(&(b, _), w)| (bones[b].smooth_matrix.expect("checked") as f32, w))
                    .collect();
            }
        }
    }

    // Positions and directions where the shape keeps them.
    let inverse: BTreeMap<usize, Mat4> = space
        .iter()
        .flatten()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|&b| {
            Ok((
                b,
                math::inverse_affine(&world[b])
                    .ok_or_else(|| Error("bone matrix can't be inverted".into()))?,
            ))
        })
        .collect::<Result<_>>()?;
    let local =
        |v: usize, p: [f32; 3]| space[v].map_or(p, |b| math::transform_point(&inverse[&b], p));
    let local_dir =
        |v: usize, d: [f32; 3]| space[v].map_or(d, |b| transform_direction(&inverse[&b], d));
    // Normals and tangents only where the game's buffer has them.
    let needs_normals = ["_n0", "_t0", "_b0"]
        .iter()
        .any(|n| vb.attribute(n).is_some());
    let normals: Vec<[f32; 3]> = match &mesh.normals {
        Some(nv) => nv.clone(),
        None if needs_normals => {
            report.warn(format!(
                "{}: the scene has no normals; they are made flat",
                shape.name
            ));
            flat_normals(mesh)
        }
        None => vec![[0.0, 0.0, 1.0]; n],
    };
    let tangents = match &mesh.tangents {
        Some(t) => t.clone(),
        None if vb.attribute("_t0").is_some() || vb.attribute("_b0").is_some() => {
            report.warn(format!(
                "{}: the scene has no tangents (Blender exports them for triangles only); made from UV map 0",
                shape.name
            ));
            compute_tangents(mesh, &normals)
        }
        None => vec![[1.0, 0.0, 0.0, 1.0]; n],
    };

    let mut attributes = BTreeMap::new();
    for a in &vb.attributes {
        let name = a.name.as_str();
        let values: Vec<[f32; 4]> = match name {
            "_p0" => (0..n)
                .map(|v| {
                    let p = local(v, mesh.positions[v]);
                    [p[0], p[1], p[2], 1.0]
                })
                .collect(),
            "_n0" => (0..n)
                .map(|v| {
                    let d = local_dir(v, normals[v]);
                    [d[0], d[1], d[2], 1.0]
                })
                .collect(),
            "_t0" => (0..n)
                .map(|v| {
                    let d = local_dir(v, [tangents[v][0], tangents[v][1], tangents[v][2]]);
                    [d[0], d[1], d[2], tangents[v][3]]
                })
                .collect(),
            "_b0" => (0..n)
                .map(|v| {
                    let nn = local_dir(v, normals[v]);
                    let t = local_dir(v, [tangents[v][0], tangents[v][1], tangents[v][2]]);
                    let b = cross(nn, t).map(|c| c * tangents[v][3]);
                    [b[0], b[1], b[2], 1.0]
                })
                .collect(),
            _ if name.starts_with("_u") => {
                let set: usize = name[2..].parse().unwrap_or(usize::MAX);
                match mesh.uvs.get(set) {
                    Some(uv) => {
                        if a.format.kind() == 1
                            && uv
                                .iter()
                                // (decimated LODs interpolate a hair past the edge: not worth a word)
                                .any(|t| t.iter().any(|c| !(-0.01..=1.01).contains(c)))
                        {
                            report.warn(format!(
                                "{}: UV map {set} goes outside 0..1, which the game's format for it can't hold: clamped",
                                shape.name
                            ));
                        }
                        uv.iter().map(|t| [t[0], t[1], 0.0, 0.0]).collect()
                    }
                    None => {
                        report.warn(format!(
                            "{}: the scene has no UV map {set}; it is all 0",
                            shape.name
                        ));
                        vec![[0.0; 4]; n]
                    }
                }
            }
            _ if name.starts_with("_c") => {
                colour_set(mesh, name[2..].parse().unwrap_or(usize::MAX))
            }
            "_i0" | "_i1" | "_w0" | "_w1" => {
                let first = if name.ends_with('1') { 4 } else { 0 };
                let weight = name.starts_with("_w");
                (0..n)
                    .map(|v| {
                        let mut out = [0f32; 4];
                        for (c, o) in out.iter_mut().enumerate() {
                            if first + c >= skin {
                                // Past the skin count (skin counts 3 and 7) the game always stores bone 1 with
                                // weight 1 (every such vertex of the game's 292 shapes).
                                *o = 1.0;
                            } else if let Some(&(m, w)) = slots[v].get(first + c) {
                                *o = if weight { w } else { m };
                            }
                        }
                        out
                    })
                    .collect()
            }
            _ => {
                report.warn(format!(
                    "{}: attribute {name} isn't made from the scene; it is all 0",
                    shape.name
                ));
                vec![[0.0; 4]; n]
            }
        };
        attributes.insert(a.name.clone(), values);
    }
    Ok(attributes)
}

/// Colour set `_c<set>` of a scene mesh as the game stores it: the attribute `_C<set>` as it is; in scenes made
/// before those, COLOR_<set> taken to sRGB; white (the game's default) where the scene has neither.
fn colour_set(mesh: &SceneMesh, set: usize) -> Vec<[f32; 4]> {
    let n = mesh.positions.len();
    if let Some(c) = mesh.color_data.get(&set) {
        c.clone()
    } else if !mesh.color_data.is_empty() {
        // (a scene with exact colour sets that lacks this one: white, as the game's default)
        vec![[1.0; 4]; n]
    } else {
        match mesh.colors.get(set) {
            Some(c) => c
                .iter()
                .map(|c| {
                    [
                        math::linear_to_srgb(c[0]),
                        math::linear_to_srgb(c[1]),
                        math::linear_to_srgb(c[2]),
                        c[3],
                    ]
                })
                .collect(),
            None => vec![[1.0; 4]; n],
        }
    }
}

/// A scene mesh as one LOD of a meshlet shape: its vertices in the shape's bone's space (meshlet shapes are
/// unskinned), with the attributes the shape's buffer has (`flags`).
fn meshlet_lod(
    shape: &Shape,
    mesh: &SceneMesh,
    world: &[Mat4],
    flags: u32,
    report: &mut GeometryReport,
) -> Result<MeshletGeometry> {
    let n = mesh.positions.len();
    let inverse = world
        .get(shape.bone)
        .and_then(math::inverse_affine)
        .ok_or_else(|| Error(format!("{}: its bone's place can't be undone", shape.name)))?;
    let normals = match &mesh.normals {
        Some(nv) => nv.clone(),
        None => {
            report.warn(format!(
                "{}: the scene has no normals; they are made flat",
                shape.name
            ));
            flat_normals(mesh)
        }
    };
    let tangents = (flags & meshlet::flags::TANGENTS != 0).then(|| match &mesh.tangents {
        Some(t) => t.clone(),
        None => {
            report.warn(format!(
                "{}: the scene has no tangents (Blender exports them for triangles only); made from UV map 0",
                shape.name
            ));
            compute_tangents(mesh, &normals)
        }
    });
    let uvs = (0..meshlet::uv_set_count(flags))
        .map(|set| match mesh.uvs.get(set) {
            Some(uv) => uv.clone(),
            None => {
                report.warn(format!(
                    "{}: the scene has no UV map {set}; it is all 0",
                    shape.name
                ));
                vec![[0.0; 2]; n]
            }
        })
        .collect();
    let colours = [(0, meshlet::flags::COLOUR_0), (1, meshlet::flags::COLOUR_1)]
        .into_iter()
        .filter(|&(_, f)| flags & f != 0)
        .map(|(set, _)| (set, colour_set(mesh, set)))
        .collect();
    Ok(MeshletGeometry {
        positions: mesh
            .positions
            .iter()
            .map(|&p| math::transform_point(&inverse, p))
            .collect(),
        normals: normals
            .iter()
            .map(|&d| transform_direction(&inverse, d))
            .collect(),
        tangents: tangents.map(|t| {
            t.iter()
                .map(|t| {
                    let d = transform_direction(&inverse, [t[0], t[1], t[2]]);
                    [d[0], d[1], d[2], t[3]]
                })
                .collect()
        }),
        uvs,
        colours,
        indices: mesh.indices.clone(),
    })
}

/// A meshlet shape's LODs from the scene, as [`shape_geometry`] makes a shape's: `lods[n]` the scene's version of
/// LOD n, or the next more detailed one.
fn meshlet_lods(
    shape: &Shape,
    lod_count: usize,
    flags: u32,
    lods: &[Option<&SceneMesh>],
    world: &[Mat4],
    report: &mut GeometryReport,
) -> Result<Vec<MeshletGeometry>> {
    let mut out: Vec<MeshletGeometry> = Vec::with_capacity(lod_count);
    for i in 0..lod_count {
        match lods.get(i).copied().flatten() {
            Some(mesh) => out.push(meshlet_lod(shape, mesh, world, flags, report)?),
            None => match out.last() {
                Some(prev) => out.push(prev.clone()),
                None => return Err(Error(format!("{}: no scene mesh", shape.name))),
            },
        }
    }
    Ok(out)
}

/// Whether LOD 0 from the scene is the game's (`game`, decoded with the vertices meshlets share made one): the same
/// triangles in the same order, every corner where the game has it (within the position step), with the game's
/// normals and UVs. Then the shape is kept as the game has it.
fn same_meshlets(game: &MeshletGeometry, ours: &MeshletGeometry) -> bool {
    if game.indices.len() != ours.indices.len() || game.uvs.len() != ours.uvs.len() {
        return false;
    }
    let near = |p: [f32; 3], q: [f32; 3], d: f32| (0..3).all(|k| (p[k] - q[k]).abs() <= d);
    game.indices.iter().zip(&ours.indices).all(|(&a, &b)| {
        let (a, b) = (a as usize, b as usize);
        near(game.positions[a], ours.positions[b], meshlet::STEP)
            && near(game.normals[a], ours.normals[b], 0.02)
            && game.uvs.iter().zip(&ours.uvs).all(|(u, v)| {
                (u[a][0] - v[b][0]).abs() <= 1e-3 && (u[a][1] - v[b][1]).abs() <= 1e-3
            })
    })
}

/// A meshlet shape removed: every LOD one triangle of no size.
fn removed_meshlets(ms: &MeshletShape) -> Vec<MeshletGeometry> {
    let one = MeshletGeometry {
        positions: vec![ms.bounds_min; 3],
        normals: vec![[0.0, 0.0, 1.0]; 3],
        tangents: (ms.flags & meshlet::flags::TANGENTS != 0).then(|| vec![[1.0, 0.0, 0.0, 1.0]; 3]),
        uvs: vec![vec![[0.0; 2]; 3]; meshlet::uv_set_count(ms.flags)],
        colours: [(0, meshlet::flags::COLOUR_0), (1, meshlet::flags::COLOUR_1)]
            .into_iter()
            .filter(|&(_, f)| ms.flags & f != 0)
            .map(|(set, _)| (set, vec![[1.0; 4]; 3]))
            .collect(),
        indices: vec![0, 1, 2],
    };
    vec![one; ms.lods.len()]
}

/// LODs a shape has: its meshes, or a meshlet shape's.
fn lod_count(shape: &Shape) -> usize {
    match shape.meshlet {
        Some(b) => b.lods.max(1),
        None => shape.meshes.len(),
    }
}

/// The shape's geometry from the scene: `lods[0]` is the mesh, `lods[n]` the scene's own version of LOD n, if it
/// has one (the build makes them, see prep_for_game.py). A LOD without one gets the next more detailed version.
/// Each version's vertices follow the previous one's in the vertex buffer; sub-meshes split a LOD's triangles in
/// order.
fn shape_geometry(
    model: &Model,
    skeleton: &Skeleton,
    shape: &Shape,
    lods: &[Option<&SceneMesh>],
    world: &[Mat4],
    report: &mut GeometryReport,
) -> Result<ShapeGeometry> {
    let Some(Some(base)) = lods.first() else {
        return Err(Error(format!("{}: no scene mesh", shape.name)));
    };
    let mut attributes: BTreeMap<String, Vec<[f32; 4]>> = BTreeMap::new();
    let mut vertex_count = 0u32;
    let mut current: (&SceneMesh, u32) = (base, 0);
    let mut out = Vec::with_capacity(shape.meshes.len());
    for (i, m) in shape.meshes.iter().enumerate() {
        let mesh = match lods.get(i).copied().flatten() {
            Some(mesh) if i == 0 || !std::ptr::eq(mesh, current.0) => mesh,
            _ => current.0,
        };
        if i == 0 || !std::ptr::eq(mesh, current.0) {
            let values = mesh_attributes(model, skeleton, shape, mesh, world, report)?;
            for (name, v) in values {
                attributes.entry(name).or_default().extend(v);
            }
            current = (mesh, vertex_count);
            vertex_count += mesh.positions.len() as u32;
        }
        let triangles = mesh.indices.len() / 3;
        let k = m.sub_meshes.len().max(1);
        out.push(LodGeometry {
            first_vertex: current.1,
            indices: mesh.indices.clone(),
            sub_mesh_counts: (0..k)
                .map(|j| ((triangles * (j + 1) / k - triangles * j / k) * 3) as u32)
                .collect(),
        });
    }
    Ok(ShapeGeometry {
        vertex_count,
        attributes,
        lods: out,
    })
}

/// Bones the scene has where the game's skeleton has them no more (by more than MOVED_BONE). The skeleton is
/// kept: the game's animations set each animated bone's own position (the townsman's hold the rest positions of
/// 99 of its 168 bones, the wrists' 101 times; examples/anim_probe.rs), so a moved bone would be put back.
/// Meshes stay as modelled, bending around the bones' places in the game. With [`ReplaceOptions::moved_bones`] the
/// skeleton takes the scene's places instead ([`scene_skeleton`]) and the build fits the animations to them.
const MOVED_BONE: f32 = 0.001;

fn moved_bones(
    model: &Model,
    gltf: &Gltf,
    game_world: &[Mat4],
    scene_world: &[Mat4],
    bones: &BTreeMap<&str, usize>,
    report: &mut GeometryReport,
) {
    let mut moved = Vec::new();
    for (node, m) in scene_world.iter().enumerate() {
        let name = gltf.node_name(node);
        let Some(&b) = bones.get(name.as_str()) else {
            continue;
        };
        let g = &game_world[b];
        let d =
            ((m[12] - g[12]).powi(2) + (m[13] - g[13]).powi(2) + (m[14] - g[14]).powi(2)).sqrt();
        if d > MOVED_BONE {
            moved.push((d, model.skeleton.bones[b].name.clone()));
        }
    }
    if moved.is_empty() {
        return;
    }
    moved.sort_by(|a, b| b.0.total_cmp(&a.0));
    let list: Vec<String> = moved
        .iter()
        .take(8)
        .map(|(d, n)| format!("{n} {:.1} cm", d * 100.0))
        .collect();
    report.warn(format!(
        "{} bone(s) moved in the scene ({}{}): the game keeps its skeleton (its animations set where each bone is), so meshes bend around the bones' places in the game. Reshape the mesh instead of moving bones, or turn on the project's \"Fit the animations to moved bones\" to give the model the scene's skeleton.",
        moved.len(),
        list.join(", "),
        if moved.len() > 8 { ", ..." } else { "" }
    ));
}

/// A game bone given a new place: its index, its translation relative to its parent.
type MovedBone = (usize, [f32; 3]);

/// The game's bones at the scene's places: parents first, each bone the scene has more than MOVED_BONE from where
/// the skeleton (as moved so far) puts it gets the translation that puts it there; its rotation and scale stay the
/// game's (so an animation's rotations keep their meaning, [`crate::retarget`]). `local`: the bones' own matrices in
/// the game. Each moved bone with its new translation, and the report's lines for them.
fn scene_skeleton(
    model: &Model,
    gltf: &Gltf,
    scene_world: &[Mat4],
    local: &[Mat4],
    bones: &BTreeMap<&str, usize>,
) -> Result<(Vec<MovedBone>, Vec<String>)> {
    let count = model.skeleton.bones.len();
    let mut scene_at: Vec<Option<[f32; 3]>> = vec![None; count];
    for (node, m) in scene_world.iter().enumerate() {
        if let Some(&b) = bones.get(gltf.node_name(node).as_str()) {
            scene_at[b] = Some([m[12], m[13], m[14]]);
        }
    }
    // parents before children
    let mut order = Vec::with_capacity(count);
    let mut placed = vec![false; count];
    for start in 0..count {
        let mut chain = vec![start];
        while let Some(p) = model.skeleton.bones[*chain.last().expect("one")].parent {
            if placed[p] || chain.contains(&p) || chain.len() > count {
                break;
            }
            chain.push(p);
        }
        for &b in chain.iter().rev() {
            if !placed[b] {
                placed[b] = true;
                order.push(b);
            }
        }
    }
    let mut world: Vec<Mat4> = vec![math::IDENTITY; count];
    let mut moved = Vec::new();
    let mut lines = Vec::new();
    for b in order {
        let parent = model.skeleton.bones[b]
            .parent
            .map_or(math::IDENTITY, |p| world[p]);
        let mut own = local[b];
        let here = math::mul(&parent, &own);
        if let Some(at) = scene_at[b] {
            let d = ((at[0] - here[12]).powi(2)
                + (at[1] - here[13]).powi(2)
                + (at[2] - here[14]).powi(2))
            .sqrt();
            if d > MOVED_BONE {
                let back = math::inverse_affine(&parent).ok_or_else(|| {
                    Error(format!(
                        "bone {}: its parent's place can't be undone",
                        model.skeleton.bones[b].name
                    ))
                })?;
                let t = math::transform_point(&back, at);
                own[12] = t[0];
                own[13] = t[1];
                own[14] = t[2];
                moved.push((b, t));
                lines.push((d, model.skeleton.bones[b].name.clone()));
            }
        }
        world[b] = math::mul(&parent, &own);
    }
    lines.sort_by(|a, b| b.0.total_cmp(&a.0));
    let lines = lines
        .into_iter()
        .map(|(d, n)| format!("{n} {:.1} cm", d * 100.0))
        .collect();
    Ok((moved, lines))
}

/// Whether a scene `size` times the game's is a glTF import's unit scale (a power of ten), not a model made smaller
/// or larger on purpose.
fn unit_scale(size: f64) -> bool {
    let l = size.log10();
    l.round() != 0.0 && (l - l.round()).abs() < 0.02
}

/// How far the scene's size may be from the game's before it's taken back to the game's (moving bones on purpose
/// doesn't come near it).
const SCENE_SIZE_TOLERANCE: f64 = 0.1;

/// A bone's place in the scene and in the game.
type BonePlaces = ([f32; 3], [f32; 3]);

/// The scene at another size than the game: when the scene's skeleton is the game's, scaled (Blender's glTF import
/// scales a model 100 times into a scene whose unit scale is 0.01; a scaled armature does the same), the transform
/// that takes the scene to the game's size and place, and the scene's size relative to the game's. The game keeps
/// its skeleton, so meshes left at another size are drawn at that size around it (a 100 times larger Link, with
/// the camera inside him).
fn scene_to_game(pairs: &[BonePlaces]) -> Option<(Mat4, f64)> {
    if pairs.len() < 3 {
        return None;
    }
    let n = pairs.len() as f64;
    let centre = |pick: fn(&BonePlaces) -> [f32; 3]| -> [f64; 3] {
        [0, 1, 2].map(|c| pairs.iter().map(|p| f64::from(pick(p)[c])).sum::<f64>() / n)
    };
    let (cs, cg) = (centre(|p| p.0), centre(|p| p.1));
    let (mut spread_scene, mut spread_game, mut cov) = (0f64, 0f64, 0f64);
    for (x, g) in pairs {
        for c in 0..3 {
            let (dx, dg) = (f64::from(x[c]) - cs[c], f64::from(g[c]) - cg[c]);
            spread_scene += dx * dx;
            spread_game += dg * dg;
            cov += dx * dg;
        }
    }
    if spread_scene < 1e-12 || spread_game < 1e-12 {
        return None;
    }
    // Least squares: game = s * (scene - cs) + cg
    let s = cov / spread_scene;
    if s <= 0.0 || (s.ln()).abs() < (1.0 + SCENE_SIZE_TOLERANCE).ln() {
        return None;
    }
    // Only a skeleton that is the game's, scaled: what's left after scaling it back is small against its size.
    let residual: f64 = pairs
        .iter()
        .map(|(x, g)| {
            (0..3)
                .map(|c| (s * (f64::from(x[c]) - cs[c]) + cg[c] - f64::from(g[c])).powi(2))
                .sum::<f64>()
        })
        .sum();
    if residual > 0.05f64.powi(2) * spread_game {
        return None;
    }
    let t = [0, 1, 2].map(|c| (cg[c] - s * cs[c]) as f32);
    let s32 = s as f32;
    #[rustfmt::skip]
    let m = [
        s32, 0., 0., 0.,
        0., s32, 0., 0.,
        0., 0., s32, 0.,
        t[0], t[1], t[2], 1.,
    ];
    Some((m, 1.0 / s))
}

/// "100 times", "2.5 times", "1/100 of": how the scene's size compares with the game's.
fn size_words(size: f64) -> String {
    let num = |x: f64| {
        if (x - x.round()).abs() < 0.05 * x {
            format!("{}", x.round())
        } else {
            format!("{x:.2}")
        }
    };
    if size >= 1.0 {
        format!("{} times the game's size", num(size))
    } else {
        format!("1/{} of the game's size", num(1.0 / size))
    }
}

/// "<mesh>.lod<n>" (n >= 1): the scene's version of the mesh's LOD n.
fn lod_of(name: &str) -> (&str, usize) {
    match name.rsplit_once(".lod") {
        Some((base, n)) => match n.parse::<usize>() {
            Ok(n) if n >= 1 => (base, n),
            _ => (name, 0),
        },
        None => (name, 0),
    }
}

fn flat_normals(mesh: &SceneMesh) -> Vec<[f32; 3]> {
    let mut out = vec![[0f32; 3]; mesh.positions.len()];
    for t in mesh.indices.chunks(3) {
        let [a, b, c] = [t[0] as usize, t[1] as usize, t[2] as usize];
        let (p0, p1, p2) = (mesh.positions[a], mesh.positions[b], mesh.positions[c]);
        let nn = cross(
            [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]],
            [p2[0] - p0[0], p2[1] - p0[1], p2[2] - p0[2]],
        );
        for &v in &[a, b, c] {
            for i in 0..3 {
                out[v][i] += nn[i];
            }
        }
    }
    out.into_iter().map(math::normalize3).collect()
}

/// Normals within this angle of the game's count as the same: the game stores them in 10 bits a component, not
/// quite unit length, and Blender makes them unit length, so a stored value can move one step.
const SAME_NORMAL_DEGREES: f32 = 1.0;
/// Positions and UVs within this of the game's (as stored) count as the same: they come back from Blender
/// through the bone matrices and a V flip, a few float steps off.
const SAME_VALUE: f32 = 1e-4;

/// Whether `g` (a shape's geometry made from the scene) is the game's own: its LOD 0 has the same triangles in the
/// same order (Blender's import and export keep it), each corner with the same position and UVs (within
/// SAME_VALUE, as stored), colours and skinning (as stored; the order of a vertex's slots doesn't matter) and
/// normal (within SAME_NORMAL_DEGREES). Tangents (Blender makes its own) and attributes the scene doesn't give
/// aren't compared. Then the shape is kept as the game has it, every LOD with it. Any doubt (a reordered mesh)
/// makes it count as changed, never the other way round. Err: why not (shown with MODSTUDIO_DEBUG_KEEP).
fn same_as_game(
    model: &Model,
    shape: &Shape,
    g: &ShapeGeometry,
    added_bones: usize,
) -> Result<std::result::Result<(), String>> {
    // with bones added, the game's matrix indices past its smooth ones are those plus the bones added
    let smooth = model.skeleton.smooth_count as u32;
    let moved = |i: u32| {
        if i >= smooth {
            i + added_bones as u32
        } else {
            i
        }
    };
    let vb = &model.vertex_buffers[shape.vertex_buffer];
    let original = ShapeGeometry::from_shape(model, shape)?;
    let (Some(lod_o), Some(lod_n)) = (original.lods.first(), g.lods.first()) else {
        return Ok(Err("no LOD".into()));
    };
    if lod_o.indices.len() != lod_n.indices.len() {
        return Ok(Err(format!(
            "{} triangles, the game's {}",
            lod_n.indices.len() / 3,
            lod_o.indices.len() / 3
        )));
    }
    let weight_max = vb
        .attribute("_w0")
        .and_then(|a| a.format.size().zip(a.format.components()))
        .map_or(
            255.0,
            |(size, comps)| {
                if size / comps >= 2 { 65535.0 } else { 255.0 }
            },
        );
    // A value as the game stores it.
    let stored = |a: &modstudio_formats::bfres::Attribute, value: [f32; 4]| -> Option<[f32; 4]> {
        let mut buf = vec![0u8; a.format.size()?];
        a.format.encode(value, &mut buf)?;
        a.format.decode(&buf)
    };
    let skin_count = shape.skin_count as usize;
    let skin = |geo: &ShapeGeometry, v: usize, game: bool| -> Option<Vec<(u32, u32)>> {
        let mut pairs = Vec::new();
        for (set, (i, w)) in [("_i0", "_w0"), ("_i1", "_w1")].into_iter().enumerate() {
            let Some(idx) = geo.attributes.get(i) else {
                continue;
            };
            let idx = idx.get(v)?;
            let ws = geo.attributes.get(w).map(|w| w.get(v)).unwrap_or(None);
            // (slots past the skin count hold padding)
            for c in 0..4usize.min(skin_count.saturating_sub(set * 4)) {
                let weight = match ws {
                    Some(ws) => (ws[c] * weight_max).round() as u32,
                    // rigid: one slot, no weights
                    None if c == 0 => weight_max as u32,
                    None => 0,
                };
                if weight > 0 {
                    let index = idx[c].round() as u32;
                    pairs.push((if game { moved(index) } else { index }, weight));
                }
            }
        }
        pairs.sort_unstable();
        Some(pairs)
    };
    let cos = SAME_NORMAL_DEGREES.to_radians().cos();
    // Why corner (vo of the game's, vn of the scene's) differs, if it does.
    let corner = |vo: usize, vn: usize| -> Option<&'static str> {
        for a in &vb.attributes {
            let name = a.name.as_str();
            let (Some(o), Some(n)) = (original.attributes.get(name), g.attributes.get(name)) else {
                continue;
            };
            let (Some(&o), Some(&n)) = (o.get(vo), n.get(vn)) else {
                return Some("vertex out of range");
            };
            let comps = a.format.components().unwrap_or(4).min(4);
            if name.starts_with("_p") || name.starts_with("_u") {
                let (Some(o), Some(n)) = (stored(a, o), stored(a, n)) else {
                    return Some("format");
                };
                if (0..comps).any(|c| (o[c] - n[c]).abs() > SAME_VALUE) {
                    return Some(if name.starts_with("_p") {
                        "position"
                    } else {
                        "UV"
                    });
                }
            } else if name.starts_with("_c") {
                if stored(a, o) != stored(a, n) {
                    return Some("colour");
                }
            } else if name == "_n0" {
                let unit = |x: [f32; 4]| math::normalize3([x[0], x[1], x[2]]);
                if dot(unit(o), unit(n)) < cos {
                    return Some("normal");
                }
            }
        }
        if skin(&original, vo, true)? != skin(g, vn, false)? {
            return Some("skinning");
        }
        None
    };
    let mut why = std::collections::BTreeMap::<&str, usize>::new();
    for (to, tn) in lod_o
        .indices
        .as_chunks::<3>()
        .0
        .iter()
        .zip(lod_n.indices.as_chunks::<3>().0)
    {
        let vo = to.map(|i| (lod_o.first_vertex + i) as usize);
        let vn = tn.map(|i| (lod_n.first_vertex + i) as usize);
        // the same triangle whichever corner comes first (keeping the winding)
        let mut first_reason = None;
        let same = (0..3).any(|r| {
            let reason = (0..3).find_map(|c| corner(vo[c], vn[(c + r) % 3]));
            if r == 0 {
                first_reason = reason;
            }
            reason.is_none()
        });
        if !same {
            *why.entry(first_reason.unwrap_or("?")).or_default() += 1;
            if std::env::var_os("MODSTUDIO_DEBUG_KEEP").is_some()
                && why.values().sum::<usize>() <= 4
            {
                for c in 0..3 {
                    let get = |geo: &ShapeGeometry, name: &str, v: usize| {
                        geo.attributes.get(name).and_then(|a| a.get(v)).copied()
                    };
                    eprintln!(
                        "    {} corner {c}: game v{} p {:?} n {:?} skin {:?} | scene v{} p {:?} n {:?} skin {:?}",
                        shape.name,
                        vo[c],
                        get(&original, "_p0", vo[c]),
                        get(&original, "_n0", vo[c]),
                        skin(&original, vo[c], true),
                        vn[c],
                        get(g, "_p0", vn[c]),
                        get(g, "_n0", vn[c]),
                        skin(g, vn[c], false),
                    );
                }
            }
        }
    }
    if why.is_empty() {
        Ok(Ok(()))
    } else {
        Ok(Err(format!(
            "triangles that differ, by first difference: {why:?}"
        )))
    }
}

/// A shape removed: one vertex, every LOD one empty triangle.
fn removed_shape(model: &Model, shape: &Shape) -> ShapeGeometry {
    let vb = &model.vertex_buffers[shape.vertex_buffer];
    let attributes = vb
        .attributes
        .iter()
        .map(|a| (a.name.clone(), vec![[0.0; 4]]))
        .collect();
    let lods = shape
        .meshes
        .iter()
        .map(|m| {
            let mut counts = vec![0u32; m.sub_meshes.len().max(1)];
            counts[0] = 3;
            LodGeometry {
                first_vertex: 0,
                indices: vec![0, 0, 0],
                sub_mesh_counts: counts,
            }
        })
        .collect();
    ShapeGeometry {
        vertex_count: 1,
        attributes,
        lods,
    }
}

/// The geometry of every shape of `model` from the scene: replaced where the scene has a mesh of its name,
/// removed where it doesn't.
/// What the scene makes of the model: each shape's new geometry (by index), the bones added to the skeleton, and the
/// shapes whose list of skin bones changes ([`bfres_write::write_edited`] takes all three).
#[derive(Debug, Default)]
pub struct SceneGeometry {
    pub shapes: BTreeMap<usize, ShapeGeometry>,
    /// Shapes stored as meshlets: each LOD's geometry.
    pub meshlets: BTreeMap<usize, Vec<MeshletGeometry>>,
    pub new_bones: Vec<NewBone>,
    /// The game's bones given the scene's places (index, translation): [`ReplaceOptions::moved_bones`].
    pub moved: Vec<(usize, [f32; 3])>,
    pub skin_bones: BTreeMap<usize, Vec<u16>>,
    pub report: GeometryReport,
}

/// The scene's bones the game's skeleton doesn't have (the joints of its meshes' skins, and the joints above them
/// up to a bone of the game's), each a new bone: its parent the nearest bone above it (the game's root for one
/// with none), its place relative to that as the scene has it (`world`: the nodes' places, at the game's size).
/// Parents come before their children.
fn new_bones_of(
    model: &Model,
    gltf: &Gltf,
    world: &[Mat4],
    report: &mut GeometryReport,
) -> Result<Vec<NewBone>> {
    let game: BTreeMap<String, usize> = model
        .skeleton
        .bones
        .iter()
        .enumerate()
        .map(|(i, b)| (b.name.clone(), i))
        .collect();
    let parents = gltf.parents();
    let mut joints = BTreeSet::new();
    for node in gltf.mesh_nodes() {
        if let Some(s) = node.skin {
            joints.extend(gltf.skin(s)?.0);
        }
    }
    // the joints that aren't game bones, each with its depth below the nearest joint that is (or the top)
    let depth = |j: usize| {
        let mut d = 0;
        let mut n = parents.get(j).copied().flatten();
        while let Some(k) = n {
            if game.contains_key(&gltf.node_name(k)) || !joints.contains(&k) || d > parents.len() {
                break;
            }
            d += 1;
            n = parents.get(k).copied().flatten();
        }
        d
    };
    let mut new_nodes: Vec<usize> = joints
        .iter()
        .copied()
        .filter(|&j| !game.contains_key(&gltf.node_name(j)))
        .collect();
    new_nodes.sort_by_key(|&j| (depth(j), j));
    let euler = model.skeleton.euler_rotations();
    let count = model.skeleton.bones.len();
    let mut index_of_node: BTreeMap<usize, usize> = BTreeMap::new();
    let mut out: Vec<NewBone> = Vec::new();
    for &j in &new_nodes {
        let name = gltf.node_name(j);
        if name.is_empty() || name.len() > 255 {
            report.warn(format!(
                "a joint named \"{name}\": not a name a bone can have; its weights went to the bone above it"
            ));
            continue;
        }
        // its parent: the nearest joint above it that is a bone (the game's, or a new one before it)
        let mut parent: Option<(usize, usize)> = None;
        let mut n = parents.get(j).copied().flatten();
        while let Some(k) = n {
            if let Some(&b) = game.get(&gltf.node_name(k)) {
                parent = Some((b, k));
                break;
            }
            if let Some(&b) = index_of_node.get(&k) {
                parent = Some((b, k));
                break;
            }
            n = parents.get(k).copied().flatten();
        }
        let (parent, parent_world) = match parent {
            Some((b, k)) => (b, world[k]),
            // a bone at the top of the armature: on the game's root, as the scene has the two
            None => {
                let root = game
                    .iter()
                    .find(|(n, _)| model.skeleton.bones[game[*n]].parent.is_none())
                    .map(|(_, &b)| b)
                    .unwrap_or(0);
                let root_node = (0..world.len())
                    .find(|&k| gltf.node_name(k) == model.skeleton.bones[root].name);
                (root, root_node.map_or(math::IDENTITY, |k| world[k]))
            }
        };
        let local = math::mul(
            &math::inverse_affine(&parent_world)
                .ok_or_else(|| Error(format!("{name}: its parent's place can't be undone")))?,
            &world[j],
        );
        let (translation, q, scale) = math::decompose(&local);
        let rotation = if euler {
            let e = math::euler_xyz_near(q, [0.0; 3]);
            [e[0], e[1], e[2], 1.0]
        } else {
            q
        };
        index_of_node.insert(j, count + out.len());
        report.added_names.push(name.clone());
        report.added_bones.push(format!(
            "{name} on {}",
            if parent < count {
                model.skeleton.bones[parent].name.clone()
            } else {
                out[parent - count].name.clone()
            }
        ));
        out.push(NewBone {
            name,
            parent,
            scale,
            rotation,
            translation,
        });
    }
    Ok(out)
}

/// The bones a shape's vertices are weighted to (ascending), through `skeleton`'s matrix list: what a shape's list
/// of skin bones is in every one of the game's.
fn weighted_bones(skeleton: &Skeleton, shape: &Shape, g: &ShapeGeometry) -> Vec<u16> {
    let mut out = BTreeSet::new();
    let skin = shape.skin_count as usize;
    let sets = [
        (g.attributes.get("_i0"), g.attributes.get("_w0")),
        (g.attributes.get("_i1"), g.attributes.get("_w1")),
    ];
    for v in 0..g.vertex_count as usize {
        for k in 0..skin {
            let (Some(i), w) = sets[k / 4] else {
                continue;
            };
            let weight = if skin == 1 {
                1.0
            } else {
                w.map_or(0.0, |w| w[v][k % 4])
            };
            if weight > 0.0
                && let Some(&b) = skeleton.matrix_to_bone.get(i[v][k % 4] as usize)
            {
                out.insert(b);
            }
        }
    }
    out.into_iter().collect()
}

pub fn geometry_from_gltf(model: &Model, gltf: &Gltf) -> Result<SceneGeometry> {
    geometry_from_gltf_with(model, gltf, &BTreeSet::new())
}

/// [`geometry_from_gltf`], the game's shapes named in `unchanged` (meshes the scene has as it was made:
/// `unchanged_meshes.json`, from their fingerprints) kept as the game has them without comparing them.
pub fn geometry_from_gltf_with(
    model: &Model,
    gltf: &Gltf,
    unchanged: &BTreeSet<String>,
) -> Result<SceneGeometry> {
    geometry_from_gltf_opts(model, gltf, unchanged, ReplaceOptions::default())
}

/// [`geometry_from_gltf_with`], with `options`.
pub fn geometry_from_gltf_opts(
    model: &Model,
    gltf: &Gltf,
    unchanged: &BTreeSet<String>,
    options: ReplaceOptions,
) -> Result<SceneGeometry> {
    let mut report = GeometryReport::default();
    let (game_local, game_world) = bone_matrices(model)?;
    let mut scene_world = gltf.world_matrices()?;
    let game_bones: BTreeMap<&str, usize> = model
        .skeleton
        .bones
        .iter()
        .enumerate()
        .map(|(i, b)| (b.name.as_str(), i))
        .collect();
    let bones = &game_bones;
    // A scene at another size than the game's is taken to the game's size first.
    let pairs: Vec<BonePlaces> = scene_world
        .iter()
        .enumerate()
        .filter_map(|(node, m)| {
            let &b = bones.get(gltf.node_name(node).as_str())?;
            let g = &game_world[b];
            Some(([m[12], m[13], m[14]], [g[12], g[13], g[14]]))
        })
        .collect();
    let mut to_game = math::IDENTITY;
    if let Some((m, size)) = scene_to_game(&pairs)
        && (!options.moved_bones || unit_scale(size))
    {
        report.warn(format!(
            "The scene is {} (its skeleton is the game's, scaled): the model was taken back to the game's size, as the game keeps its skeleton. A scaled armature does this, or a glTF import into a Blender scene whose unit scale isn't 1 (0.01 makes models 100 times larger); keep both at 1.",
            size_words(size)
        ));
        for w in scene_world.iter_mut() {
            *w = math::mul(&m, w);
        }
        to_game = m;
        report.scene_to_game = Some(m);
    }
    // the game's bones the scene moved: at the scene's places (and the world as they put it), or put back
    let (moved, world) = if options.moved_bones {
        let (moved, lines) = scene_skeleton(model, gltf, &scene_world, &game_local, bones)?;
        report.moved_bones = lines;
        let skeleton =
            bfres_bones::with_moved(&model.skeleton, &moved).context("the scene's skeleton")?;
        let (_, world) = crate::model::bone_matrices_of(model, &skeleton)?;
        (moved, world)
    } else {
        moved_bones(model, gltf, &game_world, &scene_world, bones, &mut report);
        (Vec::new(), game_world.clone())
    };
    // the bones whose place at rest changed (a moved one, or one below it): shapes on them are written again
    let shifted: Vec<bool> = (0..world.len())
        .map(|b| world[b] != game_world[b])
        .collect();
    let on_shifted = |shape: &Shape| -> bool {
        if shape.skin_count == 0 {
            shifted.get(shape.bone).copied().unwrap_or(false)
        } else {
            shape
                .skin_bone_indices
                .iter()
                .any(|&b| shifted.get(b as usize).copied().unwrap_or(false))
        }
    };
    // the scene's new bones, added to the skeleton: what the meshes' vertices refer to
    let new_bones = new_bones_of(model, gltf, &scene_world, &mut report)?;
    let skeleton = if new_bones.is_empty() {
        model.skeleton.clone()
    } else {
        bfres_bones::with_bones(&model.skeleton, &new_bones).context("the scene's new bones")?
    };
    let skeleton = bfres_bones::with_moved(&skeleton, &moved).context("the scene's skeleton")?;
    let bones: BTreeMap<&str, usize> = skeleton
        .bones
        .iter()
        .enumerate()
        .map(|(i, b)| (b.name.as_str(), i))
        .collect();
    let mut by_shape: BTreeMap<usize, Vec<Option<SceneMesh>>> = BTreeMap::new();
    for node in gltf.mesh_nodes() {
        let (base, lod) = lod_of(&node.name);
        let name = plain_name(base);
        let Some(si) = model
            .shapes
            .iter()
            .position(|s| s.name == base || s.name == name)
        else {
            report.warn(format!(
                "{}: no game mesh of that name; left out (new meshes can't be added)",
                node.name
            ));
            continue;
        };
        let lods = lod_count(&model.shapes[si]);
        if lod >= lods {
            report.warn(format!(
                "{}: the game mesh has {lods} LODs; left out",
                node.name
            ));
            continue;
        }
        let slots = by_shape.entry(si).or_default();
        if slots.len() <= lod {
            slots.resize_with(lod + 1, || None);
        }
        if slots[lod].is_some() {
            report.warn(format!(
                "{}: more than one scene mesh for it; the first is used",
                node.name
            ));
            continue;
        }
        slots[lod] = Some(read_mesh(
            gltf,
            &node,
            &scene_world,
            &to_game,
            &bones,
            &mut report,
        )?);
    }
    let mut out = BTreeMap::new();
    let mut meshlets = BTreeMap::new();
    for (si, shape) in model.shapes.iter().enumerate() {
        if shape.is_meshlet() {
            let lods: Vec<Option<&SceneMesh>> = by_shape
                .get(&si)
                .map(|v| v.iter().map(Option::as_ref).collect())
                .unwrap_or_default();
            let ms = MeshletShape::read(shape).context(&shape.name)?;
            let game = ms.geometry(0).context(&shape.name)?.welded();
            let (lod_geometry, status) = match lods.first().copied().flatten() {
                Some(_) => {
                    // (warnings about a mesh that turns out unchanged would only be noise)
                    let mut own = GeometryReport::default();
                    let g = meshlet_lods(shape, ms.lods.len(), ms.flags, &lods, &world, &mut own)?;
                    if !on_shifted(shape)
                        && (unchanged.contains(&shape.name) || same_meshlets(&game, &g[0]))
                    {
                        (None, "kept")
                    } else {
                        for w in own.warnings {
                            report.warn(w);
                        }
                        (Some(g), "replaced")
                    }
                }
                None => {
                    report.warn(if lods.is_empty() {
                        format!("{}: not in the scene; removed", shape.name)
                    } else {
                        format!(
                            "{}: the scene has lower LODs of it but not the mesh itself; removed",
                            shape.name
                        )
                    });
                    (Some(removed_meshlets(&ms)), "removed")
                }
            };
            let first = lod_geometry.as_ref().map_or(&game, |g| &g[0]);
            report.shapes.push(ShapeReport {
                name: shape.name.clone(),
                status: status.to_owned(),
                vertices: first.positions.len() as u32,
                triangles: first.indices.len() as u32 / 3,
            });
            if let Some(g) = lod_geometry {
                meshlets.insert(si, g);
            }
            continue;
        }
        let lods: Vec<Option<&SceneMesh>> = by_shape
            .get(&si)
            .map(|v| v.iter().map(Option::as_ref).collect())
            .unwrap_or_default();
        if !lods.is_empty() && lods[0].is_none() {
            report.warn(format!(
                "{}: the scene has lower LODs of it but not the mesh itself; removed",
                shape.name
            ));
        }
        let (g, status) = match lods.first().copied().flatten() {
            Some(_) => {
                // (warnings about a mesh that turns out unchanged would only be noise)
                let mut own = GeometryReport::default();
                let g = shape_geometry(model, &skeleton, shape, &lods, &world, &mut own)?;
                let same = if on_shifted(shape) {
                    Err("its bones moved".to_owned())
                } else if unchanged.contains(&shape.name) {
                    Ok(())
                } else {
                    same_as_game(model, shape, &g, new_bones.len())?
                };
                if std::env::var_os("MODSTUDIO_DEBUG_KEEP").is_some() {
                    eprintln!("{}: {:?}", shape.name, same);
                }
                if same.is_ok() {
                    (g, "kept")
                } else {
                    for w in own.warnings {
                        report.warn(w);
                    }
                    (g, "replaced")
                }
            }
            None => {
                report.warn(format!("{}: not in the scene; removed", shape.name));
                (removed_shape(model, shape), "removed")
            }
        };
        let kept = status == "kept";
        let stored = if kept {
            ShapeGeometry::from_shape(model, shape)?
        } else {
            g
        };
        report.shapes.push(ShapeReport {
            name: shape.name.clone(),
            status: status.to_owned(),
            vertices: stored.vertex_count,
            triangles: stored
                .lods
                .first()
                .map_or(0, |l| l.indices.len() as u32 / 3),
        });
        if !kept {
            out.insert(si, stored);
        }
    }
    // a replaced skinned shape lists the bones its vertices are weighted to (only where that isn't the game's list)
    let mut skin_bones = BTreeMap::new();
    for (&si, g) in &out {
        let shape = &model.shapes[si];
        if shape.skin_count == 0 || g.vertex_count == 0 {
            continue;
        }
        let list = weighted_bones(&skeleton, shape, g);
        if !list.is_empty() && list != shape.skin_bone_indices {
            skin_bones.insert(si, list);
        }
    }
    Ok(SceneGeometry {
        shapes: out,
        meshlets,
        new_bones,
        moved,
        skin_bones,
        report,
    })
}

#[derive(Debug, Serialize)]
pub struct ReplaceSummary {
    pub model: PathBuf,
    #[serde(flatten)]
    pub geometry: GeometryReport,
}

/// Rebuilds `model_path` (relative to the romfs) from `glb` and writes it, compressed, to the same path under
/// `out_romfs`.
pub fn replace_model(
    romfs: &Romfs,
    model_path: &Path,
    glb: &Path,
    out_romfs: &Path,
    options: ReplaceOptions,
) -> Result<ReplaceSummary> {
    let mut decoder = romfs.decoder()?;
    let loaded = Loaded::read(romfs, &mut decoder, model_path)?;
    let bfres = loaded.bfres().context(model_path.display())?;
    let model = bfres
        .models
        .first()
        .ok_or_else(|| Error("no model in the file".into()))?;
    let gltf = Gltf::parse(&romfs::read_file(glb)?).context(glb.display())?;
    // the meshes the scene has as it was made (the build's Blender step lists them beside the export)
    #[derive(serde::Deserialize, Default)]
    struct Unchanged {
        #[serde(default)]
        meshes: BTreeSet<String>,
    }
    let unchanged = std::fs::read_to_string(glb.with_file_name("unchanged_meshes.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<Unchanged>(&t).ok())
        .unwrap_or_default();
    let mut scene = geometry_from_gltf_opts(model, &gltf, &unchanged.meshes, options)?;
    let data = if model.shapes.iter().any(|s| s.is_meshlet()) {
        if !scene.moved.is_empty() {
            scene.report.warn(format!(
                "{} bone(s) moved in the scene: map pieces and objects stored as meshlets keep their skeleton; put back",
                scene.moved.len()
            ));
            scene.moved.clear();
            scene.report.moved_bones.clear();
        }
        if !scene.new_bones.is_empty() {
            scene.report.warn(format!(
                "{} new bone(s) in the scene: map pieces and objects stored as meshlets don't take new bones (their meshes follow one bone); left out",
                scene.new_bones.len()
            ));
            scene.report.added_bones.clear();
            scene.report.added_names.clear();
            scene.new_bones.clear();
        }
        bfres_write::write_meshlets(&bfres, &scene.meshlets).context("writing the model")?
    } else {
        bfres_write::write_edited(
            &bfres,
            &scene.shapes,
            &scene.new_bones,
            &scene.skin_bones,
            &scene.moved,
        )
        .context("writing the model")?
    };
    let mut report = scene.report;
    // the new bones' tips, as the scene has them (taken to the game's size where the scene isn't), and which have
    // "Simulate as cloth" ticked
    #[derive(serde::Deserialize, Default)]
    struct SceneBones {
        #[serde(default)]
        tips: BTreeMap<String, [f32; 3]>,
        #[serde(default)]
        cloth: Vec<String>,
        #[serde(default)]
        settings: BTreeMap<String, crate::cloth_new::SceneClothSettings>,
    }
    let bones_file = glb.with_file_name("bones.json");
    if let Ok(text) = std::fs::read_to_string(&bones_file)
        && let Ok(bones) = serde_json::from_str::<SceneBones>(&text)
    {
        let to_game = report.scene_to_game.unwrap_or(math::IDENTITY);
        for b in &scene.new_bones {
            if let Some(&p) = bones.tips.get(&b.name) {
                report
                    .added_tips
                    .insert(b.name.clone(), math::transform_point(&to_game, p));
            }
            if bones.cloth.contains(&b.name) {
                report.added_cloth.push(b.name.clone());
            }
            if let Some(s) = bones.settings.get(&b.name) {
                report
                    .added_cloth_settings
                    .insert(b.name.clone(), s.clone());
            }
        }
    }
    // Read back what was written: it must parse.
    Bfres::parse(&data, Some(&loaded.strings)).context("reading the written model back")?;
    let out = out_romfs.join(model_path);
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir).context(dir.display())?;
    }
    let compressed = modstudio_formats::zs::compress(&data);
    std::fs::write(&out, compressed).context(out.display())?;
    Ok(ReplaceSummary {
        model: out,
        geometry: report,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small skeleton in the game (child Link's proportions: about 1.2 m).
    fn skeleton() -> Vec<[f32; 3]> {
        vec![
            [0.0, 0.0, 0.0],
            [0.0, 0.6, 0.0],
            [0.0, 0.9, 0.05],
            [0.0, 1.15, 0.0],
            [0.2, 0.85, 0.0],
            [-0.2, 0.85, 0.0],
            [0.1, 0.3, 0.0],
            [-0.1, 0.3, 0.0],
        ]
    }

    #[test]
    fn scene_at_another_size_goes_back_to_the_games() {
        let game = skeleton();
        // 100 times larger and moved, as a glTF import into a scene with unit scale 0.01 (plus an offset)
        let scene: Vec<[f32; 3]> = game
            .iter()
            .map(|p| [p[0] * 100.0 + 3.0, p[1] * 100.0, p[2] * 100.0 - 1.0])
            .collect();
        let pairs: Vec<_> = scene.iter().copied().zip(game.iter().copied()).collect();
        let (m, size) = scene_to_game(&pairs).expect("a scaled skeleton");
        assert!((size - 100.0).abs() < 1e-3, "{size}");
        for (x, g) in &pairs {
            let back = math::transform_point(&m, *x);
            for c in 0..3 {
                assert!((back[c] - g[c]).abs() < 1e-4, "{back:?} {g:?}");
            }
        }
        // Any size, not only 100 (inches: 39.37)
        for f in [0.001f32, 0.02, 0.5, 0.85, 1.2, 2.5, 10.0, 39.37, 1000.0] {
            let pairs: Vec<_> = game
                .iter()
                .map(|p| ([p[0] * f - 0.5, p[1] * f + 2.0, p[2] * f], *p))
                .collect();
            let (m, size) = scene_to_game(&pairs).unwrap_or_else(|| panic!("size {f}"));
            assert!((size / f64::from(f) - 1.0).abs() < 1e-4, "{f}: {size}");
            for (x, g) in &pairs {
                let back = math::transform_point(&m, *x);
                for c in 0..3 {
                    assert!((back[c] - g[c]).abs() < 1e-4, "{f}: {back:?} {g:?}");
                }
            }
        }
        assert_eq!(size_words(size), "100 times the game's size");
        assert_eq!(size_words(0.01), "1/100 of the game's size");
        assert_eq!(size_words(2.5), "2.50 times the game's size");
    }

    #[test]
    fn scene_at_the_games_size_is_left_alone() {
        let game = skeleton();
        let same: Vec<_> = game.iter().copied().zip(game.iter().copied()).collect();
        assert!(scene_to_game(&same).is_none());
        // Bones moved on purpose (arms 10 cm out): not a scaled skeleton
        let mut moved = same.clone();
        moved[4].0[0] += 0.1;
        moved[5].0[0] -= 0.1;
        assert!(scene_to_game(&moved).is_none());
        // 5% larger: within the tolerance
        let slightly: Vec<_> = game.iter().map(|p| (p.map(|x| x * 1.05), *p)).collect();
        assert!(scene_to_game(&slightly).is_none());
        // Too few bones to tell
        assert!(scene_to_game(&same[..2]).is_none());
    }

    #[test]
    fn weights_add_up_in_whole_steps() {
        for ws in [
            vec![0.5, 0.3, 0.2],
            vec![1.0 / 3.0; 3],
            vec![0.999, 0.001],
            vec![0.25; 4],
            vec![1.0],
        ] {
            let q = quantize_weights(&ws, 255);
            let steps: Vec<u32> = q.iter().map(|w| (w * 255.0).round() as u32).collect();
            assert_eq!(steps.iter().sum::<u32>(), 255, "{ws:?} -> {steps:?}");
            for (a, b) in q.iter().zip(&ws) {
                assert!((a - b).abs() <= 1.0 / 255.0);
            }
        }
    }

    #[test]
    fn lod_names() {
        assert_eq!(lod_of("Hair_A__Mt_Hair.lod2"), ("Hair_A__Mt_Hair", 2));
        assert_eq!(lod_of("Hair_A__Mt_Hair"), ("Hair_A__Mt_Hair", 0));
        assert_eq!(lod_of("Hair.lod0"), ("Hair.lod0", 0));
        assert_eq!(lod_of("Hair.lodge"), ("Hair.lodge", 0));
    }

    #[test]
    fn blender_suffixes() {
        assert_eq!(plain_name("Body__Mt_Skin.001"), "Body__Mt_Skin");
        assert_eq!(plain_name("Body__Mt_Skin"), "Body__Mt_Skin");
        assert_eq!(plain_name("v1.2"), "v1.2");
    }
}

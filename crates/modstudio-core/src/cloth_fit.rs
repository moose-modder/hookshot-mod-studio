//! A model's cloth file fitted to its moved skeleton (new proportions, [`crate::retarget`]): what the cloth hangs
//! from moved, so the cloth goes with it, at its size.
//!
//! Each simulated part is moved and scaled as a whole: `S(p) = s p + t`, fitted (least squares) to the rest places of
//! the bones it hangs from and the bones it moves (its `Ph_` bones), from the game's to the moved skeleton. The part's
//! data that are places or lengths go with it:
//! - its particles' rest places (`simClothPoses`), radii, the farthest radius, the pinch and landscape radii;
//! - its links' lengths (standard, stretch and compressible links' rest and compression lengths, bend links' bend and
//!   stretch lengths), its local ranges' distances and radii, its transitions' distances; bend stiffness's rest
//!   curvature (one over a length) and largest rest height (squared);
//! - the skin that pins it to its bones: an object space skin's bone-from-mesh matrices take `S` in
//!   (`inverse(B') S B bfsm`: the mesh, at rest, comes out moved by `S` from the moved bones), a bone space skin's local
//!   places are taken through it (`inverse(B') S B p`);
//! - the bones it moves (`hclSimpleMeshBoneDeformOperator`): each one's place on its triangle, whose frame grows `s`
//!   times along its edges and `s^2` along its normal, keeps its place (`S` of it) and turn: the transform's normal row
//!   divided by `s`.
//!
//! Weights, masses and stiffnesses don't change with size. The skeletons the parts' transform sets name take the
//! moved bones' places. Colliders follow their bones: each one's offset from its bone and its shape scaled by the
//! bone's ratio ([`crate::retarget::Proportions`]), its rest place again.
//!
//! A part with an operator or a constraint set this doesn't know is left as the game's, and the result says so (volume
//! constraints, 23 parts of 15 files, which havok-cloth doesn't simulate to check a fit by; the horses' bone plane
//! constraints).

use std::collections::{HashMap, HashSet};

use havok_formats::cloth::{self, ConstraintKind, OperatorKind};
use havok_formats::{Tagfile, Value, animation};
use modstudio_formats::phive::{self, Phive};

use crate::anim::{SkelBone, rest_world};
use crate::cloth_edit::{Patcher, Values, havok, path, rest_sets, rigid, transform_floats};
use crate::math::{self, Mat4};
use crate::{Error, Result};

/// Places closer than this (metres) haven't moved.
const STILL: f32 = 1e-5;
/// Distances from this on are no limit (the files store the largest float).
const UNLIMITED: f32 = 1e30;

/// What [`fit`] made of a cloth file.
#[derive(Debug, Default)]
pub struct Fitted {
    /// The fitted file; none when nothing it hangs from moved.
    pub bytes: Option<Vec<u8>>,
    pub lines: Vec<String>,
    pub warnings: Vec<String>,
}

/// A place in the game's skeleton and the moved one.
type Pair = ([f32; 3], [f32; 3]);

/// A part's fit: `S(p) = scale p + offset`.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Similarity {
    scale: f32,
    offset: [f32; 3],
}

impl Similarity {
    fn apply(&self, p: [f32; 3]) -> [f32; 3] {
        std::array::from_fn(|k| self.scale * p[k] + self.offset[k])
    }

    fn matrix(&self) -> Mat4 {
        let s = self.scale;
        let t = self.offset;
        #[rustfmt::skip]
        let m = [
            s, 0.0, 0.0, 0.0,
            0.0, s, 0.0, 0.0,
            0.0, 0.0, s, 0.0,
            t[0], t[1], t[2], 1.0,
        ];
        m
    }

    /// The least squares fit of `S(from) = to` (a scale and an offset): with one point (or points all at one place),
    /// `scale` given and the offset that takes the point there.
    fn fit(pairs: &[Pair], scale: f32) -> Similarity {
        let n = pairs.len().max(1) as f64;
        let mean = |pick: fn(&Pair) -> [f32; 3]| -> [f64; 3] {
            std::array::from_fn(|k| pairs.iter().map(|p| f64::from(pick(p)[k])).sum::<f64>() / n)
        };
        let (cx, cy) = (mean(|p| p.0), mean(|p| p.1));
        let (mut spread, mut cov) = (0f64, 0f64);
        for (x, y) in pairs {
            for k in 0..3 {
                let (dx, dy) = (f64::from(x[k]) - cx[k], f64::from(y[k]) - cy[k]);
                spread += dx * dx;
                cov += dx * dy;
            }
        }
        let s = if spread > 1e-8 && cov > 0.0 {
            cov / spread
        } else {
            f64::from(scale)
        };
        Similarity {
            scale: s as f32,
            offset: std::array::from_fn(|k| (cy[k] - s * cx[k]) as f32),
        }
    }

    fn is_identity(&self) -> bool {
        (self.scale - 1.0).abs() < 1e-6 && self.offset.iter().all(|v| v.abs() < STILL)
    }
}

fn translation(m: &Mat4) -> [f32; 3] {
    [m[12], m[13], m[14]]
}

fn distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

/// A skeleton of the file (a transform set's): its bones, their rest places in the game and moved.
struct Set {
    names: Vec<String>,
    old: Vec<Mat4>,
    new: Vec<Mat4>,
}

/// The parts' operators and constraint sets this fits (by type), and what it doesn't know.
fn unknown_in(data: &cloth::Cloth, sim: usize) -> Vec<String> {
    let mut out = Vec::new();
    for op in &data.operators {
        let known = matches!(
            op.kind,
            OperatorKind::Simulate { .. }
                | OperatorKind::MoveParticles { .. }
                | OperatorKind::ObjectSpaceSkin { .. }
                | OperatorKind::BoneSpaceSkin { .. }
                | OperatorKind::SimpleMeshBoneDeform { .. }
                | OperatorKind::CopyVertices { .. }
                | OperatorKind::GatherAllVertices { .. }
                | OperatorKind::GatherSomeVertices { .. }
        );
        if !known {
            out.push(format!("operator {}", op.name));
        }
    }
    if let Some(s) = data.sim_cloths.get(sim) {
        for c in s
            .constraint_sets
            .iter()
            .chain(&s.anti_pinch_constraint_sets)
        {
            let known = matches!(
                c.kind,
                ConstraintKind::StandardLink { .. }
                    | ConstraintKind::StretchLink { .. }
                    | ConstraintKind::CompressibleLink { .. }
                    | ConstraintKind::BendLink { .. }
                    | ConstraintKind::BendStiffness { .. }
                    | ConstraintKind::LocalRange { .. }
                    | ConstraintKind::Transition { .. }
            );
            if !known {
                out.push(format!("constraint set {}", c.name));
            }
        }
    }
    out
}

/// Each element of the array `field` of `v` scaled where it has the fields `names` (floats), by `by`; distances at
/// [`UNLIMITED`] or past it stay.
fn scale_fields(patch: &mut Patcher, v: Value, field: &str, names: &[&str], by: f32) -> Result<()> {
    if !v.has_field(field) {
        return Ok(());
    }
    let e = |x: havok_formats::Error| Error(x.to_string());
    let a = v.field(field).and_then(|f| f.array()).map_err(e)?;
    for i in 0..a.len() {
        let el = a.get(i).map_err(e)?;
        for n in names {
            if el.has_field(n) {
                let f = el.field(n).map_err(e)?;
                let x = f.float().map_err(e)?;
                if x.abs() < UNLIMITED {
                    patch.float(f, x * by)?;
                }
            }
        }
    }
    Ok(())
}

/// A float field of `v` (dotted path) scaled by `by`, if it has it.
fn scale_one(patch: &mut Patcher, v: Value, field: &str, by: f32) -> Result<()> {
    let Ok(f) = path(v, field) else {
        return Ok(());
    };
    let x = f.float().map_err(|e| Error(e.to_string()))?;
    if x.abs() < UNLIMITED {
        patch.float(f, x * by)?;
    }
    Ok(())
}

/// The cloth file `bytes` (`source`, for messages) fitted to the skeleton `moved` (the same bones as `game`, the
/// model's in the game, at their new places), colliders scaled by `ratio` (a bone's, by name).
pub fn fit(
    bytes: &[u8],
    source: &str,
    game: &[SkelBone],
    moved: &[SkelBone],
    ratio: &dyn Fn(&str) -> Option<f32>,
) -> Result<Fitted> {
    let e = havok(source);
    let file = Phive::parse(bytes).map_err(|x| Error(format!("{source}: {x}")))?;
    let tag = Tagfile::read(file.tagfile, None).map_err(&e)?;
    let physics = cloth::read(&tag).map_err(&e)?;
    let skeletons = animation::container(&tag).map_err(&e)?.skeletons;
    let values = Values::read(&tag).map_err(&e)?;
    let mut patch = Patcher::new(&tag).map_err(&e)?;
    let mut out = Fitted::default();

    // the model's bones at rest, in the game and moved, by name
    let by_name = |s: &[SkelBone]| -> HashMap<String, Mat4> {
        s.iter()
            .map(|b| b.name.clone())
            .zip(rest_world(s))
            .collect()
    };
    let (model_old, model_new) = (by_name(game), by_name(moved));

    // the file's skeletons: each bone the model has moves as the model's does; the others follow their parents
    let mut sets: HashMap<String, Set> = HashMap::new();
    for sk in &skeletons {
        let old: Vec<Mat4> = crate::cloth::rest_pose(sk)
            .iter()
            .map(|m| m.to_columns())
            .collect();
        let mut new: Vec<Mat4> = Vec::with_capacity(old.len());
        for (i, b) in sk.bones.iter().enumerate() {
            let parent = sk.parents.get(i).and_then(|&p| usize::try_from(p).ok());
            let w = match (model_old.get(&b.name), model_new.get(&b.name)) {
                (Some(o), Some(n)) => {
                    let mut w = old[i];
                    for k in 0..3 {
                        w[12 + k] += n[12 + k] - o[12 + k];
                    }
                    w
                }
                // a bone the model hasn't: its place relative to its parent, scaled as the nearest bone above it the
                // model has
                _ => match parent.and_then(|p| new.get(p).zip(old.get(p))) {
                    Some((pn, po)) => {
                        let mut local =
                            math::mul(&math::inverse_affine(po).unwrap_or(math::IDENTITY), &old[i]);
                        let mut up = parent;
                        let mut k = None;
                        let mut steps = 0;
                        while let Some(u) = up {
                            if let Some(r) = ratio(&sk.bones[u].name) {
                                k = Some(r);
                                break;
                            }
                            up = sk.parents.get(u).and_then(|&p| usize::try_from(p).ok());
                            steps += 1;
                            if steps > sk.bones.len() {
                                break;
                            }
                        }
                        let k = k.unwrap_or(1.0);
                        for v in &mut local[12..15] {
                            *v *= k;
                        }
                        math::mul(pn, &local)
                    }
                    None => old[i],
                },
            };
            new.push(w);
        }
        sets.insert(
            sk.name.clone(),
            Set {
                names: sk.bones.iter().map(|b| b.name.clone()).collect(),
                old,
                new,
            },
        );
    }
    let set_moved = |s: &Set| {
        s.old
            .iter()
            .zip(&s.new)
            .any(|(o, n)| distance(translation(o), translation(n)) > STILL)
    };
    if !sets.values().any(set_moved) {
        return Ok(out);
    }

    // the skeletons' rest poses: each moved bone's translation relative to its parent
    for item in 1..tag.items.len() {
        let Some(t) = tag.types.get(tag.items[item].type_index) else {
            continue;
        };
        if !matches!(t.name.as_str(), "hkaSkeleton" | "hkSkeleton") {
            continue;
        }
        let array = tag.item(item).map_err(&e)?;
        for k in 0..array.len() {
            let v = array.get(k).map_err(&e)?;
            let name = v.field("name").and_then(|n| n.string()).map_err(&e)?;
            let Some(set) = sets.get(&name) else { continue };
            let Some(sk) = skeletons.iter().find(|s| s.name == name) else {
                continue;
            };
            let pose = v
                .field("referencePose")
                .and_then(|p| p.array())
                .map_err(&e)?;
            for i in 0..set.names.len().min(pose.len()) {
                if distance(translation(&set.old[i]), translation(&set.new[i])) <= STILL
                    && sk
                        .parents
                        .get(i)
                        .and_then(|&p| usize::try_from(p).ok())
                        .is_none_or(|p| {
                            distance(translation(&set.old[p]), translation(&set.new[p])) <= STILL
                        })
                {
                    continue;
                }
                let parent = sk.parents.get(i).and_then(|&p| usize::try_from(p).ok());
                let local = match parent {
                    Some(p) => math::mul(
                        &math::inverse_affine(&set.new[p]).ok_or_else(|| {
                            Error(format!("{source}: skeleton {name}: a bone can't be undone"))
                        })?,
                        &set.new[i],
                    ),
                    None => set.new[i],
                };
                let t = pose
                    .get(i)
                    .and_then(|q| q.field("translation"))
                    .map_err(&e)?;
                patch.floats(t, &translation(&local))?;
            }
        }
    }

    // the parts
    let mut colliders_done: HashSet<usize> = HashSet::new();
    let mut shapes_done: HashSet<usize> = HashSet::new();
    for (d, data) in physics.cloths.iter().enumerate() {
        let Some((sim_values, _)) = values.datas.get(d) else {
            continue;
        };
        let rest = rest_sets(data, &skeletons);
        let set_of = |index: u32| -> Option<&Set> {
            let def = data.transform_sets.get(index as usize)?;
            sets.get(&def.name)
        };
        for (s, sim) in data.sim_cloths.iter().enumerate() {
            let name = if data.sim_cloths.len() > 1 {
                format!("{} {s}", data.name)
            } else {
                data.name.clone()
            };
            let Some(&sim_value) = sim_values.get(s) else {
                continue;
            };
            // the bones the part hangs from (its skin's) and moves (its bone deform's)
            let mut pairs: Vec<Pair> = Vec::new();
            let mut anchor_ratio: Option<f32> = None;
            let mut push = |set: &Set, i: usize| {
                if let (Some(o), Some(n)) = (set.old.get(i), set.new.get(i)) {
                    pairs.push((translation(o), translation(n)));
                    if anchor_ratio.is_none() {
                        anchor_ratio = ratio(&set.names[i]);
                    }
                }
            };
            for op in &data.operators {
                match &op.kind {
                    OperatorKind::ObjectSpaceSkin {
                        transform_subset,
                        transform_set,
                        ..
                    }
                    | OperatorKind::BoneSpaceSkin {
                        transform_subset,
                        transform_set,
                        ..
                    } => {
                        let Some(set) = set_of(*transform_set) else {
                            continue;
                        };
                        if transform_subset.is_empty() {
                            (0..set.names.len()).for_each(|i| push(set, i));
                        } else {
                            transform_subset
                                .iter()
                                .for_each(|&i| push(set, usize::from(i)));
                        }
                    }
                    OperatorKind::SimpleMeshBoneDeform {
                        triangle_bone_pairs: bone_pairs,
                        output_transform_set,
                        ..
                    } => {
                        let Some(set) = set_of(*output_transform_set) else {
                            continue;
                        };
                        for &(bone_offset, _) in bone_pairs {
                            push(set, usize::from(bone_offset) / 64);
                        }
                    }
                    _ => {}
                }
            }
            if pairs.iter().all(|(o, n)| distance(*o, *n) <= STILL) {
                continue;
            }
            let fit = Similarity::fit(&pairs, anchor_ratio.unwrap_or(1.0));
            if fit.is_identity() {
                continue;
            }
            let unknown = unknown_in(data, s);
            if !unknown.is_empty() {
                out.warnings.push(format!(
                    "{source}: {name}: its {} aren't fitted, so it's left as the game's (its cloth hangs where the game's bones were)",
                    unknown.join(", ")
                ));
                continue;
            }
            let worst = pairs
                .iter()
                .map(|(o, n)| distance(fit.apply(*o), *n))
                .fold(0.0f32, f32::max);
            out.lines.push(format!(
                "{name}: {:.2} times its size{}",
                fit.scale,
                if worst > 0.005 {
                    format!(
                        " (its bones up to {:.1} cm from a whole fit)",
                        worst * 100.0
                    )
                } else {
                    String::new()
                }
            ));
            fit_part(&mut patch, &tag, data, sim_value, &fit, &sets, &e)?;
            let _ = &rest;
            // the colliders the part meets: offsets in its map, each collider's place and shape (once)
            let Some(map) = &sim.collidable_transform_map else {
                continue;
            };
            let Some(set) = set_of(map.transform_set) else {
                continue;
            };
            let items = values.collider_items(sim_value).map_err(&e)?;
            let map_value = sim_value.field("collidableTransformMap").map_err(&e)?;
            for (slot, &item) in items.iter().enumerate() {
                let Some(&bone) = map.transform_indices.get(slot) else {
                    continue;
                };
                let bone = bone as usize;
                let (Some(bone_name), Some(new_world)) = (set.names.get(bone), set.new.get(bone))
                else {
                    continue;
                };
                let k = ratio(bone_name).unwrap_or(fit.scale);
                let Some(offset) = map.offsets.get(slot) else {
                    continue;
                };
                let mut offset = *offset;
                for v in &mut offset[12..15] {
                    *v *= k;
                }
                let offset_value = map_value
                    .field("offsets")
                    .and_then(|v| v.array())
                    .and_then(|a| a.get(slot))
                    .map_err(&e)?;
                patch.floats(offset_value, &offset)?;
                if !colliders_done.insert(item) {
                    continue;
                }
                let collidable = tag.item(item).and_then(|a| a.get(0)).map_err(&e)?;
                let place = rigid(&math::mul(new_world, &offset));
                let t = collidable.field("transform").map_err(&e)?;
                let f = transform_floats(t, &place).map_err(&e)?;
                patch.floats(t, &f)?;
                let shape = collidable
                    .field("shape")
                    .and_then(|p| p.dereference())
                    .map_err(&e)?;
                let shape_item = values.item_at.get(&shape.offset).copied().unwrap_or(0);
                if shape_item == 0 || !shapes_done.insert(shape_item) {
                    continue;
                }
                scale_shape(&mut patch, shape, k, &e)?;
            }
        }
    }
    if !patch.changed {
        return Ok(out);
    }
    let tagfile = patch.image.write().map_err(&e)?;
    let written =
        phive::with_tagfile(bytes, &tagfile).map_err(|x| Error(format!("{source}: {x}")))?;
    // what was written reads back
    let back =
        Phive::parse(&written).map_err(|x| Error(format!("{source}: the fitted file: {x}")))?;
    let back_tag = Tagfile::read(back.tagfile, None).map_err(&e)?;
    cloth::read(&back_tag).map_err(&e)?;
    out.bytes = Some(written);
    Ok(out)
}

/// The colliders of a scene's cloth (`edited`, made from the game's file: `game` is what the scene showed of it) that
/// the scene didn't resize or put on another bone take the fitted file's place and size (`fitted`), so that the scene's
/// edits ([`crate::cloth_edit::apply`]) apply on top of the fit. Where a collider sits on its bone isn't asked: Blender
/// hangs an object parented to a bone from the bone's tail, so a skeleton made shorter in Blender moves its colliders
/// along their bones by itself. How many.
pub fn keep_fitted_colliders(
    edited: &mut crate::cloth_edit::ClothScene,
    game: &crate::cloth_edit::ClothScene,
    fitted: &crate::cloth_edit::ClothScene,
) -> usize {
    let mut kept = 0;
    for c in edited.colliders.iter_mut().filter(|c| c.id != 0) {
        let (Some(o), Some(f)) = (
            game.colliders.iter().find(|o| o.id == c.id),
            fitted.colliders.iter().find(|f| f.id == c.id),
        ) else {
            continue;
        };
        if c.bone == o.bone && crate::cloth_edit::same_shape(&c.shape, &o.shape) {
            c.place = f.place;
            c.shape = f.shape.clone();
            kept += 1;
        }
    }
    kept
}

/// A collider's shape (in its own frame) scaled by `k`.
fn scale_shape(
    patch: &mut Patcher,
    shape: Value,
    k: f32,
    e: &dyn Fn(havok_formats::Error) -> Error,
) -> Result<()> {
    match shape.type_name() {
        "hclCapsuleShape" => {
            for f in ["start", "end"] {
                let v = shape.field(f).map_err(e)?;
                let p = v.vector::<4>().map_err(e)?;
                patch.floats(v, &[p[0] * k, p[1] * k, p[2] * k])?;
            }
            scale_one(patch, shape, "radius", k)?;
            let inv = shape.field("capLenSqrdInv").map_err(e)?;
            let x = inv.float().map_err(e)?;
            patch.float(inv, x / (k * k))?;
        }
        "hclSphereShape" => {
            let v = path(shape, "sphere.pos").map_err(e)?;
            let p = v.vector::<4>().map_err(e)?;
            patch.floats(v, &[p[0] * k, p[1] * k, p[2] * k, p[3] * k])?;
        }
        "hclPlaneShape" => {
            let v = shape.field("planeEquation").map_err(e)?;
            let p = v.vector::<4>().map_err(e)?;
            patch.floats(v, &[p[0], p[1], p[2], p[3] * k])?;
        }
        _ => {}
    }
    Ok(())
}

/// One part's places and lengths moved and scaled by `fit` (see the module's notes).
fn fit_part<'t, 'a>(
    patch: &mut Patcher,
    tag: &'t Tagfile<'a>,
    data: &cloth::Cloth,
    sim: Value<'t, 'a>,
    fit: &Similarity,
    sets: &HashMap<String, Set>,
    e: &dyn Fn(havok_formats::Error) -> Error,
) -> Result<()> {
    let set_of = |index: u32| -> Option<&Set> {
        let def = data.transform_sets.get(index as usize)?;
        sets.get(&def.name)
    };
    let s = fit.scale;
    // the particles' rest places, radii
    let poses = sim
        .field("simClothPoses")
        .and_then(|v| v.array())
        .map_err(e)?;
    for i in 0..poses.len() {
        let pose = poses.get(i).and_then(|p| p.dereference()).map_err(e)?;
        let positions = pose.field("positions").and_then(|v| v.array()).map_err(e)?;
        for k in 0..positions.len() {
            let v = positions.get(k).map_err(e)?;
            let p = v.vector::<4>().map_err(e)?;
            patch.floats(v, &fit.apply([p[0], p[1], p[2]]))?;
        }
    }
    scale_fields(patch, sim, "particleDatas", &["radius"], s)?;
    scale_one(patch, sim, "maxParticleRadius", s)?;
    scale_fields(
        patch,
        sim,
        "collidablePinchingDatas",
        &["pinchDetectionRadius"],
        s,
    )?;
    for f in [
        "landscapeCollisionData.landscapeRadius",
        "landscapeCollisionData.pinchDetectionRadius",
    ] {
        scale_one(patch, sim, f, s)?;
    }
    // its constraint sets
    for field in ["staticConstraintSets", "antiPinchConstraintSets"] {
        if !sim.has_field(field) {
            continue;
        }
        let sets = sim.field(field).and_then(|v| v.array()).map_err(e)?;
        for i in 0..sets.len() {
            let c = sets.get(i).and_then(|p| p.dereference()).map_err(e)?;
            match c.type_name() {
                "hclStandardLinkConstraintSet" | "hclStretchLinkConstraintSet" => {
                    scale_fields(patch, c, "links", &["restLength"], s)?;
                }
                "hclCompressibleLinkConstraintSet" => {
                    scale_fields(patch, c, "links", &["restLength", "compressionLength"], s)?;
                }
                "hclBendLinkConstraintSet" => {
                    scale_fields(patch, c, "links", &["bendMinLength", "stretchMaxLength"], s)?;
                }
                "hclBendStiffnessConstraintSet" => {
                    scale_fields(patch, c, "links", &["restCurvature"], 1.0 / s)?;
                    scale_one(patch, c, "maxRestPoseHeightSq", s * s)?;
                }
                "hclLocalRangeConstraintSet" => {
                    let lengths = [
                        "maximumDistance",
                        "shapeRadius",
                        "maxNormalDistance",
                        "minNormalDistance",
                    ];
                    scale_fields(patch, c, "localConstraints", &lengths, s)?;
                    scale_fields(patch, c, "localStiffnessConstraints", &lengths, s)?;
                }
                "hclTransitionConstraintSet" => {
                    scale_fields(patch, c, "perParticleData", &["toSimMaxDistance"], s)?;
                }
                _ => {}
            }
        }
    }
    // its operators: the skin that pins it, the bones it moves
    let ops = data_operators(tag, sim, data)?;
    let by = fit.matrix();
    for (op, v) in data.operators.iter().zip(ops) {
        let Some(v) = v else { continue };
        match &op.kind {
            OperatorKind::ObjectSpaceSkin {
                bone_from_skin_mesh,
                transform_subset,
                transform_set,
                ..
            } => {
                let Some(set) = set_of(*transform_set) else {
                    continue;
                };
                let field = v
                    .field("boneFromSkinMeshTransforms")
                    .and_then(|f| f.array())
                    .map_err(e)?;
                for (i, bfsm) in bone_from_skin_mesh.iter().enumerate() {
                    let t = transform_subset.get(i).map_or(i, |&t| usize::from(t));
                    let (Some(old), Some(new)) = (set.old.get(t), set.new.get(t)) else {
                        continue;
                    };
                    let inv = math::inverse_affine(new)
                        .ok_or_else(|| Error(format!("{}: a bone can't be undone", op.name)))?;
                    let m = math::mul(&inv, &math::mul(&by, &math::mul(old, bfsm)));
                    patch.floats(field.get(i).map_err(e)?, &m)?;
                }
            }
            OperatorKind::BoneSpaceSkin {
                transform_subset,
                transform_set,
                deformer,
                local,
                local_unpacked,
                ..
            } => {
                let Some(set) = set_of(*transform_set) else {
                    continue;
                };
                // the local blocks' field: the packed-normal blocks, or the unpacked ones
                let field = [
                    "localPs",
                    "localPNs",
                    "localPNTs",
                    "localUnpackedPs",
                    "localUnpackedPNs",
                    "localUnpackedPNTs",
                ]
                .into_iter()
                .filter(|f| v.has_field(f))
                .map(|f| v.field(f).and_then(|x| x.array()))
                .collect::<havok_formats::Result<Vec<_>>>()
                .map_err(e)?
                .into_iter()
                .find(|a| !a.is_empty());
                let Some(blocks) = field else { continue };
                let positions: Vec<[[f32; 4]; 16]> = if !local.is_empty() {
                    local.iter().map(|b| b.positions).collect()
                } else {
                    local_unpacked.iter().map(|b| b.positions).collect()
                };
                let mut next_block = [0usize; 4];
                let mut next_local = 0usize;
                for &control in &deformer.control_bytes {
                    let n = match control {
                        0 => 4,
                        1 => 3,
                        2 => 2,
                        3 => 1,
                        _ => continue,
                    };
                    let Some(block) = deformer.blocks[n - 1].get(next_block[n - 1]) else {
                        break;
                    };
                    next_block[n - 1] += 1;
                    let Some(stored) = positions.get(next_local) else {
                        break;
                    };
                    let slots = blocks
                        .get(next_local)
                        .and_then(|b| b.field("localPosition"))
                        .and_then(|p| p.array())
                        .map_err(e)?;
                    for (influence, &bone) in block.bones.iter().enumerate().take(16) {
                        let t = transform_subset
                            .get(usize::from(bone))
                            .map_or(usize::from(bone), |&t| usize::from(t));
                        let (Some(old), Some(new)) = (set.old.get(t), set.new.get(t)) else {
                            continue;
                        };
                        let inv = math::inverse_affine(new)
                            .ok_or_else(|| Error(format!("{}: a bone can't be undone", op.name)))?;
                        let m = math::mul(&inv, &math::mul(&by, old));
                        // a weighted point: its weight in the fourth lane
                        let p = stored[influence];
                        let moved: [f32; 3] = std::array::from_fn(|r| {
                            m[r] * p[0] + m[4 + r] * p[1] + m[8 + r] * p[2] + m[12 + r] * p[3]
                        });
                        patch.floats(slots.get(influence).map_err(e)?, &moved)?;
                    }
                    next_local += 1;
                }
            }
            OperatorKind::SimpleMeshBoneDeform { .. } => {
                let field = v
                    .field("localBoneTransforms")
                    .and_then(|f| f.array())
                    .map_err(e)?;
                for i in 0..field.len() {
                    let m = field.get(i).map_err(e)?;
                    let mut x = m.vector::<16>().map_err(e)?;
                    for k in [2, 6, 10, 14] {
                        x[k] /= s;
                    }
                    patch.floats(m, &x)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// The values of a cloth data's operators (the data whose sim cloth `sim` is), in its order: none for one the file
/// doesn't let us find.
fn data_operators<'t, 'a>(
    tag: &'t Tagfile<'a>,
    sim: Value<'t, 'a>,
    data: &cloth::Cloth,
) -> Result<Vec<Option<Value<'t, 'a>>>> {
    // the cloth data holding this sim cloth
    for item in 1..tag.items.len() {
        if tag
            .types
            .get(tag.items[item].type_index)
            .is_none_or(|t| t.name != "hclClothData")
        {
            continue;
        }
        let Ok(array) = tag.item(item) else { continue };
        for k in 0..array.len() {
            let Ok(d) = array.get(k) else { continue };
            let Ok(sims) = d.field("simClothDatas").and_then(|v| v.array()) else {
                continue;
            };
            let holds = (0..sims.len()).any(|i| {
                sims.get(i)
                    .and_then(|p| p.dereference())
                    .is_ok_and(|v| v.offset == sim.offset)
            });
            if !holds {
                continue;
            }
            let ops = d
                .field("operators")
                .and_then(|v| v.array())
                .map_err(|x| Error(x.to_string()))?;
            return Ok((0..data.operators.len())
                .map(|i| ops.get(i).and_then(|p| p.dereference()).ok())
                .collect());
        }
    }
    Ok(vec![None; data.operators.len()])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fit_of_scale_and_offset() {
        // points halved about (0, 0, 0) then raised 1
        let pairs: Vec<Pair> = [[0.0, 0.0, 0.0], [2.0, 0.0, 0.0], [0.0, 4.0, 2.0]]
            .iter()
            .map(|&p| (p, [0.5 * p[0], 0.5 * p[1] + 1.0, 0.5 * p[2]]))
            .collect();
        let f = Similarity::fit(&pairs, 1.0);
        assert!((f.scale - 0.5).abs() < 1e-6, "{f:?}");
        assert!(distance(f.offset, [0.0, 1.0, 0.0]) < 1e-6, "{f:?}");
        // one point: the scale given, the offset taking it there
        let f = Similarity::fit(&[([1.0, 2.0, 3.0], [1.0, 1.0, 1.0])], 0.5);
        assert_eq!(f.scale, 0.5);
        assert!(distance(f.apply([1.0, 2.0, 3.0]), [1.0, 1.0, 1.0]) < 1e-6);
        assert!(Similarity::fit(&[([1.0; 3], [1.0; 3])], 1.0).is_identity());
    }

    #[test]
    fn a_bone_on_a_scaled_triangle_keeps_its_place_and_turn() {
        // the triangle frame of havok-cloth's SimpleMeshBoneDeform: axes a - c, b - c (c the centroid), their cross
        // product; a bone's transform on it with its normal row divided by s gives S of the old bone
        let tri = [[0.0f32, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
        let frame = |t: [[f32; 3]; 3]| -> Mat4 {
            let c: [f32; 3] = std::array::from_fn(|k| (t[0][k] + t[1][k] + t[2][k]) / 3.0);
            let x: [f32; 3] = std::array::from_fn(|k| t[0][k] - c[k]);
            let y: [f32; 3] = std::array::from_fn(|k| t[1][k] - c[k]);
            let z = [
                x[1] * y[2] - x[2] * y[1],
                x[2] * y[0] - x[0] * y[2],
                x[0] * y[1] - x[1] * y[0],
            ];
            [
                x[0], x[1], x[2], 0.0, y[0], y[1], y[2], 0.0, z[0], z[1], z[2], 0.0, c[0], c[1],
                c[2], 1.0,
            ]
        };
        let local: Mat4 = [
            1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.3, -0.2, 0.7, 1.0,
        ];
        let fit = Similarity {
            scale: 0.5,
            offset: [0.0, 1.0, 0.0],
        };
        let old = math::mul(&frame(tri), &local);
        let moved = tri.map(|p| fit.apply(p));
        let mut l2 = local;
        for k in [2, 6, 10, 14] {
            l2[k] /= fit.scale;
        }
        let new = math::mul(&frame(moved), &l2);
        let want = fit.apply(translation(&old));
        assert!(
            distance(translation(&new), want) < 1e-6,
            "{:?} {want:?}",
            translation(&new)
        );
        // the axes: the old ones scaled by s (the same turn once made unit length)
        for c in 0..3 {
            for r in 0..3 {
                assert!((new[c * 4 + r] - 0.5 * old[c * 4 + r]).abs() < 1e-6);
            }
        }
    }
}

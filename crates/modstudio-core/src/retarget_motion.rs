//! Another character's motion ([`crate::retarget`]'s third part): a clip made for one skeleton (the source: child
//! Link's, say) played by another (the target: adult Link's, as the project's scene has it), and written over the
//! target's clip of the same name.
//!
//! Bones are matched by name. Each matched bone turns from its rest place in the model as the source's does from its
//! own (`W_T = W_S inverse(rest_S) rest_T`, rotations in the model), so two skeletons whose bones rest at other
//! angles (child Link's clavicles sit 10 degrees from adult Link's) make the same motion; a bone of the target's the
//! source hasn't stays at rest relative to its parent. Translations go as [`crate::retarget::Proportions`] fits them:
//! a body bone's moves from its rest place scaled by the ratio of the two bones' lengths, the bones carrying the model
//! keeping the source's travel and their height scaled over the ground under the source's body. Scales are the
//! source's.
//!
//! The result is sampled at every frame and written as curves with fewer keys ([`crate::curve_fit`]: within 0.1
//! degrees and 0.2 mm), into the target's own animation file ([`replace_clips`]).

use std::collections::HashMap;

use modstudio_formats::bfres::ExternalStrings;
use modstudio_formats::bfres_anim::{self, BoneAnim, SkeletalAnim};
use modstudio_formats::bfres_anim_write::{AnimWriter, BoneEdit, CurveEdit, NewTrack};

use crate::anim::{Clip, SkelBone, rest_world};
use crate::curve_fit::{fit_quaternions, fit_values};
use crate::math::{self, Mat4, Quat};
use crate::{Error, Result};

/// A body bone shorter than this (metres) takes its parent's ratio.
const SHORT: f32 = 1e-3;
/// Fit tolerances: rotations (radians: 0.1 degrees), translations (metres: 0.2 mm), scales.
const TURN: f32 = 0.00175;
const MOVE: f32 = 2e-4;
const STRETCH: f32 = 2e-4;
/// The share of the model's height over which a carrier is the hips.
const HIPS_HEIGHT: f32 = 0.3;

fn conjugate(q: Quat) -> Quat {
    [-q[0], -q[1], -q[2], q[3]]
}

fn rotate(q: Quat, v: [f32; 3]) -> [f32; 3] {
    let m = math::from_trs([0.0; 3], q, [1.0; 3]);
    [0, 1, 2].map(|r| m[r] * v[0] + m[4 + r] * v[1] + m[8 + r] * v[2])
}

fn length(v: [f32; 3]) -> f32 {
    (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt()
}

/// A bone carrying the model (a top bone, or one on it): the axis of its parent's space that points up, which way,
/// and its rest heights' ratio (none at the ground: offsets kept as they are).
#[derive(Debug, Clone, Copy)]
struct Carrier {
    up: usize,
    sign: f32,
    height: Option<f32>,
}

/// One target bone's own place at every frame.
#[derive(Debug, Clone, Default)]
pub struct Frames {
    pub t: Vec<[f32; 3]>,
    pub r: Vec<Quat>,
    pub s: Vec<[f32; 3]>,
}

/// The two skeletons, matched, for retargeting clips from one to the other.
pub struct MotionMap {
    source: Vec<SkelBone>,
    target: Vec<SkelBone>,
    /// Per target bone, the source's bone of its name.
    to_source: Vec<Option<usize>>,
    /// Rest rotations in the model.
    rot_s: Vec<Quat>,
    rot_t: Vec<Quat>,
    /// Per target bone: it and its parent rest turned as the source's do (and its parent is the source's bone's
    /// parent), so its own rotation is the source's as it is.
    aligned: Vec<bool>,
    /// Per target bone, its translation's ratio (lengths', or its parent's, or the sizes').
    ratio: Vec<f32>,
    carrier: Vec<Option<Carrier>>,
    /// Target bones, parents first.
    order: Vec<usize>,
    /// The source's body (bones under its hips) and its rest places.
    body_s: Vec<usize>,
    rest_s: Vec<Mat4>,
}

/// Bones of `s`, parents first.
fn parents_first(s: &[SkelBone]) -> Vec<usize> {
    let mut order = Vec::with_capacity(s.len());
    let mut placed = vec![false; s.len()];
    for start in 0..s.len() {
        let mut chain = vec![start];
        while let Some(p) = s[*chain.last().expect("one")].parent {
            if placed[p] || chain.contains(&p) || chain.len() > s.len() {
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
    order
}

/// Each bone's turn in the model at rest: its own rotation after its parents' (scales left out, so a scaled bone's
/// children turn as they would unscaled).
pub fn rest_turns(s: &[SkelBone]) -> Vec<Quat> {
    let mut out = vec![[0.0, 0.0, 0.0, 1.0]; s.len()];
    for b in parents_first(s) {
        let parent = s[b].parent.map_or([0.0, 0.0, 0.0, 1.0], |p| out[p]);
        out[b] = math::normalize_quat(math::quat_mul(parent, s[b].rotation));
    }
    out
}

/// A clip's bone `i` at frame `f` (a whole frame): its own translation, rotation and scale (the skeleton's rest where
/// the clip has none).
fn own_at(clip: &Clip, i: usize, f: usize) -> ([f32; 3], Quat, [f32; 3]) {
    let b = &clip.skeleton[i];
    let track = clip.track_of[i].map(|t| &clip.tracks[t]);
    let pick = |v: Option<&Vec<[f32; 3]>>, rest: [f32; 3]| {
        v.filter(|v| !v.is_empty())
            .map_or(rest, |v| v[f.min(v.len() - 1)])
    };
    let t = pick(track.map(|t| &t.translation), b.translation);
    let s = pick(track.map(|t| &t.scale), b.scale);
    let r = track
        .map(|t| &t.rotation)
        .filter(|v| !v.is_empty())
        .map_or(b.rotation, |v| v[f.min(v.len() - 1)]);
    (t, math::normalize_quat(r), s)
}

/// Each bone's turn in the model at frame `f` of `clip`: its own rotation after its parents' (as [`rest_turns`]).
pub fn clip_turns(clip: &Clip, f: usize) -> Vec<Quat> {
    let s = &clip.skeleton;
    let mut out = vec![[0.0, 0.0, 0.0, 1.0]; s.len()];
    for b in parents_first(s) {
        let parent = s[b].parent.map_or([0.0, 0.0, 0.0, 1.0], |p| out[p]);
        out[b] = math::normalize_quat(math::quat_mul(parent, own_at(clip, b, f).1));
    }
    out
}

/// The size of a skeleton at rest: its largest extent.
fn size(rest: &[Mat4]) -> f32 {
    (0..3)
        .map(|a| {
            let v = rest.iter().map(|m| m[12 + a]);
            v.clone().fold(f32::MIN, f32::max) - v.fold(f32::MAX, f32::min)
        })
        .fold(0.0, f32::max)
}

fn depth(s: &[SkelBone], i: usize) -> usize {
    match s[i].parent {
        None => 0,
        Some(p) if s[p].parent.is_none() => 1,
        Some(_) => 2,
    }
}

impl MotionMap {
    pub fn new(source: Vec<SkelBone>, target: Vec<SkelBone>) -> Result<Self> {
        let rest_s = rest_world(&source);
        let rest_t = rest_world(&target);
        let (ss, st) = (size(&rest_s), size(&rest_t));
        if ss <= SHORT || st <= SHORT {
            return Err(Error("a skeleton without a size to retarget to".into()));
        }
        let overall = st / ss;
        let index: HashMap<&str, usize> = source
            .iter()
            .enumerate()
            .map(|(i, b)| (b.name.as_str(), i))
            .collect();
        let to_source: Vec<Option<usize>> = target
            .iter()
            .map(|b| index.get(b.name.as_str()).copied())
            .collect();
        let (rot_s, rot_t) = (rest_turns(&source), rest_turns(&target));
        let order = parents_first(&target);
        let same = |a: Quat, b: Quat| crate::curve_fit::angle_between(a, b) < 1e-5;
        let aligned: Vec<bool> = (0..target.len())
            .map(|b| {
                let Some(s) = to_source[b] else { return false };
                let parents = match (target[b].parent, source[s].parent) {
                    (None, None) => true,
                    (Some(pt), Some(ps)) => to_source[pt] == Some(ps) && same(rot_t[pt], rot_s[ps]),
                    _ => false,
                };
                parents && same(rot_t[b], rot_s[s])
            })
            .collect();
        // ratios, parents first
        let mut ratio = vec![overall; target.len()];
        for &b in &order {
            let own = to_source[b].and_then(|s| {
                let (a, c) = (length(source[s].translation), length(target[b].translation));
                (a > SHORT && c > SHORT).then_some(c / a)
            });
            ratio[b] = own.unwrap_or_else(|| target[b].parent.map_or(overall, |p| ratio[p]));
        }
        // carriers: the target's top bones and the bones on them, with the source's of their name
        let carrier: Vec<Option<Carrier>> = (0..target.len())
            .map(|b| {
                if depth(&target, b) > 1 {
                    return None;
                }
                let s = to_source[b]?;
                let frame = target[b].parent.map_or(math::IDENTITY, |p| rest_t[p]);
                (0..3).find_map(|a| {
                    let mut axis = [0.0; 3];
                    axis[a] = 1.0;
                    let up = math::normalize3(math::transform_normal(&frame, axis))[1];
                    (up.abs() > 0.999).then(|| {
                        let sign = up.signum();
                        let (ys, yt) = (
                            sign * source[s].translation[a],
                            sign * target[b].translation[a],
                        );
                        Carrier {
                            up: a,
                            sign,
                            height: (ys > 0.01 && yt > 0.0).then_some(yt / ys),
                        }
                    })
                })
            })
            .collect();
        // the source's body: bones under a carrier at the hips' height
        let lo = rest_s.iter().map(|m| m[13]).fold(f32::MAX, f32::min);
        let hs = rest_s.iter().map(|m| m[13]).fold(f32::MIN, f32::max) - lo;
        let under_hips = |mut i: usize| -> bool {
            let mut steps = 0;
            while let Some(p) = source[i].parent {
                if depth(&source, p) <= 1 {
                    return rest_s[p][13] - lo >= HIPS_HEIGHT * hs;
                }
                i = p;
                steps += 1;
                if steps > source.len() {
                    break;
                }
            }
            false
        };
        let body_s: Vec<usize> = (0..source.len())
            .filter(|&i| depth(&source, i) > 1 && under_hips(i))
            .collect();
        Ok(MotionMap {
            source,
            target,
            to_source,
            rot_s,
            rot_t,
            aligned,
            ratio,
            carrier,
            order,
            body_s,
            rest_s,
        })
    }

    /// The target's bones the source has (their names).
    pub fn matched(&self) -> usize {
        self.to_source.iter().filter(|s| s.is_some()).count()
    }

    /// The height of the source's body's lowest point over its rest one at `pose` (source places in the model),
    /// measured in the space of the source bone `frame`, along its axis `up`.
    fn ground(&self, pose: &[Mat4], frame: Option<usize>, up: usize, sign: f32) -> f32 {
        if self.body_s.is_empty() {
            return 0.0;
        }
        let local = |p: &[Mat4], i: usize, inv: &Option<Mat4>| {
            let at = [p[i][12], p[i][13], p[i][14]];
            sign * inv.as_ref().map_or(at, |m| math::transform_point(m, at))[up]
        };
        let inv_now = frame.and_then(|f| math::inverse_affine(&pose[f]));
        let inv_rest = frame.and_then(|f| math::inverse_affine(&self.rest_s[f]));
        let now = self
            .body_s
            .iter()
            .map(|&i| local(pose, i, &inv_now))
            .fold(f32::MAX, f32::min);
        let rest = self
            .body_s
            .iter()
            .map(|&i| local(&self.rest_s, i, &inv_rest))
            .fold(f32::MAX, f32::min);
        now - rest
    }

    /// `clip` (sampled with the source's skeleton) on the target: per target bone, its own place at every frame (none
    /// for one the source hasn't, which stays at rest relative to its parent).
    pub fn apply(&self, clip: &Clip) -> Vec<Option<Frames>> {
        let n = clip.frame_count.max(0) as usize + 1;
        let mut out: Vec<Option<Frames>> = self
            .to_source
            .iter()
            .map(|s| {
                s.map(|_| Frames {
                    t: Vec::with_capacity(n),
                    r: Vec::with_capacity(n),
                    s: Vec::with_capacity(n),
                })
            })
            .collect();
        let mut world_t: Vec<Quat> = vec![[0.0, 0.0, 0.0, 1.0]; self.target.len()];
        for f in 0..n {
            let pose = clip.pose(f as f32);
            let turns = clip_turns(clip, f);
            let mut grounds: HashMap<(Option<usize>, usize), f32> = HashMap::new();
            for &b in &self.order {
                let tb = &self.target[b];
                let parent_world = tb.parent.map_or([0.0, 0.0, 0.0, 1.0], |p| world_t[p]);
                let Some(s) = self.to_source[b] else {
                    world_t[b] = math::quat_mul(parent_world, tb.rotation);
                    continue;
                };
                let sb = &self.source[s];
                // the source bone's own place this frame, and its turn in the model
                let (ts, own_r, scale) = own_at(clip, s, f);
                let local_r = if self.aligned[b] {
                    // the source's own rotation, as it is (no products to put noise into it)
                    own_r
                } else {
                    let w = math::quat_mul(
                        math::quat_mul(turns[s], conjugate(self.rot_s[s])),
                        self.rot_t[b],
                    );
                    math::normalize_quat(math::quat_mul(
                        conjugate(parent_world),
                        math::normalize_quat(w),
                    ))
                };
                world_t[b] = math::normalize_quat(math::quat_mul(parent_world, local_r));
                // the translation: the source's move from its rest place, in the target parent's space
                let corr = match (tb.parent, sb.parent) {
                    (Some(pt), Some(ps)) => {
                        math::quat_mul(conjugate(self.rot_t[pt]), self.rot_s[ps])
                    }
                    _ => [0.0, 0.0, 0.0, 1.0],
                };
                let off = rotate(corr, std::array::from_fn(|k| ts[k] - sb.translation[k]));
                let tt = tb.translation;
                let t = match self.carrier[b] {
                    None => std::array::from_fn(|k| tt[k] + self.ratio[b] * off[k]),
                    Some(Carrier { height: None, .. }) => std::array::from_fn(|k| tt[k] + off[k]),
                    Some(Carrier {
                        up,
                        sign,
                        height: Some(h),
                    }) => {
                        let g = *grounds
                            .entry((sb.parent, up))
                            .or_insert_with(|| self.ground(&pose, sb.parent, up, sign));
                        let mut t: [f32; 3] = std::array::from_fn(|k| tt[k] + off[k]);
                        // up: over the ground under the source's body, scaled
                        let (yt, dy) = (sign * tt[up], sign * off[up]);
                        t[up] = sign * (yt + g + h * (dy - g));
                        t
                    }
                };
                let o = out[b].as_mut().expect("matched");
                o.t.push(t);
                o.r.push(local_r);
                o.s.push(scale);
            }
        }
        // each rotation in the same hemisphere as the one before
        for o in out.iter_mut().flatten() {
            for k in 1..o.r.len() {
                let (p, c) = (o.r[k - 1], o.r[k]);
                if p[0] * c[0] + p[1] * c[1] + p[2] * c[2] + p[3] * c[3] < 0.0 {
                    o.r[k] = [-c[0], -c[1], -c[2], -c[3]];
                }
            }
        }
        out
    }
}

/// A component's values over the frames: none if it holds one value, else its fitted keys.
fn keyed(values: &[f32], tolerance: f32, target: u32) -> Option<CurveEdit> {
    let first = *values.first()?;
    if values.iter().all(|v| (v - first).abs() <= tolerance * 0.5) {
        return None;
    }
    let k = fit_values(values, tolerance);
    Some(CurveEdit::Keyed {
        target,
        frames: k.frames,
        values: k.values,
        slopes: k.slopes,
    })
}

/// What a target track becomes from `frames` (its bone's place at every frame): base values from the first frame,
/// a fitted curve for each component that moves. `quaternion`: the bone's rotation is a quaternion (else Euler angles,
/// kept near the frame before's, starting near `euler_rest`).
fn bone_edit(frames: &Frames, quaternion: bool, euler_rest: [f32; 3]) -> BoneEdit {
    use modstudio_formats::bfres_anim::target;
    let mut curves = Vec::new();
    let axis = |v: &[[f32; 3]], k: usize| -> Vec<f32> { v.iter().map(|x| x[k]).collect() };
    for k in 0..3 {
        if let Some(c) = keyed(
            &axis(&frames.t, k),
            MOVE,
            target::TRANSLATE_X + 4 * k as u32,
        ) {
            curves.push(c);
        }
        if let Some(c) = keyed(&axis(&frames.s, k), STRETCH, target::SCALE_X + 4 * k as u32) {
            curves.push(c);
        }
    }
    let base_rotation = if quaternion {
        let q0 = frames.r[0];
        if frames
            .r
            .iter()
            .any(|q| crate::curve_fit::angle_between(*q, q0) > TURN * 0.5)
        {
            let (f, v) = fit_quaternions(&frames.r, TURN);
            curves.push(CurveEdit::KeyedQuaternion {
                frames: f,
                values: v,
            });
        }
        q0
    } else {
        let mut near = euler_rest;
        let angles: Vec<[f32; 3]> = frames
            .r
            .iter()
            .map(|q| {
                near = math::euler_xyz_near(*q, near);
                near
            })
            .collect();
        // the three angles keyed together (near gimbal lock they swing apart while the rotation barely moves)
        let q0 = frames.r[0];
        if frames
            .r
            .iter()
            .any(|q| crate::curve_fit::angle_between(*q, q0) > TURN * 0.5)
        {
            let keys = crate::curve_fit::fit_euler(&angles, TURN);
            for (k, key) in keys.into_iter().enumerate() {
                let first = angles[0][k];
                if angles.iter().all(|a| (a[k] - first).abs() <= TURN * 0.1) {
                    continue;
                }
                curves.push(CurveEdit::Keyed {
                    target: target::ROTATE_X + 4 * k as u32,
                    frames: key.frames,
                    values: key.values,
                    slopes: key.slopes,
                });
            }
        }
        [angles[0][0], angles[0][1], angles[0][2], 1.0]
    };
    BoneEdit {
        base_scale: frames.s[0],
        base_rotation,
        base_translation: frames.t[0],
        curves,
    }
}

/// What [`replace_clips`] did to one file.
#[derive(Debug, Default)]
pub struct Replaced {
    /// The file written again; none if no clip was taken.
    pub bytes: Option<Vec<u8>>,
    /// Clips taken from the source.
    pub taken: Vec<String>,
    /// Clips the source has under the same name at another length, left as the target's.
    pub other_length: Vec<String>,
    /// Clips taken at the source's length, another than the target's (with `other_lengths`).
    pub relengthed: Vec<String>,
}

/// Replaces clips of the target's animation file `data` (decompressed; `file` names it) by the source's clips of the
/// same name: `source_clips(name)` gives one sampled with the source's skeleton, if the source has it. A clip of
/// another length is taken only with `other_lengths` (the game's events for its frames, sounds and effects, stay at
/// their frames). Target bones the source hasn't keep the target's own tracks.
pub fn replace_clips(
    map: &MotionMap,
    data: &[u8],
    strings: &ExternalStrings,
    file: &str,
    source_clips: &mut dyn FnMut(&str) -> Option<Clip>,
    other_lengths: bool,
) -> Result<Replaced> {
    let parsed =
        bfres_anim::parse(data, Some(strings)).map_err(|e| Error(format!("{file}: {e}")))?;
    let mut writer = AnimWriter::new(data).map_err(|e| Error(format!("{file}: {e}")))?;
    let mut out = Replaced::default();
    let index: HashMap<&str, usize> = map
        .target
        .iter()
        .enumerate()
        .map(|(i, b)| (b.name.as_str(), i))
        .collect();
    for anim in &parsed.anims {
        let Some(clip) = source_clips(&anim.name) else {
            continue;
        };
        if clip.frame_count != anim.frame_count {
            if !other_lengths {
                out.other_length.push(anim.name.clone());
                continue;
            }
            writer
                .set_frame_count(anim, clip.frame_count)
                .map_err(|e| Error(format!("{file}: {}: {e}", anim.name)))?;
            out.relengthed.push(anim.name.clone());
        }
        let frames = map.apply(&clip);
        take_clip(&mut writer, data, anim, &frames, map, &index)
            .map_err(|e| Error(format!("{file}: {}: {e}", anim.name)))?;
        out.taken.push(anim.name.clone());
    }
    if !out.taken.is_empty() {
        let bytes = writer
            .finish(&parsed.anims)
            .map_err(|e| Error(format!("{file}: {e}")))?;
        bfres_anim::parse(&bytes, Some(strings))
            .map_err(|e| Error(format!("{file}: the written file doesn't read back: {e}")))?;
        modstudio_formats::bfres_anim_write::check_relocations(&bytes)
            .map_err(|e| Error(format!("{file}: {e}")))?;
        out.bytes = Some(bytes);
    }
    Ok(out)
}

/// One target clip given the source's motion (`frames`, per target bone).
fn take_clip(
    w: &mut AnimWriter,
    data: &[u8],
    anim: &SkeletalAnim,
    frames: &[Option<Frames>],
    map: &MotionMap,
    index: &HashMap<&str, usize>,
) -> Result<()> {
    let mut tracked = vec![false; map.target.len()];
    for (bi, b) in anim.bones.iter().enumerate() {
        let Some(&t) = index.get(b.name.as_str()) else {
            continue;
        };
        tracked[t] = true;
        let Some(f) = &frames[t] else { continue };
        let edit = bone_edit(f, b.quaternion(), map.target[t].euler);
        w.edit_bone(data, anim, bi, &edit)
            .map_err(|e| Error(e.to_string()))?;
    }
    // bones the source moves that the target's clip has no track for: tracks added, where they leave their rest
    let mut tracks = Vec::new();
    for (t, f) in frames.iter().enumerate() {
        let Some(f) = f else { continue };
        if tracked[t] {
            continue;
        }
        let rest = &map.target[t];
        let still =
            f.t.iter()
                .all(|v| (0..3).all(|k| (v[k] - rest.translation[k]).abs() <= MOVE))
                && f.r
                    .iter()
                    .all(|q| crate::curve_fit::angle_between(*q, rest.rotation) <= TURN)
                && f.s
                    .iter()
                    .all(|v| (0..3).all(|k| (v[k] - rest.scale[k]).abs() <= STRETCH));
        if still {
            continue;
        }
        let reference = reference_track(anim, &map.target, t);
        let quaternion = reference.is_some_and(BoneAnim::quaternion);
        tracks.push(NewTrack {
            name: rest.name.clone(),
            quaternion,
            flags: reference.map_or(1 << 23, |r| r.flags & (1 << 23)),
            edit: bone_edit(f, quaternion, rest.euler),
        });
    }
    if !tracks.is_empty() {
        w.add_bones(data, anim, &tracks)
            .map_err(|e| Error(e.to_string()))?;
    }
    Ok(())
}

/// What [`take_motion`] did: a line per file written, notes, and the files (romfs paths).
#[derive(Debug, Default, Clone)]
pub struct MotionReport {
    pub lines: Vec<String>,
    pub notes: Vec<String>,
    pub files: Vec<String>,
    /// Clips taken, and clips left for another length, in all.
    pub taken: usize,
    pub other_length: usize,
}

/// Gives the model `target` (the game's model, a romfs path) the motion of `source` (another model): every clip of
/// the target's animation files (its actors', its own) that the source's files have under the same name is replaced
/// by the source's, retargeted to the skeleton of `built` (the built model, a path `romfs` resolves; the game's model
/// where the build wrote none). Files are read through `romfs` (with the mod's overlay: the files a build fitted to
/// new proportions are the base) and the changed ones written under `mod_romfs`, compressed.
pub fn take_motion(
    romfs: &modstudio_formats::romfs::Romfs,
    cache_dir: Option<&std::path::Path>,
    source: &str,
    target: &str,
    built: &str,
    mod_romfs: &std::path::Path,
    other_lengths: bool,
) -> Result<MotionReport> {
    use crate::Context;
    let mut decoder = romfs.decoder()?;
    let strings = crate::model::load_external_strings(romfs, &mut decoder)?;
    let source_skeleton = crate::anim::load_skeleton(romfs, &mut decoder, &strings, source)?;
    let target_skeleton = crate::anim::load_skeleton(romfs, &mut decoder, &strings, built)?;
    let map = MotionMap::new(source_skeleton.clone(), target_skeleton)?;
    let mut report = MotionReport::default();
    // the source's clips by name (the first file that has one), and those files, decompressed
    let mut source_file: HashMap<String, String> = HashMap::new();
    for e in crate::anim::list(romfs, cache_dir, source)? {
        if e.kind != "cutscene" {
            source_file.entry(e.name).or_insert(e.file);
        }
    }
    let mut source_bytes: HashMap<String, Vec<u8>> = HashMap::new();
    let wanted: std::collections::BTreeSet<&String> = source_file.values().collect();
    for f in wanted {
        source_bytes.insert(f.clone(), romfs.read(&mut decoder, f).context(f)?);
    }
    let targets: Vec<crate::anim::AnimSource> =
        crate::anim::anim_files(romfs.root(), cache_dir, target)
            .into_iter()
            .filter(|s| s.kind != "cutscene")
            .collect();
    let unmatched = map.target.len() - map.matched();
    if unmatched > 0 {
        let names: Vec<&str> = map
            .target
            .iter()
            .zip(&map.to_source)
            .filter(|(_, s)| s.is_none())
            .map(|(b, _)| b.name.as_str())
            .take(6)
            .collect();
        report.notes.push(format!(
            "{unmatched} of the model's bones aren't the source's ({}{}): they keep the model's own tracks",
            names.join(", "),
            if unmatched > 6 { ", ..." } else { "" }
        ));
    }
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, 6);
    let chunk = targets.len().div_ceil(threads).max(1);
    type Done = Result<Vec<(String, Replaced)>>;
    let done: Vec<Done> = std::thread::scope(|s| {
        let handles: Vec<_> = targets
            .chunks(chunk)
            .map(|part| {
                let (map, strings, source_file, source_bytes, source_skeleton) = (
                    &map,
                    &strings,
                    &source_file,
                    &source_bytes,
                    &source_skeleton,
                );
                s.spawn(move || -> Done {
                    let mut decoder = romfs.decoder()?;
                    let mut out = Vec::new();
                    for t in part {
                        let data = romfs.read(&mut decoder, &t.file).context(&t.file)?;
                        let mut clips = |name: &str| -> Option<Clip> {
                            let file = source_file.get(name)?;
                            let bytes = source_bytes.get(file)?;
                            let anim = bfres_anim::find(bytes, Some(strings), name).ok()?;
                            Some(Clip::sample(file, &anim, source_skeleton.clone()))
                        };
                        let r =
                            replace_clips(map, &data, strings, &t.file, &mut clips, other_lengths)?;
                        if let Some(bytes) = &r.bytes {
                            let path = mod_romfs.join(&t.file);
                            if let Some(dir) = path.parent() {
                                std::fs::create_dir_all(dir).context(dir.display())?;
                            }
                            std::fs::write(&path, modstudio_formats::zs::compress(bytes))
                                .context(path.display())?;
                        }
                        out.push((t.file.clone(), Replaced { bytes: None, ..r }));
                    }
                    Ok(out)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| {
                h.join()
                    .unwrap_or_else(|_| Err(Error("a retargeting thread failed".into())))
            })
            .collect()
    });
    let short = |s: &str| {
        s.trim_start_matches("Model/")
            .split('.')
            .next()
            .unwrap_or(s)
            .to_owned()
    };
    for part in done {
        for (file, r) in part? {
            report.taken += r.taken.len();
            report.other_length += r.other_length.len();
            if r.taken.is_empty() && r.other_length.is_empty() {
                continue;
            }
            report.lines.push(format!(
                "{}: {} clip(s) from {}{}",
                short(&file),
                r.taken.len(),
                short(source),
                if r.other_length.is_empty() {
                    String::new()
                } else {
                    format!(
                        "; {} of another length left as they were ({}{})",
                        r.other_length.len(),
                        r.other_length
                            .iter()
                            .take(4)
                            .cloned()
                            .collect::<Vec<_>>()
                            .join(", "),
                        if r.other_length.len() > 4 {
                            ", ..."
                        } else {
                            ""
                        }
                    )
                }
            ));
            if !r.relengthed.is_empty()
                && let Some(events) = crate::anim_edit::event_file(romfs, &file)
            {
                report.notes.push(format!(
                    "{}: {} clip(s) taken at the source's length ({}{}); the game's events for them ({events}: sounds, effects and the like at given frames) stay at their frames",
                    short(&file),
                    r.relengthed.len(),
                    r.relengthed.iter().take(4).cloned().collect::<Vec<_>>().join(", "),
                    if r.relengthed.len() > 4 { ", ..." } else { "" }
                ));
            }
            if !r.taken.is_empty() {
                report.files.push(file);
            }
        }
    }
    if report.other_length > 0 {
        report.notes.push(format!(
            "{} clip(s) the source has at another length were left as the model's (taking them would put the game's sounds and effects for their frames out of step): \"also those of another length\" takes them",
            report.other_length
        ));
    }
    Ok(report)
}

/// What [`add_missing`] did.
#[derive(Debug, Default, Clone)]
pub struct AddReport {
    pub lines: Vec<String>,
    pub notes: Vec<String>,
    pub files: Vec<String>,
    pub added: usize,
}

/// The first word of an animation's name (`Hammer_Attack_Jump`: `Hammer`), which groups it with its kind.
fn first_word(name: &str) -> &str {
    name.split(['_', '-']).next().unwrap_or(name)
}

/// Whether `name` is one `filter` asks for: any of its words (spaces or commas between them) in it, ignoring case;
/// an empty filter asks for all.
pub fn wanted(name: &str, filter: &str) -> bool {
    let words: Vec<String> = filter
        .split([' ', ','])
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect();
    let n = name.to_lowercase();
    words.is_empty() || words.iter().any(|w| n.contains(w.as_str()))
}

/// Gives the model `target` (the game's model, a romfs path) the clips `source` (another model) has and its own files
/// don't (by name; `filter`: words one of which a name must hold, [`wanted`]), each retargeted to the skeleton of
/// `built` (the built model, a path `romfs` resolves) and added to the target's file that holds the most clips of its
/// name's first word (child Link's push clips go beside his own push clips), so the game finds it where the model's
/// actors look for their animations. Files are read through `romfs` (with the mod's overlay: what the build wrote
/// before is the base) and the changed ones written under `mod_romfs`, compressed.
pub fn add_missing(
    romfs: &modstudio_formats::romfs::Romfs,
    cache_dir: Option<&std::path::Path>,
    source: &str,
    target: &str,
    built: &str,
    mod_romfs: &std::path::Path,
    filter: &str,
) -> Result<AddReport> {
    use crate::Context;
    let mut decoder = romfs.decoder()?;
    let strings = crate::model::load_external_strings(romfs, &mut decoder)?;
    let source_skeleton = crate::anim::load_skeleton(romfs, &mut decoder, &strings, source)?;
    let target_skeleton = crate::anim::load_skeleton(romfs, &mut decoder, &strings, built)?;
    let map = MotionMap::new(source_skeleton.clone(), target_skeleton)?;
    let mut report = AddReport::default();
    // the target's clips and files (not its cutscenes), the source's clips
    // (the actors' files: a model's own file and its cutscenes hold clips of its own)
    let target_list: Vec<crate::anim::AnimEntry> = crate::anim::list(romfs, cache_dir, target)?
        .into_iter()
        .filter(|e| e.kind == "actor")
        .collect();
    let has: std::collections::HashSet<&str> =
        target_list.iter().map(|e| e.name.as_str()).collect();
    let mut files: Vec<&str> = Vec::new();
    for e in &target_list {
        if !files.contains(&e.file.as_str()) {
            files.push(&e.file);
        }
    }
    if files.is_empty() {
        return Err(Error(format!(
            "{target}: no animation file of its own to add clips to"
        )));
    }
    let mut missing: Vec<(String, String)> = Vec::new(); // (name, source file)
    let mut seen = std::collections::HashSet::new();
    for e in crate::anim::list(romfs, cache_dir, source)? {
        if e.kind != "actor" || has.contains(e.name.as_str()) || !wanted(&e.name, filter) {
            continue;
        }
        if seen.insert(e.name.clone()) {
            missing.push((e.name, e.file));
        }
    }
    if missing.is_empty() {
        return Ok(report);
    }
    // each one's file: the one with the most clips of its first word, else the one with the most clips
    let count_in = |file: &str, word: Option<&str>| {
        target_list
            .iter()
            .filter(|e| e.file == file && word.is_none_or(|w| first_word(&e.name) == w))
            .count()
    };
    let busiest = *files
        .iter()
        .max_by_key(|f| count_in(f, None))
        .expect("a file");
    let mut by_file: HashMap<&str, Vec<&(String, String)>> = HashMap::new();
    for m in &missing {
        let word = first_word(&m.0);
        let best = files
            .iter()
            .copied()
            .max_by_key(|f| count_in(f, Some(word)))
            .filter(|f| count_in(f, Some(word)) > 0)
            .unwrap_or(busiest);
        by_file.entry(best).or_default().push(m);
    }
    let mut source_bytes: HashMap<String, Vec<u8>> = HashMap::new();
    for m in &missing {
        if !source_bytes.contains_key(&m.1) {
            source_bytes.insert(m.1.clone(), romfs.read(&mut decoder, &m.1).context(&m.1)?);
        }
    }
    let mut jobs: Vec<(&str, Vec<&(String, String)>)> = by_file.into_iter().collect();
    jobs.sort_by_key(|(f, _)| *f);
    type Done = Result<(String, usize, Vec<String>)>;
    let done: Vec<Done> = std::thread::scope(|s| {
        let handles: Vec<_> = jobs
            .iter()
            .map(|(file, clips)| {
                let (map, strings, source_bytes, source_skeleton) =
                    (&map, &strings, &source_bytes, &source_skeleton);
                s.spawn(move || -> Done {
                    let mut decoder = romfs.decoder()?;
                    let data = romfs.read(&mut decoder, file).context(*file)?;
                    let parsed = bfres_anim::parse(&data, Some(strings))
                        .map_err(|e| Error(format!("{file}: {e}")))?;
                    let Some(template) = parsed.anims.first() else {
                        return Ok((file.to_string(), 0, Vec::new()));
                    };
                    // how the file keeps each bone's rotation (a quaternion or Euler angles), from its tracks
                    let mut convention: HashMap<&str, (bool, u32)> = HashMap::new();
                    for a in &parsed.anims {
                        for b in &a.bones {
                            convention
                                .entry(b.name.as_str())
                                .or_insert((b.quaternion(), b.flags & (1 << 23)));
                        }
                    }
                    let mut writer =
                        AnimWriter::new(&data).map_err(|e| Error(format!("{file}: {e}")))?;
                    let mut names = Vec::new();
                    for (name, sf) in clips {
                        let Some(bytes) = source_bytes.get(sf) else {
                            continue;
                        };
                        let Ok(anim) = bfres_anim::find(bytes, Some(strings), name) else {
                            continue;
                        };
                        let clip = Clip::sample(sf, &anim, source_skeleton.clone());
                        let frames = map.apply(&clip);
                        let mut tracks = Vec::new();
                        for (t, f) in frames.iter().enumerate() {
                            let Some(f) = f else { continue };
                            let s = map.to_source[t].expect("matched");
                            let rest = &map.target[t];
                            let moves = clip.track_of[s].is_some()
                                || f.t.iter().any(|v| {
                                    (0..3).any(|k| (v[k] - rest.translation[k]).abs() > MOVE)
                                })
                                || f.r.iter().any(|q| {
                                    crate::curve_fit::angle_between(*q, rest.rotation) > TURN
                                });
                            if !moves {
                                continue;
                            }
                            let (quaternion, flags) = convention
                                .get(rest.name.as_str())
                                .copied()
                                .unwrap_or((false, 1 << 23));
                            tracks.push(NewTrack {
                                name: rest.name.clone(),
                                quaternion,
                                flags,
                                edit: bone_edit(f, quaternion, rest.euler),
                            });
                        }
                        writer
                            .add_anim(
                                &data,
                                template,
                                name,
                                clip.frame_count,
                                clip.looping,
                                &tracks,
                            )
                            .map_err(|e| Error(format!("{file}: {name}: {e}")))?;
                        names.push(name.clone());
                    }
                    if names.is_empty() {
                        return Ok((file.to_string(), 0, names));
                    }
                    let bytes = writer
                        .finish(&parsed.anims)
                        .map_err(|e| Error(format!("{file}: {e}")))?;
                    bfres_anim::parse(&bytes, Some(strings)).map_err(|e| {
                        Error(format!("{file}: the written file doesn't read back: {e}"))
                    })?;
                    modstudio_formats::bfres_anim_write::check_relocations(&bytes)
                        .map_err(|e| Error(format!("{file}: {e}")))?;
                    let path = mod_romfs.join(file);
                    if let Some(dir) = path.parent() {
                        std::fs::create_dir_all(dir).context(dir.display())?;
                    }
                    std::fs::write(&path, modstudio_formats::zs::compress(&bytes))
                        .context(path.display())?;
                    Ok((file.to_string(), names.len(), names))
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| {
                h.join()
                    .unwrap_or_else(|_| Err(Error("a retargeting thread failed".into())))
            })
            .collect()
    });
    let short = |s: &str| {
        s.trim_start_matches("Model/")
            .split('.')
            .next()
            .unwrap_or(s)
            .to_owned()
    };
    for d in done {
        let (file, n, names) = d?;
        if n == 0 {
            continue;
        }
        report.added += n;
        report.lines.push(format!(
            "{}: {n} clip(s) added from {} ({}{})",
            short(&file),
            short(source),
            names.iter().take(4).cloned().collect::<Vec<_>>().join(", "),
            if n > 4 { ", ..." } else { "" }
        ));
        report.files.push(file);
    }
    if report.added > 0 {
        report.notes.push(format!(
            "{} clip(s) added from {}: the game plays them where the model's animation sequence asks for them by name; their sounds and effects (the other model's event files) don't come with them",
            report.added,
            short(source)
        ));
    }
    Ok(report)
}

/// The track of `anim` a new track for bone `i` takes after: its nearest parent's that has one, else the first.
fn reference_track<'a>(
    anim: &'a SkeletalAnim,
    skeleton: &[SkelBone],
    i: usize,
) -> Option<&'a BoneAnim> {
    let mut at = skeleton[i].parent;
    let mut steps = 0;
    while let Some(p) = at {
        if let Some(b) = anim.bones.iter().find(|b| b.name == skeleton[p].name) {
            return Some(b);
        }
        steps += 1;
        if steps > skeleton.len() {
            break;
        }
        at = skeleton[p].parent;
    }
    anim.bones.first()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bone(name: &str, parent: Option<usize>, t: [f32; 3], r: Quat) -> SkelBone {
        SkelBone {
            name: name.into(),
            parent,
            translation: t,
            rotation: r,
            euler: [0.0; 3],
            scale: [1.0; 3],
        }
    }

    #[test]
    fn a_bone_turned_at_rest_takes_the_same_turn_in_the_model() {
        // source: Arm along x at rest; target: Arm resting turned 90 degrees about z (along y), half as long
        let id = [0.0, 0.0, 0.0, 1.0];
        let quarter = math::quat_from_euler_xyz([0.0, 0.0, std::f32::consts::FRAC_PI_2]);
        let source = vec![
            bone("Root", None, [0.0; 3], id),
            bone("Hips", Some(0), [0.0, 1.0, 0.0], id),
            bone("Arm", Some(1), [1.0, 0.0, 0.0], id),
        ];
        let target = vec![
            bone("Root", None, [0.0; 3], id),
            bone("Hips", Some(0), [0.0, 0.5, 0.0], id),
            bone("Arm", Some(1), [0.0, 0.5, 0.0], quarter),
        ];
        let map = MotionMap::new(source.clone(), target).unwrap();
        assert_eq!(map.matched(), 3);
        // the source's Arm turned 30 degrees about x: the target's Arm turns 30 degrees about the model's x too
        let turn = math::quat_from_euler_xyz([0.5, 0.0, 0.0]);
        let w_s = math::quat_mul(turn, id);
        let w = math::normalize_quat(math::quat_mul(
            math::quat_mul(w_s, conjugate(map.rot_s[2])),
            map.rot_t[2],
        ));
        let want = math::quat_mul(turn, quarter);
        assert!(crate::curve_fit::angle_between(w, want) < 1e-5);
        // the hips (a carrier) halve their height ratio; the arm's ratio is its lengths'
        assert!(
            map.carrier[1]
                .and_then(|c| c.height)
                .is_some_and(|h| (h - 0.5).abs() < 1e-6)
        );
        assert!((map.ratio[2] - 0.5).abs() < 1e-6);
    }

    #[test]
    fn a_still_component_is_a_base_value() {
        assert!(keyed(&[1.0, 1.0, 1.0], 1e-4, 0x10).is_none());
        assert!(matches!(
            keyed(&[0.0, 0.5, 1.0], 1e-4, 0x10),
            Some(CurveEdit::Keyed { .. })
        ));
    }
}

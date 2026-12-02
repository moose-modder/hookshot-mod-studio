//! Animations fitted to a skeleton other than the one they were made for.
//!
//! **New proportions** ([`Proportions`]): a model whose scene moved the game's bones (a character made a child, say)
//! gets that skeleton (each moved bone's translation; rotations and scales stay the game's,
//! [`modstudio_formats::bfres_bones::with_moved`]), and every animation it plays is fitted to it. An animation sets
//! each bone's own translation, so left as it is it would put the bones back where the game has them.
//!
//! Rotations stay as they are: with the game's rest rotations kept, a bone turned as the game turns it points where
//! the moved skeleton has it point. Translations are fitted bone by bone, from the bone's rest translation in the
//! game (`tS`) to the moved one (`tT`):
//! - A bone of the body: `t' = tT + k (t - tS)`, `k` the ratio of its rest lengths (a bone under 1 mm long takes its
//!   parent's; the top, the ratio of the two skeletons' sizes). Most tracks hold a bone at its rest place, which
//!   this makes the moved place; one that moves (a face's, a held thing's) moves `k` times as far. Linear in each
//!   axis: a base value set and each curve changed in place ([`AnimWriter::transform_curve`]), so a file keeps its
//!   size and its keys.
//! - A bone that carries the model (the top of the skeleton and the bones on it: `Skl_Root`, the hips, on `Root` at
//!   the ground; `Ph_Pred_Ankle_*`): across the ground it keeps the game's travel and place (`t' = tT + (t - tS)`, so a
//!   run covers the game's distance and a cutscene puts the model where it puts the game's), and up from the ground
//!   it is scaled about the ground under the body, frame by frame: `g` the height of the body's lowest point over its
//!   lowest point at rest (in the carrier's parent's space: a cutscene's top bone places and turns the model), `y' =
//!   yT + g + h (y - yS - g)`, `h` its rest heights' ratio; so the whole body is scaled about that ground. Standing,
//!   the hips sit at the moved height; crouching or rolling, they drop `h` times as far; on a step in a cutscene, or
//!   in a jump the animation makes, the body stays as high off the ground as the game's. Where the body's lowest
//!   point stays at its rest height through the clip that is linear too; else the height gets a new curve (a key a
//!   frame).
//!
//! What it doesn't do: keep contacts with the world (hands on a ledge, feet on a stair) beyond the body's height,
//! or change the game's collision, camera or reach.

use std::collections::HashMap;
use std::path::Path;

use modstudio_formats::bfres::ExternalStrings;
use modstudio_formats::bfres_anim::{self, BoneAnim, SkeletalAnim, target};
use modstudio_formats::bfres_anim_write::{AnimWriter, BoneEdit, CurveEdit};
use modstudio_formats::romfs::Romfs;

use crate::anim::{Clip, SkelBone, load_skeleton, rest_world};
use crate::math::{self, Mat4};
use crate::{Context, Error, Result};

/// A bone shorter than this (metres) has no length of its own to scale by.
const SHORT: f32 = 1e-3;
/// A body whose lowest point stays within this of its rest height (metres) is on the ground.
const STILL: f32 = 1e-3;
/// The share of the model's height over which a carrier is the hips (the body hangs from it).
const HIPS_HEIGHT: f32 = 0.3;

/// How a carrier's translation is fitted: the axis of its parent's space that points up, and which way.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Carrier {
    up: usize,
    sign: f32,
    /// Its rest heights' ratio (moved over the game's); none for a carrier at the ground (the skeleton's `Root`),
    /// which keeps the game's offsets in every direction.
    height: Option<f32>,
}

/// The game's skeleton of a model and the moved one, for fitting its animations ([`Proportions::fit_file`]).
pub struct Proportions {
    game: Vec<SkelBone>,
    /// Per bone of the game's skeleton, its translation in the moved one.
    moved: Vec<[f32; 3]>,
    index: HashMap<String, usize>,
    /// Per bone: its rest lengths' ratio (or its parent's, or the heights').
    ratio: Vec<f32>,
    carrier: Vec<Option<Carrier>>,
    /// The body's bones (under a carrier at the hips' height): its lowest point is over the ground.
    body: Vec<usize>,
    /// Each bone's place in the model at rest, in the game.
    rest_game: Vec<Mat4>,
}

/// What [`Proportions::fit_file`] did to one file.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct FittedFile {
    pub bytes: Vec<u8>,
    /// Clips changed, of all.
    pub clips: usize,
    pub of: usize,
    /// Tracks changed in place, and tracks given a new height curve.
    pub tracks: usize,
    pub heights: usize,
}

fn length(v: [f32; 3]) -> f32 {
    (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt()
}

/// The skeleton's extent along `axis` at rest (1: its height).
fn extent(rest: &[Mat4], axis: usize) -> f32 {
    let v = rest.iter().map(|m| m[12 + axis]);
    let hi = v.clone().fold(f32::MIN, f32::max);
    let lo = v.fold(f32::MAX, f32::min);
    (hi - lo).max(0.0)
}

/// The skeleton's size: its largest extent at rest.
fn size(rest: &[Mat4]) -> f32 {
    (0..3).map(|a| extent(rest, a)).fold(0.0, f32::max)
}

impl Proportions {
    /// `game`: the model's skeleton in the game; `moved`: the same bones, by name, at their new places (the built
    /// model's; bones it adds are ignored).
    pub fn new(game: Vec<SkelBone>, moved: &[SkelBone]) -> Result<Self> {
        let by_name: HashMap<&str, &SkelBone> =
            moved.iter().map(|b| (b.name.as_str(), b)).collect();
        let moved_t: Vec<[f32; 3]> = game
            .iter()
            .map(|b| {
                by_name
                    .get(b.name.as_str())
                    .map_or(b.translation, |m| m.translation)
            })
            .collect();
        let rest_game = rest_world(&game);
        let moved_skeleton: Vec<SkelBone> = game
            .iter()
            .zip(&moved_t)
            .map(|(b, &t)| SkelBone {
                translation: t,
                ..b.clone()
            })
            .collect();
        let rest_moved = rest_world(&moved_skeleton);
        let (sg, sm) = (size(&rest_game), size(&rest_moved));
        if sg <= SHORT || sm <= SHORT {
            return Err(Error(
                "a skeleton without a size to fit animations to".into(),
            ));
        }
        let overall = sm / sg;
        let hg = extent(&rest_game, 1);
        // each bone's ratio: its own lengths', else its parent's (parents placed first, however the bones are ordered)
        let mut ratio: Vec<Option<f32>> = vec![None; game.len()];
        fn ratio_of(
            i: usize,
            game: &[SkelBone],
            moved: &[[f32; 3]],
            overall: f32,
            out: &mut [Option<f32>],
            depth: usize,
        ) -> f32 {
            if let Some(r) = out[i] {
                return r;
            }
            let (a, b) = (length(game[i].translation), length(moved[i]));
            let r = if a > SHORT && b > SHORT {
                b / a
            } else {
                match game[i].parent {
                    Some(p) if p != i && depth < 1024 => {
                        ratio_of(p, game, moved, overall, out, depth + 1)
                    }
                    _ => overall,
                }
            };
            out[i] = Some(r);
            r
        }
        for i in 0..game.len() {
            ratio_of(i, &game, &moved_t, overall, &mut ratio, 0);
        }
        let ratio: Vec<f32> = ratio.into_iter().map(|r| r.unwrap_or(overall)).collect();
        // the carriers: the top bones and the bones on them, where their parent's space has an axis up
        let depth = |i: usize| match game[i].parent {
            None => 0,
            Some(p) if game[p].parent.is_none() => 1,
            Some(_) => 2,
        };
        let carrier: Vec<Option<Carrier>> = (0..game.len())
            .map(|i| {
                if depth(i) > 1 {
                    return None;
                }
                let frame = game[i].parent.map_or(math::IDENTITY, |p| rest_game[p]);
                (0..3).find_map(|a| {
                    let mut axis = [0.0; 3];
                    axis[a] = 1.0;
                    let up = math::normalize3(math::transform_normal(&frame, axis))[1];
                    (up.abs() > 0.999).then(|| {
                        let sign = up.signum();
                        let (ys, yt) = (sign * game[i].translation[a], sign * moved_t[i][a]);
                        let height = (ys > 0.01 && yt > 0.0).then_some(yt / ys);
                        Carrier {
                            up: a,
                            sign,
                            height,
                        }
                    })
                })
            })
            .collect();
        // the body: the bones under a carrier at the hips' height (not carriers themselves)
        let lo = rest_game.iter().map(|m| m[13]).fold(f32::MAX, f32::min);
        let hips_of = |mut i: usize| -> bool {
            let mut steps = 0;
            while let Some(p) = game[i].parent {
                if carrier[p].is_some() {
                    return rest_game[p][13] - lo >= HIPS_HEIGHT * hg;
                }
                i = p;
                steps += 1;
                if steps > game.len() {
                    break;
                }
            }
            false
        };
        let body: Vec<usize> = (0..game.len())
            .filter(|&i| carrier[i].is_none() && hips_of(i))
            .collect();
        let index = game
            .iter()
            .enumerate()
            .map(|(i, b)| (b.name.clone(), i))
            .collect();
        Ok(Proportions {
            game,
            moved: moved_t,
            index,
            ratio,
            carrier,
            body,
            rest_game,
        })
    }

    /// The game's bones the moved skeleton moves (their own translations changed).
    pub fn moved_bones(&self) -> Vec<&str> {
        self.game
            .iter()
            .zip(&self.moved)
            .filter(|(b, t)| b.translation != **t)
            .map(|(b, _)| b.name.as_str())
            .collect()
    }

    /// A bone's ratio (its rest lengths', or its parent's, or the skeletons' sizes'), by name.
    pub fn ratio_of(&self, name: &str) -> Option<f32> {
        self.index.get(name).map(|&i| self.ratio[i])
    }

    fn changed(&self, i: usize) -> bool {
        self.game[i].translation != self.moved[i]
    }

    /// The height of the body's lowest point over its lowest point at rest, at each frame of `clip` (0 without a
    /// body), measured in the space of the bone `frame` (a carrier's parent: in a cutscene the skeleton's top bone
    /// carries the model to its place and turns it), along its axis `up` (`sign`: which way).
    fn ground(&self, clip: &Clip, frame: Option<usize>, up: usize, sign: f32) -> Vec<f32> {
        let local = |pose: &[Mat4], i: usize| -> f32 {
            let at = [pose[i][12], pose[i][13], pose[i][14]];
            let p = match frame {
                Some(f) => {
                    math::inverse_affine(&pose[f]).map_or(at, |inv| math::transform_point(&inv, at))
                }
                None => at,
            };
            sign * p[up]
        };
        let lowest = |pose: &[Mat4]| {
            self.body
                .iter()
                .map(|&i| local(pose, i))
                .fold(f32::MAX, f32::min)
        };
        if self.body.is_empty() {
            return vec![0.0; clip.frame_count.max(0) as usize + 1];
        }
        let rest = lowest(&self.rest_game);
        (0..=clip.frame_count.max(0))
            .map(|f| lowest(&clip.pose(f as f32)) - rest)
            .collect()
    }

    /// Fits one animation file (decompressed, `data`; `file` its name, for messages) to the moved skeleton: the
    /// file written again, or `None` if none of its tracks needs a change.
    pub fn fit_file(
        &self,
        data: &[u8],
        strings: &ExternalStrings,
        file: &str,
    ) -> Result<Option<FittedFile>> {
        let parsed =
            bfres_anim::parse(data, Some(strings)).map_err(|e| Error(format!("{file}: {e}")))?;
        let mut writer = AnimWriter::new(data).map_err(|e| Error(format!("{file}: {e}")))?;
        let mut out = FittedFile {
            of: parsed.anims.len(),
            ..FittedFile::default()
        };
        for anim in &parsed.anims {
            let (tracks, heights) = self
                .fit_anim(&mut writer, data, file, anim)
                .map_err(|e| Error(format!("{file}: {}: {e}", anim.name)))?;
            if tracks + heights > 0 {
                out.clips += 1;
                out.tracks += tracks;
                out.heights += heights;
            }
        }
        if out.clips == 0 {
            return Ok(None);
        }
        out.bytes = writer
            .finish(&parsed.anims)
            .map_err(|e| Error(format!("{file}: {e}")))?;
        Ok(Some(out))
    }

    /// One animation's tracks fitted: how many were changed in place, and how many got a new height curve.
    fn fit_anim(
        &self,
        w: &mut AnimWriter,
        data: &[u8],
        file: &str,
        anim: &SkeletalAnim,
    ) -> Result<(usize, usize)> {
        let (mut tracks, mut heights) = (0, 0);
        // the ground's height per frame, by the space it's measured in (a carrier's parent) and its axis
        let mut grounds: HashMap<(Option<usize>, usize), Vec<f32>> = HashMap::new();
        let mut sampled: Option<Clip> = None;
        for (bi, b) in anim.bones.iter().enumerate() {
            let Some(&i) = self.index.get(&b.name) else {
                continue;
            };
            let curves: Vec<_> = b
                .curves
                .iter()
                .filter(|c| (target::TRANSLATE_X..=target::TRANSLATE_Z).contains(&c.target))
                .collect();
            if b.base_translation.is_none() && curves.is_empty() {
                // it takes the skeleton's translation: the moved one
                continue;
            }
            let (ts, tt) = (self.game[i].translation, self.moved[i]);
            // a bone whose rest place didn't change needs fitting only where it moves from it and its ratio isn't
            // one (a bone without a length of its own, under a moved one)
            let off_rest = !curves.is_empty() || b.base_translation.is_some_and(|t| t != ts);
            if !self.changed(i) && !(off_rest && self.ratio[i] != 1.0 && self.carrier[i].is_none())
            {
                continue;
            }
            let axis_of = |c: u32| ((c - target::TRANSLATE_X) / 4) as usize;
            // per axis, the linear fit: mul and add (the carrier's up axis may need a curve instead)
            let mut fit = [(1.0f32, 0.0f32); 3];
            let mut height_curve: Option<Vec<f32>> = None;
            match self.carrier[i] {
                None => {
                    let k = self.ratio[i];
                    for a in 0..3 {
                        fit[a] = (k, tt[a] - k * ts[a]);
                    }
                }
                Some(Carrier { height: None, .. }) => {
                    for a in 0..3 {
                        fit[a] = (1.0, tt[a] - ts[a]);
                    }
                }
                Some(Carrier {
                    up,
                    sign,
                    height: Some(h),
                }) => {
                    for a in 0..3 {
                        fit[a] = (1.0, tt[a] - ts[a]);
                    }
                    let (ys, yt) = (sign * ts[up], sign * tt[up]);
                    let parent = self.game[i].parent;
                    let g = grounds.entry((parent, up)).or_insert_with(|| {
                        let clip = sampled
                            .get_or_insert_with(|| Clip::sample(file, anim, self.game.clone()));
                        self.ground(clip, parent, up, sign)
                    });
                    if g.iter().all(|v| v.abs() < STILL) {
                        // y' = yT + h (y - yS), in the axis's own sign
                        fit[up] = (h, sign * (yt - h * ys));
                    } else {
                        // the height at each frame: the game's, then fitted about the ground
                        let up_curve = b
                            .curves
                            .iter()
                            .find(|x| x.target == target::TRANSLATE_X + 4 * up as u32);
                        let base = b.base_translation.map_or(ts[up], |t| t[up]);
                        let values: Vec<f32> = g
                            .iter()
                            .enumerate()
                            .map(|(f, &g)| {
                                let y = sign * up_curve.map_or(base, |x| x.value_at(f as f32));
                                sign * (yt + g + h * (y - ys - g))
                            })
                            .collect();
                        height_curve = Some(values);
                    }
                }
            }
            for c in &curves {
                let a = axis_of(c.target);
                if height_curve.is_some() && self.carrier[i].is_some_and(|x| x.up == a) {
                    continue;
                }
                let (mul, add) = fit[a];
                w.transform_curve(data, c, mul, add)?;
            }
            let base = b.base_translation.unwrap_or(ts);
            let mut new_base = [0.0; 3];
            for a in 0..3 {
                new_base[a] = fit[a].0 * base[a] + fit[a].1;
            }
            match height_curve {
                None => {
                    if b.base_translation.is_some() {
                        w.set_base_translation(data, b, new_base)?;
                    }
                    tracks += 1;
                }
                Some(values) => {
                    let c = self.carrier[i].expect("a carrier");
                    new_base[c.up] = values[0];
                    let up_target = target::TRANSLATE_X + 4 * c.up as u32;
                    let edit = self.with_height(b, i, new_base, up_target, values);
                    w.edit_bone(data, anim, bi, &edit)?;
                    heights += 1;
                }
            }
        }
        Ok((tracks, heights))
    }

    /// Track `b` (skeleton bone `i`) kept as it is but for its base translation and a new curve for its height.
    fn with_height(
        &self,
        b: &BoneAnim,
        i: usize,
        base_translation: [f32; 3],
        up_target: u32,
        values: Vec<f32>,
    ) -> BoneEdit {
        let skel = &self.game[i];
        let mut curves: Vec<CurveEdit> = b
            .curves
            .iter()
            .enumerate()
            .filter(|(_, c)| c.target != up_target)
            .map(|(k, _)| CurveEdit::Keep(k))
            .collect();
        curves.push(CurveEdit::Scalar {
            target: up_target,
            values,
        });
        BoneEdit {
            base_scale: b.base_scale.unwrap_or(skel.scale),
            base_rotation: b.base_rotation.unwrap_or(if b.quaternion() {
                skel.rotation
            } else {
                [skel.euler[0], skel.euler[1], skel.euler[2], 1.0]
            }),
            base_translation,
            curves,
        }
    }
}

/// What [`fit_model_files`] did: a line per file written, warnings, and the files (romfs paths).
#[derive(Debug, Default, Clone)]
pub struct FitReport {
    pub lines: Vec<String>,
    pub warnings: Vec<String>,
    pub files: Vec<String>,
}

/// Fits every animation file `model` (the game's model, a romfs path) plays ([`crate::anim::anim_files`]: its
/// actors', its own, its cutscenes) to the skeleton of `built` (the built model: a path the romfs resolves), read
/// from the game's romfs, and writes the files that change under `mod_romfs`, compressed. Files are fitted side by
/// side.
pub fn fit_model_files(
    romfs: &Romfs,
    cache_dir: Option<&Path>,
    model: &str,
    built: &str,
    mod_romfs: &Path,
) -> Result<FitReport> {
    let mut decoder = romfs.decoder()?;
    let strings = crate::model::load_external_strings(romfs, &mut decoder)?;
    let game = load_skeleton(romfs, &mut decoder, &strings, model)?;
    let moved = load_skeleton(romfs, &mut decoder, &strings, built)?;
    let fit = Proportions::new(game, &moved)?;
    let mut report = FitReport::default();
    if fit.moved_bones().is_empty() {
        return Ok(report);
    }
    let sources = crate::anim::anim_files(romfs.root(), cache_dir, model);
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, 8);
    let chunk = sources.len().div_ceil(threads).max(1);
    type Done = Result<Vec<(String, Option<FittedFile>)>>;
    let done: Vec<Done> = std::thread::scope(|s| {
        let handles: Vec<_> = sources
            .chunks(chunk)
            .map(|part| {
                let (fit, strings) = (&fit, &strings);
                s.spawn(move || -> Done {
                    let mut decoder = romfs.decoder()?;
                    let mut out = Vec::new();
                    for src in part {
                        let data = romfs.read(&mut decoder, &src.file).context(&src.file)?;
                        let fitted = fit.fit_file(&data, strings, &src.file)?;
                        if let Some(f) = &fitted {
                            bfres_anim::parse(&f.bytes, Some(strings)).map_err(|e| {
                                Error(format!(
                                    "{}: the fitted file doesn't read back: {e}",
                                    src.file
                                ))
                            })?;
                            modstudio_formats::bfres_anim_write::check_relocations(&f.bytes)
                                .map_err(|e| {
                                    Error(format!("{}: the fitted file: {e}", src.file))
                                })?;
                            let path = mod_romfs.join(&src.file);
                            if let Some(dir) = path.parent() {
                                std::fs::create_dir_all(dir).context(dir.display())?;
                            }
                            std::fs::write(&path, modstudio_formats::zs::compress(&f.bytes))
                                .context(path.display())?;
                        }
                        out.push((
                            src.file.clone(),
                            fitted.map(|f| FittedFile {
                                bytes: Vec::new(),
                                ..f
                            }),
                        ));
                    }
                    Ok(out)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| {
                h.join()
                    .unwrap_or_else(|_| Err(Error("a fitting thread failed".into())))
            })
            .collect()
    });
    let links = crate::actor_links::links(romfs.root(), cache_dir).ok();
    let own = model.replace('\\', "/");
    let mut shared: std::collections::BTreeMap<String, Vec<String>> =
        std::collections::BTreeMap::new();
    for part in done {
        for (file, fitted) in part? {
            let Some(f) = fitted else { continue };
            report.lines.push(format!(
                "{}: {} of {} clips fitted ({} tracks{})",
                file.trim_start_matches("Model/"),
                f.clips,
                f.of,
                f.tracks + f.heights,
                if f.heights > 0 {
                    format!(", {} heights over the ground", f.heights)
                } else {
                    String::new()
                }
            ));
            if let Some(links) = &links {
                for m in links.models_playing(&file) {
                    if m != own {
                        shared.entry(m.to_owned()).or_default().push(file.clone());
                    }
                }
            }
            report.files.push(file);
        }
    }
    // another model playing the same files moves as this one now does, on its own skeleton
    for (m, files) in shared {
        report.warnings.push(format!(
            "{} plays {} of these animation files too ({}{}), so it moves with these proportions on its own skeleton",
            m.trim_start_matches("Model/").split('.').next().unwrap_or(&m),
            files.len(),
            files
                .iter()
                .take(3)
                .map(|f| f.trim_start_matches("Model/").trim_end_matches(".anim.bfres.zs"))
                .collect::<Vec<_>>()
                .join(", "),
            if files.len() > 3 { ", ..." } else { "" }
        ));
    }
    report.files.sort();
    Ok(report)
}

/// The model's cloth file fitted to the built model's moved bones ([`crate::cloth_fit::fit`]).
pub struct ClothFitted {
    /// The cloth file, in the romfs.
    pub source: String,
    pub fitted: crate::cloth_fit::Fitted,
}

/// Fits the cloth file the model's actors give `model` (the game's model) to the skeleton of `built` (the built
/// model, a path the romfs resolves): none if the model has no cloth file.
pub fn fit_model_cloth(
    romfs: &Romfs,
    cache_dir: Option<&Path>,
    model: &str,
    built: &str,
) -> Result<Option<ClothFitted>> {
    let Some(source) = crate::cloth::cloth_sources(romfs.root(), cache_dir, model)
        .into_iter()
        .next()
    else {
        return Ok(None);
    };
    let mut decoder = romfs.decoder()?;
    let strings = crate::model::load_external_strings(romfs, &mut decoder)?;
    let game = load_skeleton(romfs, &mut decoder, &strings, model)?;
    let built_skeleton = load_skeleton(romfs, &mut decoder, &strings, built)?;
    // the game's bones, at the built model's places (bones it adds aren't the cloth file's)
    let by_name: HashMap<&str, &SkelBone> = built_skeleton
        .iter()
        .map(|b| (b.name.as_str(), b))
        .collect();
    let moved: Vec<SkelBone> = game
        .iter()
        .map(|b| SkelBone {
            translation: by_name
                .get(b.name.as_str())
                .map_or(b.translation, |m| m.translation),
            ..b.clone()
        })
        .collect();
    let proportions = Proportions::new(game.clone(), &moved)?;
    let bytes = std::fs::read(romfs.root().join(&source)).context(&source)?;
    let fitted =
        crate::cloth_fit::fit(&bytes, &source, &game, &moved, &|n| proportions.ratio_of(n))?;
    Ok(Some(ClothFitted { source, fitted }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::Quat;

    fn bone(name: &str, parent: Option<usize>, t: [f32; 3]) -> SkelBone {
        let rotation: Quat = [0.0, 0.0, 0.0, 1.0];
        SkelBone {
            name: name.into(),
            parent,
            translation: t,
            rotation,
            euler: [0.0; 3],
            scale: [1.0; 3],
        }
    }

    /// Root at the ground, hips 0.9 up, a leg down to an ankle at 0.1, a toe, a spine up to a head at 1.6.
    fn body() -> Vec<SkelBone> {
        vec![
            bone("Root", None, [0.0; 3]),
            bone("Hips", Some(0), [0.0, 0.9, 0.0]),
            bone("Leg", Some(1), [0.1, -0.4, 0.0]),
            bone("Ankle", Some(2), [0.0, -0.4, 0.0]),
            bone("Toe", Some(3), [0.0, -0.05, 0.1]),
            bone("Spine", Some(1), [0.0, 0.0, 0.0]),
            bone("Head", Some(5), [0.0, 0.7, 0.0]),
        ]
    }

    fn scaled(s: f32) -> Vec<SkelBone> {
        body()
            .into_iter()
            .map(|b| SkelBone {
                translation: b.translation.map(|v| v * s),
                ..b
            })
            .collect()
    }

    #[test]
    fn ratios_carriers_and_body() {
        let p = Proportions::new(body(), &scaled(0.5)).unwrap();
        // (Root and Spine have no length to move)
        assert_eq!(p.moved_bones().len(), 5);
        assert!((p.ratio[2] - 0.5).abs() < 1e-6);
        // Spine has no length: its parent's
        assert!((p.ratio[5] - 0.5).abs() < 1e-6);
        assert_eq!(
            p.carrier[0],
            Some(Carrier {
                up: 1,
                sign: 1.0,
                height: None
            })
        );
        assert!(p.carrier[1].is_some_and(|c| c.up == 1 && (c.height.unwrap() - 0.5).abs() < 1e-6));
        assert!(p.carrier[2].is_none());
        let body: Vec<&str> = p.body.iter().map(|&i| p.game[i].name.as_str()).collect();
        assert_eq!(body, ["Leg", "Ankle", "Toe", "Spine", "Head"]);
    }

    #[test]
    fn a_file_fitted_in_place() {
        // the tiny animation: Root at rest, Arm (on Root) held at x = 1; Arm moved to 0.5
        let data = modstudio_formats::testing::tiny_anim();
        let game = vec![
            bone("Root", None, [0.0; 3]),
            bone("Arm", Some(0), [1.0, 0.0, 0.0]),
        ];
        let moved = vec![game[0].clone(), bone("Arm", Some(0), [0.5, 0.0, 0.0])];
        let p = Proportions::new(game.clone(), &moved).unwrap();
        let strings = ExternalStrings::default();
        let out = p.fit_file(&data, &strings, "tiny").unwrap().unwrap();
        assert_eq!((out.clips, out.of, out.tracks, out.heights), (1, 1, 1, 0));
        assert_eq!(out.bytes.len(), data.len());
        let back = bfres_anim::parse(&out.bytes, None).unwrap();
        assert_eq!(
            back.anims[0].bones[1].base_translation,
            Some([0.5, 0.0, 0.0])
        );
        assert_eq!(
            back.anims[0].bones[1].base_rotation,
            Some([0.0, 0.0, 0.5, 1.0])
        );
        // nothing moved: nothing to write
        let same = Proportions::new(game.clone(), &game).unwrap();
        assert!(same.fit_file(&data, &strings, "tiny").unwrap().is_none());
    }

    #[test]
    fn a_body_bone_and_a_carrier_fitted() {
        let p = Proportions::new(body(), &scaled(0.5)).unwrap();
        // a leg 0.4 down held: halved; moving 0.1 further: 0.05 further
        let k = p.ratio[3];
        let (ts, tt) = (p.game[3].translation, p.moved[3]);
        let fit = |t: f32, a: usize| k * t + (tt[a] - k * ts[a]);
        assert!((fit(-0.4, 1) + 0.2).abs() < 1e-6);
        assert!((fit(-0.5, 1) + 0.25).abs() < 1e-6);
        // the hips: up 0.1 from rest with the body on the ground: 0.45 + 0.05
        let h = p.carrier[1].unwrap().height.unwrap();
        let (ys, yt) = (p.game[1].translation[1], p.moved[1][1]);
        let y = |y: f32, g: f32| yt + g + h * (y - ys - g);
        assert!((y(1.0, 0.0) - 0.5).abs() < 1e-6);
        // on a step 2 m up (the body's lowest point up with it): it stays on it
        assert!((y(2.9, 2.0) - 2.45).abs() < 1e-6);
    }
}

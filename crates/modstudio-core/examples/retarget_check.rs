//! New proportions checked on the game's animations ([`modstudio_core::retarget::Proportions`]): a model's skeleton
//! made `--scale` times its size (default 0.7: every bone's translation scaled), every animation file it plays
//! fitted to it, and each fitted file checked:
//! - it reads back, every pointer its relocation table lists is inside it, and its size is the game's (more only
//!   where the hips were given a height curve);
//! - at frames through each clip, every bone sits, relative to the bone carrying it (the hips, the predicted
//!   ankles: the top bones and the bones on them), where the game's animation puts it, scaled: within 0.1 mm;
//! - each carrier's travel across the ground is the game's, from its new rest place.
//!
//!     cargo run --release -p modstudio-core --example retarget_check -- <romfs> <model>... [--scale s] [--max-files n]
//!
//! (<model>: a romfs path, or part of one: `Player_Adult` checks Model/Player_Adult.Player_Adult.bfres.zs.)

use std::time::Instant;

use modstudio_core::anim::{self, Clip, SkelBone};
use modstudio_core::model;
use modstudio_core::retarget::Proportions;
use modstudio_formats::bfres_anim;
use modstudio_formats::romfs::Romfs;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut scale = 0.7f32;
    let mut max_files = usize::MAX;
    let mut rest = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--scale" => scale = it.next().and_then(|v| v.parse().ok()).expect("--scale s"),
            "--max-files" => {
                max_files = it
                    .next()
                    .and_then(|v| v.parse().ok())
                    .expect("--max-files n")
            }
            _ => rest.push(a.clone()),
        }
    }
    let [root, models @ ..] = rest.as_slice() else {
        eprintln!("usage: retarget_check <romfs> <model>... [--scale s] [--max-files n]");
        std::process::exit(2);
    };
    let romfs = Romfs::open(root).expect("romfs");
    let mut d = romfs.decoder().unwrap();
    let strings = model::load_external_strings(&romfs, &mut d).unwrap();
    let mut bad = 0usize;
    for m in models {
        let path = if m.contains('/') {
            m.clone()
        } else {
            format!("Model/{m}.{m}.bfres.zs")
        };
        let t0 = Instant::now();
        let game = anim::load_skeleton(&romfs, &mut d, &strings, &path).expect("skeleton");
        let moved: Vec<SkelBone> = game
            .iter()
            .map(|b| SkelBone {
                translation: b.translation.map(|v| v * scale),
                ..b.clone()
            })
            .collect();
        let fit = Proportions::new(game.clone(), &moved).expect("proportions");
        // each bone's carrier: the nearest of itself and its ancestors at depth 0 or 1
        let depth = |i: usize| match game[i].parent {
            None => 0,
            Some(p) if game[p].parent.is_none() => 1,
            Some(_) => 2,
        };
        let carrier_of: Vec<usize> = (0..game.len())
            .map(|mut i| {
                let mut steps = 0;
                while depth(i) > 1 && steps <= game.len() {
                    i = game[i].parent.expect("a parent below depth 1");
                    steps += 1;
                }
                i
            })
            .collect();
        let sources = anim::anim_files(romfs.root(), None, &path);
        println!(
            "{path}: {} bones, {} animation files",
            game.len(),
            sources.len()
        );
        let (mut files, mut clips, mut grown, mut worst, mut worst_travel) =
            (0, 0, 0i64, 0f32, 0f32);
        let mut worst_at = String::new();
        let mut travel_at = String::new();
        for src in sources.iter().take(max_files) {
            let data = romfs.read(&mut d, &src.file).unwrap();
            let fitted = match fit.fit_file(&data, &strings, &src.file) {
                Ok(Some(f)) => f,
                Ok(None) => continue,
                Err(e) => {
                    println!("  {}: {e}", src.file);
                    bad += 1;
                    continue;
                }
            };
            files += 1;
            clips += fitted.clips;
            grown += fitted.bytes.len() as i64 - data.len() as i64;
            if fitted.heights == 0 && fitted.bytes.len() != data.len() {
                println!(
                    "  {}: size {} -> {} without height curves",
                    src.file,
                    data.len(),
                    fitted.bytes.len()
                );
                bad += 1;
            }
            if let Err(e) = modstudio_formats::bfres_anim_write::check_relocations(&fitted.bytes) {
                println!("  {}: relocations: {e}", src.file);
                bad += 1;
                continue;
            }
            let (before, after) = match (
                bfres_anim::parse(&data, Some(&strings)),
                bfres_anim::parse(&fitted.bytes, Some(&strings)),
            ) {
                (Ok(b), Ok(a)) => (b, a),
                (_, Err(e)) => {
                    println!("  {}: doesn't read back: {e}", src.file);
                    bad += 1;
                    continue;
                }
                (Err(e), _) => panic!("{}: {e}", src.file),
            };
            for (a, b) in before.anims.iter().zip(&after.anims) {
                let cg = Clip::sample(&src.file, a, game.clone());
                let ct = Clip::sample(&src.file, b, moved.clone());
                let n = a.frame_count.max(0);
                let frames = [0, n / 4, n / 2, 3 * n / 4, n];
                for &f in &frames {
                    let (pg, pt) = (cg.pose(f as f32), ct.pose(f as f32));
                    for i in 0..game.len() {
                        let c = carrier_of[i];
                        if c == i {
                            // a carrier: its travel across the ground kept from its new rest place
                            if depth(i) == 1 {
                                // in its parent's space, across the ground: the game's place moved as its rest place
                                let p = game[i].parent.expect("depth 1");
                                let local = |pose: &[modstudio_core::math::Mat4]| {
                                    let inv = modstudio_core::math::inverse_affine(&pose[p])
                                        .expect("invertible");
                                    modstudio_core::math::transform_point(
                                        &inv,
                                        [pose[i][12], pose[i][13], pose[i][14]],
                                    )
                                };
                                let (lg, lt) = (local(&pg), local(&pt));
                                for k in [0usize, 2] {
                                    let want =
                                        lg[k] - game[i].translation[k] + moved[i].translation[k];
                                    let e = (lt[k] - want).abs();
                                    if e > worst_travel {
                                        worst_travel = e;
                                        travel_at = format!(
                                            "{} {} frame {f} bone {}",
                                            src.file, a.name, game[i].name
                                        );
                                    }
                                }
                            }
                            continue;
                        }
                        let e = (0..3)
                            .map(|k| {
                                let rg = pg[i][12 + k] - pg[c][12 + k];
                                let rt = pt[i][12 + k] - pt[c][12 + k];
                                (rt - scale * rg).powi(2)
                            })
                            .sum::<f32>()
                            .sqrt();
                        if e > worst {
                            worst = e;
                            worst_at =
                                format!("{} {} frame {f} bone {}", src.file, a.name, game[i].name);
                        }
                    }
                }
            }
        }
        println!(
            "  {files} files fitted, {clips} clips; size {:+} bytes; worst place {:.4} mm ({worst_at}); worst travel {:.4} mm ({travel_at}); {:.1} s",
            grown,
            worst * 1000.0,
            worst_travel * 1000.0,
            t0.elapsed().as_secs_f32()
        );
        if worst > 1e-4 || worst_travel > 1e-4 {
            bad += 1;
        }
    }
    println!("{}", if bad == 0 { "ok" } else { "FAILED" });
    if bad > 0 {
        std::process::exit(1);
    }
}

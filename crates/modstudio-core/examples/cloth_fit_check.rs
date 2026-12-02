//! Cloth fitted to new proportions checked on the game's files ([`modstudio_core::cloth_fit`]): each model's skeleton
//! made `--scale` times its size (default 0.7), its cloth file fitted to it, and:
//! - every part's particles at rest are the game's, scaled (each part's fit is exact for a uniform scale);
//! - both files settle at rest (havok-cloth, with gravity; the fitted file's scaled too, for this check alone: a cloth
//!   scaled with its gravity settles scaled), and the bones the cloth moves are where the game's settle, scaled: the
//!   largest distance, against the model's size;
//! - what the fit leaves out (parts with an operator or constraint set it doesn't know).
//!
//!     cargo run --release -p modstudio-core --example cloth_fit_check -- <romfs> <model>... [--scale s]

use havok_formats::Tagfile;
use havok_formats::cloth;
use modstudio_core::anim::{self, SkelBone};
use modstudio_core::cloth::LiveCloth;
use modstudio_core::model;
use modstudio_core::retarget::Proportions;
use modstudio_formats::phive::Phive;
use modstudio_formats::romfs::Romfs;

/// Each part's name (as the fit's lines name it) and its particles' rest places.
fn positions(bytes: &[u8]) -> Vec<(String, Vec<[f32; 4]>)> {
    let p = Phive::parse(bytes).unwrap();
    let tag = Tagfile::read(p.tagfile, None).unwrap();
    let physics = cloth::read(&tag).unwrap();
    physics
        .cloths
        .iter()
        .flat_map(|d| {
            d.sim_cloths.iter().enumerate().map(move |(i, s)| {
                let name = if d.sim_cloths.len() > 1 {
                    format!("{} {i}", d.name)
                } else {
                    d.name.clone()
                };
                (
                    name,
                    s.poses
                        .first()
                        .map(|p| p.positions.clone())
                        .unwrap_or_default(),
                )
            })
        })
        .collect()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut scale = 0.7f32;
    let mut rest = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--scale" => scale = it.next().and_then(|v| v.parse().ok()).expect("--scale s"),
            _ => rest.push(a.clone()),
        }
    }
    let [root, models @ ..] = rest.as_slice() else {
        eprintln!("usage: cloth_fit_check <romfs> <model>... [--scale s]");
        std::process::exit(2);
    };
    let romfs = Romfs::open(root).expect("romfs");
    let mut d = romfs.decoder().unwrap();
    let strings = model::load_external_strings(&romfs, &mut d).unwrap();
    let mut bad = 0;
    // --all: every model with a cloth file (one model a file)
    let all: Vec<String> = if models.iter().any(|m| m == "--all") {
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        let mut names: Vec<String> = std::fs::read_dir(romfs.root().join("Model"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| {
                n.ends_with(".bfres.zs") && !n.contains(".anim.") && !n.contains("Skeleton")
            })
            .collect();
        names.sort();
        for n in names {
            let path = format!("Model/{n}");
            if let Some(c) = modstudio_core::cloth::cloth_file(romfs.root(), None, &path)
                && seen.insert(c)
            {
                out.push(path);
            }
        }
        out
    } else {
        models.to_vec()
    };
    let (mut files, mut parts, mut left) = (0, 0, 0);
    for m in &all {
        let path = if m.contains('/') {
            m.clone()
        } else {
            format!("Model/{m}.{m}.bfres.zs")
        };
        let Some(cloth_path) = modstudio_core::cloth::cloth_file(romfs.root(), None, &path) else {
            println!("{path}: no cloth file");
            continue;
        };
        let source = cloth_path
            .strip_prefix(romfs.root())
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let Ok(game) = anim::load_skeleton(&romfs, &mut d, &strings, &path) else {
            println!("{path}: no skeleton");
            continue;
        };
        let game: Vec<SkelBone> = game;
        let moved: Vec<SkelBone> = game
            .iter()
            .map(|b| SkelBone {
                translation: b.translation.map(|v| v * scale),
                ..b.clone()
            })
            .collect();
        let Ok(p) = Proportions::new(game.clone(), &moved) else {
            println!("{path}: no size to scale");
            continue;
        };
        let bytes = std::fs::read(&cloth_path)
            .map(|z| romfs.read(&mut d, &source).unwrap_or(z))
            .unwrap();
        let fitted = match modstudio_core::cloth_fit::fit(&bytes, &source, &game, &moved, &|n| {
            p.ratio_of(n)
        }) {
            Ok(f) => f,
            Err(e) => {
                println!("{source}: {e}");
                bad += 1;
                continue;
            }
        };
        files += 1;
        parts += fitted.lines.len();
        left += fitted.warnings.len();
        for w in &fitted.warnings {
            println!("  ! {w}");
        }
        let Some(out) = fitted.bytes else {
            println!("{source}: nothing fitted");
            bad += 1;
            continue;
        };
        // particles at rest
        let (a, b) = (positions(&bytes), positions(&out));
        let fitted_parts: std::collections::HashSet<&str> = fitted
            .lines
            .iter()
            .filter_map(|l| l.split(':').next())
            .collect();
        let mut worst_p = 0f32;
        for ((name, pa), (_, pb)) in a.iter().zip(&b) {
            if !fitted_parts.contains(name.as_str()) {
                continue;
            }
            for (x, y) in pa.iter().zip(pb) {
                let e = (0..3)
                    .map(|k| (y[k] - scale * x[k]).powi(2))
                    .sum::<f32>()
                    .sqrt();
                worst_p = worst_p.max(e);
            }
        }
        // settled, the fitted file's gravity scaled too (for the check alone: a cloth scaled with its gravity settles
        // scaled, exactly)
        let mut scene = modstudio_core::cloth_edit::scene_of(&out, &source).unwrap();
        for part in &mut scene.parts {
            for k in 0..3 {
                part.gravity[k] *= scale;
            }
        }
        let heavy = modstudio_core::cloth_edit::apply(&out, &scene)
            .unwrap()
            .bytes
            .unwrap_or(out.clone());
        let (Ok(g), Ok(f)) = (
            LiveCloth::new(&bytes, &source),
            LiveCloth::new(&heavy, &source),
        ) else {
            println!("{source}: doesn't simulate");
            bad += 1;
            continue;
        };
        let (pg, pf) = (g.places(), f.places());
        let mut worst_b = (0f32, String::new());
        for (i, bone) in g.bones.iter().enumerate() {
            let j = f.bones.iter().position(|b| b.name == bone.name).unwrap();
            let e = (0..3)
                .map(|k| (pf[j][12 + k] - scale * pg[i][12 + k]).powi(2))
                .sum::<f32>()
                .sqrt();
            if e > worst_b.0 {
                worst_b = (e, bone.name.clone());
            }
        }
        let size = scale * g.size;
        if std::env::var("CLOTH_FIT_DETAIL").is_ok() {
            let mut rows: Vec<(f32, f32, f32, String)> = g
                .bones
                .iter()
                .enumerate()
                .map(|(i, bone)| {
                    let j = f.bones.iter().position(|b| b.name == bone.name).unwrap();
                    let e = (0..3)
                        .map(|k| (pf[j][12 + k] - scale * pg[i][12 + k]).powi(2))
                        .sum::<f32>()
                        .sqrt();
                    let sag_g = (0..3)
                        .map(|k| (pg[i][12 + k] - bone.rest[12 + k]).powi(2))
                        .sum::<f32>()
                        .sqrt();
                    let sag_f = (0..3)
                        .map(|k| (pf[j][12 + k] - f.bones[j].rest[12 + k]).powi(2))
                        .sum::<f32>()
                        .sqrt();
                    (e, sag_g, sag_f, bone.name.clone())
                })
                .collect();
            rows.sort_by(|a, b| b.0.total_cmp(&a.0));
            for (e, sg, sf, n) in rows.iter().take(10) {
                println!(
                    "    {n:<28} off {:.1} mm; settled from rest: game {:.1} mm, fitted {:.1} mm",
                    e * 1000.0,
                    sg * 1000.0,
                    sf * 1000.0
                );
            }
        }
        println!(
            "{source}: {} parts fitted; particles at rest within {:.4} mm; settled bones within {:.2} mm ({:.2}% of {:.2} m, {})",
            fitted.lines.len(),
            worst_p * 1000.0,
            worst_b.0 * 1000.0,
            100.0 * worst_b.0 / size,
            size,
            worst_b.1
        );
        for l in fitted.lines.iter().take(3) {
            println!("    {l}");
        }
        // (the settled bones only where every part was fitted, and where the game's own cloth comes to rest near its
        // rest pose: one that falls far at rest, say from inside a collider, settles differently with any change)
        let restless = g
            .bones
            .iter()
            .enumerate()
            .map(|(i, b)| {
                (0..3)
                    .map(|k| (pg[i][12 + k] - b.rest[12 + k]).powi(2))
                    .sum::<f32>()
                    .sqrt()
            })
            .fold(0.0f32, f32::max)
            > 0.1 * g.size;
        if restless {
            println!(
                "    (its cloth moves more than a tenth of its size at rest: the settled bones aren't compared)"
            );
        }
        if worst_p > 1e-4 || (fitted.warnings.is_empty() && !restless && worst_b.0 > 0.02 * size) {
            bad += 1;
        }
    }
    println!("{files} files, {parts} parts fitted, {left} left as the game's");
    println!("{}", if bad == 0 { "ok" } else { "FAILED" });
}

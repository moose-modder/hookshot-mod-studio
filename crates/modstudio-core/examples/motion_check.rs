//! Another character's motion checked on the game's files ([`modstudio_core::retarget_motion::take_motion`]): the
//! target model's clips that the source model has under the same name taken from it, written into a scratch folder,
//! and each one checked against the source's: at frames through the clip, every bone both have turns from its rest
//! place in the model as the source's does (the largest difference, in degrees), and the files' sizes against the
//! game's.
//!
//!     cargo run --release -p modstudio-core --example motion_check -- <romfs> <source model> <target model> <out dir> [--other-lengths]

use std::collections::HashMap;
use std::time::Instant;

use modstudio_core::anim::{self, Clip};
use modstudio_core::curve_fit::angle_between;
use modstudio_core::math::{self, Quat};
use modstudio_core::model;
use modstudio_core::retarget_motion::take_motion;
use modstudio_formats::bfres_anim;
use modstudio_formats::romfs::Romfs;

fn path_of(m: &str) -> String {
    if m.contains('/') {
        m.to_owned()
    } else {
        format!("Model/{m}.{m}.bfres.zs")
    }
}

fn conj(q: Quat) -> Quat {
    [-q[0], -q[1], -q[2], q[3]]
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let other = args.iter().any(|a| a == "--other-lengths");
    let rest: Vec<&String> = args.iter().filter(|a| !a.starts_with("--")).collect();
    let [root, source, target, out] = rest.as_slice() else {
        eprintln!(
            "usage: motion_check <romfs> <source model> <target model> <out dir> [--other-lengths]"
        );
        std::process::exit(2);
    };
    let (source, target) = (path_of(source), path_of(target));
    let romfs = Romfs::open(root.as_str()).expect("romfs");
    let out = std::path::Path::new(out.as_str());
    let _ = std::fs::remove_dir_all(out);
    let t0 = Instant::now();
    let report =
        take_motion(&romfs, None, &source, &target, &target, out, other).expect("take_motion");
    println!(
        "{} clips taken, {} of another length left, {:.1} s",
        report.taken,
        report.other_length,
        t0.elapsed().as_secs_f32()
    );
    for n in &report.notes {
        println!("  note: {n}");
    }
    let mut d = romfs.decoder().unwrap();
    let strings = model::load_external_strings(&romfs, &mut d).unwrap();
    let ss = anim::load_skeleton(&romfs, &mut d, &strings, &source).unwrap();
    let ts = anim::load_skeleton(&romfs, &mut d, &strings, &target).unwrap();
    let rs = modstudio_core::retarget_motion::rest_turns(&ss);
    let rt = modstudio_core::retarget_motion::rest_turns(&ts);
    let sidx: HashMap<&str, usize> = ss
        .iter()
        .enumerate()
        .map(|(i, b)| (b.name.as_str(), i))
        .collect();
    let mut source_file: HashMap<String, String> = HashMap::new();
    for e in anim::list(&romfs, None, &source).unwrap() {
        if e.kind != "cutscene" {
            source_file.entry(e.name).or_insert(e.file);
        }
    }
    let mut cache: HashMap<String, Vec<u8>> = HashMap::new();
    let (mut worst, mut worst_at, mut grown, mut game_size) = (0f32, String::new(), 0i64, 0i64);
    let mut per_bone: HashMap<String, (f32, String)> = HashMap::new();
    for file in &report.files {
        let game = romfs.read(&mut d, file).unwrap();
        let written = d
            .decompress(&std::fs::read(out.join(file)).unwrap())
            .unwrap();
        grown += written.len() as i64 - game.len() as i64;
        game_size += game.len() as i64;
        let parsed = bfres_anim::parse(&written, Some(&strings)).unwrap();
        for a in &parsed.anims {
            let Some(sf) = source_file.get(&a.name) else {
                continue;
            };
            let bytes = cache
                .entry(sf.clone())
                .or_insert_with(|| romfs.read(&mut d, sf).unwrap());
            let sa = bfres_anim::find(bytes, Some(&strings), &a.name).unwrap();
            if sa.frame_count != a.frame_count {
                continue;
            }
            let cs = Clip::sample(sf, &sa, ss.clone());
            let ct = Clip::sample(file, a, ts.clone());
            let n = a.frame_count.max(0);
            for f in [0, n / 3, 2 * n / 3, n] {
                let (ps, pt) = (
                    modstudio_core::retarget_motion::clip_turns(&cs, f as usize),
                    modstudio_core::retarget_motion::clip_turns(&ct, f as usize),
                );
                for (t, b) in ts.iter().enumerate() {
                    let Some(&s) = sidx.get(b.name.as_str()) else {
                        continue;
                    };
                    let ds = math::quat_mul(ps[s], conj(rs[s]));
                    let dt = math::quat_mul(pt[t], conj(rt[t]));
                    let e = angle_between(ds, dt).to_degrees();
                    let w = per_bone
                        .entry(b.name.clone())
                        .or_insert((0f32, String::new()));
                    if e > w.0 {
                        *w = (e, format!("{} f{f}", a.name));
                    }
                    if e > worst {
                        worst = e;
                        worst_at = format!("{file} {} frame {f} bone {}", a.name, b.name);
                    }
                }
            }
        }
    }
    println!(
        "{} files written; worst turn from rest {:.3} degrees ({worst_at}); size {:+.1} MB on the game's {:.1} MB",
        report.files.len(),
        worst,
        grown as f64 / 1e6,
        game_size as f64 / 1e6
    );
    let mut bones: Vec<_> = per_bone.into_iter().collect();
    bones.sort_by(|a, b| b.1.0.total_cmp(&a.1.0));
    for (n, (e, at)) in bones.iter().take(12) {
        println!("  {n:<28} {e:.3} deg ({at})");
    }
    for l in report.lines.iter().take(8) {
        println!("  {l}");
    }
    println!("{}", if worst < 0.5 { "ok" } else { "FAILED" });
}

//! Clips a model lacks, added from another model, checked on the game's files
//! ([`modstudio_core::retarget_motion::add_missing`]): the clips the source model has and the target's files don't
//! (those a filter asks for), added into a scratch folder, and each one checked: its file reads back, every pointer its
//! relocation table lists is inside it, the animations' dictionary finds it by name, and at frames through it every bone
//! both models have turns from its rest place as the source's does (the largest difference, in degrees).
//!
//!     cargo run --release -p modstudio-core --example add_check -- <romfs> <source model> <target model> <out dir> [filter]

use std::collections::HashMap;
use std::time::Instant;

use modstudio_core::anim::{self, Clip};
use modstudio_core::curve_fit::angle_between;
use modstudio_core::math::{self, Quat};
use modstudio_core::model;
use modstudio_core::retarget_motion::{add_missing, clip_turns, rest_turns};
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
    let [root, source, target, out, rest @ ..] = args.as_slice() else {
        eprintln!("usage: add_check <romfs> <source model> <target model> <out dir> [filter]");
        std::process::exit(2);
    };
    let filter = rest.first().map(String::as_str).unwrap_or("");
    let (source, target) = (path_of(source), path_of(target));
    let romfs = Romfs::open(root.as_str()).expect("romfs");
    let out = std::path::Path::new(out.as_str());
    let _ = std::fs::remove_dir_all(out);
    let t0 = Instant::now();
    let report =
        add_missing(&romfs, None, &source, &target, &target, out, filter).expect("add_missing");
    println!(
        "{} clips added in {:.1} s",
        report.added,
        t0.elapsed().as_secs_f32()
    );
    for l in &report.lines {
        println!("  {l}");
    }
    let mut d = romfs.decoder().unwrap();
    let strings = model::load_external_strings(&romfs, &mut d).unwrap();
    let ss = anim::load_skeleton(&romfs, &mut d, &strings, &source).unwrap();
    let ts = anim::load_skeleton(&romfs, &mut d, &strings, &target).unwrap();
    let (rs, rt) = (rest_turns(&ss), rest_turns(&ts));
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
    let (mut worst, mut worst_at, mut grown, mut bad) = (0f32, String::new(), 0i64, 0usize);
    for file in &report.files {
        let game = romfs.read(&mut d, file).unwrap();
        let written = d
            .decompress(&std::fs::read(out.join(file)).unwrap())
            .unwrap();
        grown += written.len() as i64 - game.len() as i64;
        if let Err(e) = modstudio_formats::bfres_anim_write::check_relocations(&written) {
            println!("  {file}: {e}");
            bad += 1;
        }
        let before = bfres_anim::parse(&game, Some(&strings)).unwrap();
        let parsed = bfres_anim::parse(&written, Some(&strings)).unwrap();
        let names: Vec<&str> = parsed.anims.iter().map(|a| a.name.as_str()).collect();
        // the dictionary finds every animation where it is
        let w = written.as_slice();
        let u = |at: usize, n: usize| -> u64 {
            let mut v = 0u64;
            for k in 0..n {
                v |= u64::from(w[at + k]) << (8 * k);
            }
            v
        };
        let dict = u(0x60, 8) as usize;
        let count = u(dict + 4, 4) as usize;
        let nodes: Vec<modstudio_formats::res_dict::DictNode> = (0..=count)
            .map(|i| modstudio_formats::res_dict::DictNode {
                reference: u(dict + 8 + i * 16, 4) as u32,
                left: u(dict + 8 + i * 16 + 4, 2) as u16,
                right: u(dict + 8 + i * 16 + 6, 2) as u16,
            })
            .collect();
        for (i, n) in names.iter().enumerate() {
            if modstudio_formats::res_dict::find(&nodes, &names, n) != Some(i) {
                println!("  {file}: the dictionary doesn't find {n}");
                bad += 1;
            }
        }
        // the game's animations are still there, and the added ones move as the source's
        for a in &before.anims {
            if !names.contains(&a.name.as_str()) {
                println!("  {file}: {} lost", a.name);
                bad += 1;
            }
        }
        for a in parsed.anims.iter().skip(before.anims.len()) {
            let sf = &source_file[&a.name];
            let bytes = cache
                .entry(sf.clone())
                .or_insert_with(|| romfs.read(&mut d, sf).unwrap());
            let sa = bfres_anim::find(bytes, Some(&strings), &a.name).unwrap();
            let cs = Clip::sample(sf, &sa, ss.clone());
            let ct = Clip::sample(file, a, ts.clone());
            let n = a.frame_count.max(0);
            for f in [0, n / 3, 2 * n / 3, n] {
                let (ps, pt) = (clip_turns(&cs, f as usize), clip_turns(&ct, f as usize));
                for (t, b) in ts.iter().enumerate() {
                    let Some(&s) = sidx.get(b.name.as_str()) else {
                        continue;
                    };
                    let e = angle_between(
                        math::quat_mul(ps[s], conj(rs[s])),
                        math::quat_mul(pt[t], conj(rt[t])),
                    )
                    .to_degrees();
                    if e > worst {
                        worst = e;
                        worst_at = format!("{file} {} frame {f} bone {}", a.name, b.name);
                    }
                }
            }
        }
    }
    println!(
        "{} files; worst turn from rest {:.3} degrees ({worst_at}); size {:+.1} MB",
        report.files.len(),
        worst,
        grown as f64 / 1e6
    );
    println!(
        "{}",
        if bad == 0 && worst < 0.5 {
            "ok"
        } else {
            "FAILED"
        }
    );
}

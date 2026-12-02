//! Whether the game's animation files share data between curves or tracks: key blocks (where a Hermite curve's
//! slope scale and offset are) used by more than one curve, base value blocks used by more than one track, and
//! curve headers. An in-place patch of shared data would change every user of it.
//!
//!     cargo run --release -p modstudio-core --example anim_sharing -- <romfs> [filter]

use std::collections::HashMap;

use modstudio_core::model;
use modstudio_formats::bfres_anim;
use modstudio_formats::romfs::Romfs;

fn u64_at(d: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(d[at..at + 8].try_into().unwrap())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [root, rest @ ..] = args.as_slice() else {
        eprintln!("usage: anim_sharing <romfs> [filter]");
        std::process::exit(2);
    };
    let filter = rest.first().map(String::as_str).unwrap_or("");
    let romfs = Romfs::open(root).expect("romfs");
    let mut d = romfs.decoder().unwrap();
    let strings = model::load_external_strings(&romfs, &mut d).unwrap();
    let mut files: Vec<String> = std::fs::read_dir(romfs.root().join("Model"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".anim.bfres.zs") && n.contains(filter))
        .collect();
    files.sort();
    let (mut curves, mut shared_keys, mut tracks, mut shared_base, mut t_curves, mut t_shared) =
        (0, 0, 0, 0, 0, 0);
    let mut kinds: HashMap<(bool, u16), usize> = HashMap::new();
    let mut files_shared = 0;
    for f in &files {
        let path = format!("Model/{f}");
        let data = romfs.read(&mut d, &path).unwrap();
        let Ok(parsed) = bfres_anim::parse(&data, Some(&strings)) else {
            continue;
        };
        let mut keys: HashMap<usize, usize> = HashMap::new();
        let mut bases: HashMap<usize, usize> = HashMap::new();
        for a in &parsed.anims {
            for b in &a.bones {
                let base = u64_at(&data, b.at + 0x10) as usize;
                if base != 0 {
                    *bases.entry(base).or_default() += 1;
                }
                for c in &b.curves {
                    let k = u64_at(&data, c.at + 8) as usize;
                    *keys.entry(k).or_default() += 1;
                }
            }
        }
        let mut any = false;
        for a in &parsed.anims {
            for b in &a.bones {
                tracks += 1;
                let base = u64_at(&data, b.at + 0x10) as usize;
                if base != 0 && bases[&base] > 1 {
                    shared_base += 1;
                    any = true;
                }
                for c in &b.curves {
                    curves += 1;
                    let k = u64_at(&data, c.at + 8) as usize;
                    let tr = (0x10..=0x18).contains(&c.target);
                    if tr {
                        t_curves += 1;
                    }
                    *kinds.entry((c.value_keys(), c.flags & 0x0C)).or_default() += 1;
                    if keys[&k] > 1 {
                        shared_keys += 1;
                        any = true;
                        if tr {
                            t_shared += 1;
                        }
                    }
                }
            }
        }
        if any {
            files_shared += 1;
        }
    }
    println!(
        "{} files ({files_shared} with sharing): {tracks} tracks, {shared_base} with a shared base block; {curves} curves, {shared_keys} with a shared key block; translation curves {t_curves}, {t_shared} shared",
        files.len()
    );
    let mut k: Vec<_> = kinds.into_iter().collect();
    k.sort();
    println!("curves by (value keys, key type bits): {k:?}");
}

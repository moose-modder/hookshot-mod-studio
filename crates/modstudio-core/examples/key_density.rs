//! How densely the game keys its animation curves (keys against frames), per file, and how many tracks move a
//! bone's translation (for estimating a retargeted file's size).
//!
//!     cargo run --release -p modstudio-core --example key_density -- <romfs> <anim file>...

use modstudio_core::model;
use modstudio_formats::bfres_anim;
use modstudio_formats::romfs::Romfs;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [root, files @ ..] = args.as_slice() else {
        eprintln!("usage: key_density <romfs> <anim file>...");
        std::process::exit(2);
    };
    let romfs = Romfs::open(root).expect("romfs");
    let mut d = romfs.decoder().unwrap();
    let strings = model::load_external_strings(&romfs, &mut d).unwrap();
    for file in files {
        let data = romfs.read(&mut d, file).unwrap();
        let f = bfres_anim::parse(&data, Some(&strings)).unwrap();
        let (
            mut curves,
            mut keys,
            mut slots,
            mut tracks,
            mut moving_t,
            mut quat,
            mut rot_curves,
            mut frames,
        ) = (
            0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize,
        );
        for a in &f.anims {
            frames += a.frame_count.max(0) as usize + 1;
            for b in &a.bones {
                tracks += 1;
                if b.quaternion() {
                    quat += 1;
                }
                if b.curves.iter().any(|c| (0x10..=0x18).contains(&c.target)) {
                    moving_t += 1;
                }
                for c in &b.curves {
                    curves += 1;
                    if (0x20..=0x2C).contains(&c.target) {
                        rot_curves += 1;
                    }
                    keys += c.frames.len();
                    slots += a.frame_count.max(0) as usize + 1;
                }
            }
        }
        println!(
            "{file}: {} bytes, {} anims, {frames} frames, {tracks} tracks ({quat} quaternion, {moving_t} with moving translation), {curves} curves ({rot_curves} rotation), {keys} keys over {slots} curve-frames ({:.1}%)",
            data.len(),
            f.anims.len(),
            100.0 * keys as f64 / slots.max(1) as f64
        );
    }
}

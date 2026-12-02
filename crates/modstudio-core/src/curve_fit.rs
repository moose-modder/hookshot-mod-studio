//! Animation curves with fewer keys than one a frame: values sampled at every frame, keyed where they have to be for
//! the curve the game blends between keys (Hermite for a value, the short way round for a quaternion) to stay
//! within a tolerance of every sample. The game's own curves key 17 to 45% of their frames
//! (`examples/key_density.rs`); a curve written with a key at every frame would make a file several times larger.
//!
//! The fit splits a span between two keys at its worst frame until no frame is further than the tolerance: each key's
//! slope is the samples' (the difference across the key), so a straight or gently curving stretch needs none in
//! between.

use modstudio_formats::bfres_anim_write::frame_slopes;

use crate::math::Quat;

/// A curve's keys: their frames, values and slopes (per frame).
#[derive(Debug, Clone, PartialEq)]
pub struct Keys {
    pub frames: Vec<u16>,
    pub values: Vec<f32>,
    pub slopes: Vec<f32>,
}

/// The Hermite curve between keys `a` and `b` (frames) at frame `f`, the samples' values and slopes at the keys.
fn hermite(values: &[f32], slopes: &[f32], a: usize, b: usize, f: usize) -> f32 {
    let dt = (b - a) as f32;
    let t = (f - a) as f32 / dt;
    let (p0, p1) = (values[a], values[b]);
    let (m0, m1) = (slopes[a] * dt, slopes[b] * dt);
    let c = 3.0 * (p1 - p0) - 2.0 * m0 - m1;
    let d = 2.0 * (p0 - p1) + m0 + m1;
    p0 + t * (m0 + t * (c + t * d))
}

/// Keys for `values` (one a frame, from frame 0) so that the curve through them is within `tolerance` of every value:
/// the first and last frames, and as many between as the fit needs.
pub fn fit_values(values: &[f32], tolerance: f32) -> Keys {
    let n = values.len();
    let slopes = frame_slopes(values);
    let mut keyed = vec![false; n];
    if n > 0 {
        keyed[0] = true;
        keyed[n - 1] = true;
    }
    let mut spans = vec![(0usize, n.saturating_sub(1))];
    while let Some((a, b)) = spans.pop() {
        if b <= a + 1 {
            continue;
        }
        let (mut worst, mut at) = (0f32, 0usize);
        for f in a + 1..b {
            let e = (hermite(values, &slopes, a, b, f) - values[f]).abs();
            if e > worst {
                worst = e;
                at = f;
            }
        }
        if worst > tolerance {
            keyed[at] = true;
            spans.push((a, at));
            spans.push((at, b));
        }
    }
    let frames: Vec<usize> = (0..n).filter(|&f| keyed[f]).collect();
    Keys {
        frames: frames.iter().map(|&f| f as u16).collect(),
        values: frames.iter().map(|&f| values[f]).collect(),
        slopes: frames.iter().map(|&f| slopes[f]).collect(),
    }
}

/// Keys for a rotation as Euler angles (`angles`, one triple a frame, from frame 0), the three curves keyed at the
/// same frames so that the rotation they make together stays within `tolerance` radians of every frame's: angles near a
/// quarter turn about y (gimbal lock) can swing far apart while the rotation barely moves, so each curve alone being
/// close isn't enough. Per angle, its keys.
pub fn fit_euler(angles: &[[f32; 3]], tolerance: f32) -> [Keys; 3] {
    let n = angles.len();
    let axis: [Vec<f32>; 3] = std::array::from_fn(|k| angles.iter().map(|a| a[k]).collect());
    let slopes: [Vec<f32>; 3] = std::array::from_fn(|k| frame_slopes(&axis[k]));
    let truth: Vec<Quat> = angles
        .iter()
        .map(|a| crate::math::quat_from_euler_xyz(*a))
        .collect();
    let mut keyed = vec![false; n];
    if n > 0 {
        keyed[0] = true;
        keyed[n - 1] = true;
    }
    let mut spans = vec![(0usize, n.saturating_sub(1))];
    while let Some((a, b)) = spans.pop() {
        if b <= a + 1 {
            continue;
        }
        let (mut worst, mut at) = (0f32, 0usize);
        for (f, want) in truth.iter().enumerate().take(b).skip(a + 1) {
            let e: [f32; 3] = std::array::from_fn(|k| hermite(&axis[k], &slopes[k], a, b, f));
            let err = angle_between(crate::math::quat_from_euler_xyz(e), *want);
            if err > worst {
                worst = err;
                at = f;
            }
        }
        if worst > tolerance {
            keyed[at] = true;
            spans.push((a, at));
            spans.push((at, b));
        }
    }
    let frames: Vec<usize> = (0..n).filter(|&f| keyed[f]).collect();
    std::array::from_fn(|k| Keys {
        frames: frames.iter().map(|&f| f as u16).collect(),
        values: frames.iter().map(|&f| axis[k][f]).collect(),
        slopes: frames.iter().map(|&f| slopes[k][f]).collect(),
    })
}

fn dot(a: Quat, b: Quat) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3]
}

/// The rotation `t` of the way from `a` to `b`, the short way (as the game blends a quaternion curve's keys).
pub fn slerp(a: Quat, b: Quat, t: f32) -> Quat {
    let mut b = b;
    let mut d = dot(a, b);
    if d < 0.0 {
        b = [-b[0], -b[1], -b[2], -b[3]];
        d = -d;
    }
    let (wa, wb) = if d > 0.9995 {
        (1.0 - t, t)
    } else {
        let theta = d.min(1.0).acos();
        let s = theta.sin();
        (((1.0 - t) * theta).sin() / s, (t * theta).sin() / s)
    };
    let q = [
        wa * a[0] + wb * b[0],
        wa * a[1] + wb * b[1],
        wa * a[2] + wb * b[2],
        wa * a[3] + wb * b[3],
    ];
    let l = dot(q, q).sqrt();
    if l > 0.0 { q.map(|v| v / l) } else { q }
}

/// The angle between two rotations, in radians.
pub fn angle_between(a: Quat, b: Quat) -> f32 {
    2.0 * dot(a, b).abs().min(1.0).acos()
}

/// Keys for `values` (unit quaternions, one a frame, from frame 0, each in the same hemisphere as the one before) so
/// that blending between them stays within `tolerance` radians of every frame's rotation: their frames and rotations.
pub fn fit_quaternions(values: &[Quat], tolerance: f32) -> (Vec<u16>, Vec<Quat>) {
    let n = values.len();
    let mut keyed = vec![false; n];
    if n > 0 {
        keyed[0] = true;
        keyed[n - 1] = true;
    }
    let mut spans = vec![(0usize, n.saturating_sub(1))];
    while let Some((a, b)) = spans.pop() {
        if b <= a + 1 {
            continue;
        }
        let (mut worst, mut at) = (0f32, 0usize);
        for f in a + 1..b {
            let t = (f - a) as f32 / (b - a) as f32;
            let e = angle_between(slerp(values[a], values[b], t), values[f]);
            if e > worst {
                worst = e;
                at = f;
            }
        }
        if worst > tolerance {
            keyed[at] = true;
            spans.push((a, at));
            spans.push((at, b));
        }
    }
    let frames: Vec<usize> = (0..n).filter(|&f| keyed[f]).collect();
    (
        frames.iter().map(|&f| f as u16).collect(),
        frames.iter().map(|&f| values[f]).collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math;

    /// The fitted curve at frame `f` (as the game blends its keys).
    fn eval(k: &Keys, f: usize) -> f32 {
        let i = k.frames.iter().rposition(|&x| usize::from(x) <= f).unwrap();
        if i + 1 == k.frames.len() {
            return k.values[i];
        }
        let (a, b) = (usize::from(k.frames[i]), usize::from(k.frames[i + 1]));
        let dt = (b - a) as f32;
        let t = (f - a) as f32 / dt;
        let (p0, p1, m0, m1) = (
            k.values[i],
            k.values[i + 1],
            k.slopes[i] * dt,
            k.slopes[i + 1] * dt,
        );
        let c = 3.0 * (p1 - p0) - 2.0 * m0 - m1;
        let d = 2.0 * (p0 - p1) + m0 + m1;
        p0 + t * (m0 + t * (c + t * d))
    }

    #[test]
    fn a_smooth_curve_takes_few_keys_and_stays_within_tolerance() {
        let values: Vec<f32> = (0..121).map(|f| (f as f32 * 0.05).sin()).collect();
        let k = fit_values(&values, 1e-3);
        assert!(k.frames.len() < 30, "{} keys", k.frames.len());
        assert_eq!(k.frames[0], 0);
        assert_eq!(*k.frames.last().unwrap(), 120);
        for (f, &v) in values.iter().enumerate() {
            assert!((eval(&k, f) - v).abs() <= 1e-3, "frame {f}");
        }
        // a straight line: its two ends
        let line: Vec<f32> = (0..50).map(|f| 0.1 * f as f32).collect();
        assert_eq!(fit_values(&line, 1e-4).frames, [0, 49]);
        // one frame
        assert_eq!(fit_values(&[2.0], 1e-4).frames, [0]);
    }

    #[test]
    fn a_turn_takes_keys_where_it_bends() {
        // half a turn about y, then back about x: blends between keys stay within the tolerance
        let q: Vec<Quat> = (0..61)
            .map(|f| {
                let t = f as f32 / 60.0;
                if t < 0.5 {
                    math::quat_from_euler_xyz([0.0, t * 3.0, 0.0])
                } else {
                    math::quat_mul(
                        math::quat_from_euler_xyz([0.0, 1.5, 0.0]),
                        math::quat_from_euler_xyz([(t - 0.5) * 2.0, 0.0, 0.0]),
                    )
                }
            })
            .collect();
        let (frames, keys) = fit_quaternions(&q, 0.001);
        assert!(frames.len() >= 3 && frames.len() < 20, "{frames:?}");
        for (f, want) in q.iter().enumerate() {
            let i = frames.iter().rposition(|&x| usize::from(x) <= f).unwrap();
            let r = if i + 1 == frames.len() {
                keys[i]
            } else {
                let (a, b) = (usize::from(frames[i]), usize::from(frames[i + 1]));
                slerp(keys[i], keys[i + 1], (f - a) as f32 / (b - a) as f32)
            };
            assert!(angle_between(r, *want) <= 0.0011, "frame {f}");
        }
    }
}

//! Per-scene picture transform into the fixed output frame: crop -> rotate -> mirror -> fit,
//! bilinear sampling. Plus the crossfade blend and the idle slate.

use crate::decoder::Frame;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Fit {
    /// Whole picture visible, black bars.
    #[default]
    Letterbox,
    /// Fill the frame, trimming overflow.
    Fill,
    /// Fill the frame, ignoring aspect ratio.
    Stretch,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Transform {
    pub mirror: bool,
    /// Clockwise degrees: 0, 90, 180 or 270.
    pub rotate: u16,
    /// Fraction trimmed from left, top, right, bottom (each 0..=0.45).
    pub crop: [f32; 4],
    pub fit: Fit,
}

pub fn slate(w: u32, h: u32) -> Vec<u8> {
    [20, 20, 24, 255].repeat((w * h) as usize)
}

/// One source sample position along an axis: two neighbours and the weight (0..=256) of the second.
#[derive(Clone, Copy)]
struct Tap {
    i0: usize,
    i1: usize,
    w: u32,
}

/// `c` in 0..1 across the crop window [start, start+len) of an axis with `n` pixels.
fn tap(c: f64, start: f64, len: f64, n: usize) -> Tap {
    let lo = start.floor().max(0.0);
    let hi = ((start + len).ceil() - 1.0).clamp(lo, n as f64 - 1.0);
    let s = (start + c * len - 0.5).clamp(lo, hi);
    let i0 = s.floor() as usize;
    Tap { i0, i1: (i0 + 1).min(hi as usize), w: ((s - i0 as f64) * 256.0) as u32 }
}

/// Output-axis coordinate -> 0..1 across the placed picture, or None outside it.
fn unit(i: u32, offset: f64, extent: f64) -> Option<f64> {
    let u = (i as f64 + 0.5 - offset) / extent;
    (0.0..1.0).contains(&u).then_some(u)
}

pub fn compose(src: &Frame, t: &Transform, out: &mut [u8], ow: u32, oh: u32) {
    out.chunks_exact_mut(4).for_each(|p| p.copy_from_slice(&[0, 0, 0, 255]));
    let (sw, sh) = (src.width as usize, src.height as usize);
    if sw == 0 || sh == 0 || src.rgba.len() < sw * sh * 4 {
        return;
    }
    let c = t.crop.map(|v| v.clamp(0.0, 0.45) as f64);
    let (x0, y0) = (c[0] * sw as f64, c[1] * sh as f64);
    let (cw, ch) = (sw as f64 * (1.0 - c[0] - c[2]), sh as f64 * (1.0 - c[1] - c[3]));
    let rot = (t.rotate / 90 % 4) as u8;
    let swapped = rot % 2 == 1;
    let (rw, rh) = if swapped { (ch, cw) } else { (cw, ch) };

    let (ow_f, oh_f) = (ow as f64, oh as f64);
    let (dw, dh) = match t.fit {
        Fit::Stretch => (ow_f, oh_f),
        Fit::Letterbox => {
            let s = (ow_f / rw).min(oh_f / rh);
            (rw * s, rh * s)
        }
        Fit::Fill => {
            let s = (ow_f / rw).max(oh_f / rh);
            (rw * s, rh * s)
        }
    };
    let (ox, oy) = ((ow_f - dw) / 2.0, (oh_f - dh) / 2.0);

    // u across output columns, v down output rows (in picture space, after mirroring).
    let us: Vec<Option<f64>> = (0..ow).map(|x| unit(x, ox, dw).map(|u| if t.mirror { 1.0 - u } else { u })).collect();
    let vs: Vec<Option<f64>> = (0..oh).map(|y| unit(y, oy, dh)).collect();
    // Undo the clockwise rotation: which crop axis each output axis walks, and in which direction.
    let (col_c, row_c): (fn(f64) -> f64, fn(f64) -> f64) = match rot {
        0 => (|u| u, |v| v),         // cu = u,     cv = v
        1 => (|u| 1.0 - u, |v| v),   // cu = v,     cv = 1 - u
        2 => (|u| 1.0 - u, |v| 1.0 - v),
        _ => (|u| u, |v| 1.0 - v),   // cu = 1 - v, cv = u
    };
    // Column taps sample the source x axis unless rotated by 90/270, then the y axis.
    let col_taps: Vec<Option<Tap>> = us
        .iter()
        .map(|u| u.map(|u| if swapped { tap(col_c(u), y0, ch, sh) } else { tap(col_c(u), x0, cw, sw) }))
        .collect();
    let row_taps: Vec<Option<Tap>> = vs
        .iter()
        .map(|v| v.map(|v| if swapped { tap(row_c(v), x0, cw, sw) } else { tap(row_c(v), y0, ch, sh) }))
        .collect();

    let px = |x: usize, y: usize| &src.rgba[(y * sw + x) * 4..(y * sw + x) * 4 + 3];
    let rows = |out: &mut [u8], first: usize| {
        for (dy, row) in out.chunks_exact_mut(ow as usize * 4).enumerate() {
            let Some(rt) = &row_taps[first + dy] else { continue };
            for (x, ct) in col_taps.iter().enumerate() {
                let Some(ct) = ct else { continue };
                let (tx, ty) = if swapped { (rt, ct) } else { (ct, rt) };
                let (a, b, cc, d) = (px(tx.i0, ty.i0), px(tx.i1, ty.i0), px(tx.i0, ty.i1), px(tx.i1, ty.i1));
                let dst = &mut row[x * 4..x * 4 + 3];
                for k in 0..3 {
                    let top = a[k] as u32 * (256 - tx.w) + b[k] as u32 * tx.w;
                    let bottom = cc[k] as u32 * (256 - tx.w) + d[k] as u32 * tx.w;
                    dst[k] = ((top * (256 - ty.w) + bottom * ty.w) >> 16) as u8;
                }
            }
        }
    };
    // Bands of rows on all cores: 1080p is ~15 ms single-threaded, over a 60 FPS budget.
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(8);
    let band = (oh as usize).div_ceil(threads).max(1);
    std::thread::scope(|s| {
        for (i, chunk) in out.chunks_mut(band * ow as usize * 4).enumerate() {
            let rows = &rows;
            s.spawn(move || rows(chunk, i * band));
        }
    });
}

/// out = from * (1 - t) + to * t, with t in 0..=256.
pub fn blend(from: &[u8], to: &[u8], t: u32, out: &mut [u8]) {
    let t = t.min(256);
    for ((o, &a), &b) in out.iter_mut().zip(from).zip(to) {
        *o = ((a as u32 * (256 - t) + b as u32 * t) >> 8) as u8;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const RED: [u8; 4] = [255, 0, 0, 255];
    const BLUE: [u8; 4] = [0, 0, 255, 255];

    fn frame(w: u32, h: u32, px: &[[u8; 4]]) -> Frame {
        Frame { width: w, height: h, rgba: px.concat(), pts: Duration::ZERO }
    }

    fn at(out: &[u8], w: u32, x: u32, y: u32) -> [u8; 3] {
        let i = ((y * w + x) * 4) as usize;
        [out[i], out[i + 1], out[i + 2]]
    }

    fn run(src: &Frame, t: Transform, w: u32, h: u32) -> Vec<u8> {
        let mut out = vec![9u8; (w * h * 4) as usize];
        compose(src, &t, &mut out, w, h);
        out
    }

    #[test]
    fn fit_modes() {
        let wide = frame(4, 1, &[[255; 4]; 4]);
        let lb = run(&wide, Transform::default(), 4, 4);
        assert_eq!(at(&lb, 4, 0, 0), [0, 0, 0], "letterbox bar");
        assert_eq!(at(&lb, 4, 0, 3), [0, 0, 0]);
        assert_eq!(at(&lb, 4, 1, 1), [255, 255, 255], "one picture row at the centre");
        assert_eq!(at(&lb, 4, 1, 2), [0, 0, 0]);
        for fit in [Fit::Fill, Fit::Stretch] {
            let out = run(&wide, Transform { fit, ..Default::default() }, 4, 4);
            assert!(out.chunks(4).all(|p| p[0] == 255), "{fit:?} covers the frame");
        }
    }

    #[test]
    fn rotate_mirror_crop() {
        let rb = frame(2, 1, &[RED, BLUE]);
        let stretch = Transform { fit: Fit::Stretch, ..Default::default() };
        // 90 clockwise: the left pixel ends up on top.
        let r = run(&rb, Transform { rotate: 90, ..stretch }, 1, 2);
        assert_eq!((at(&r, 1, 0, 0), at(&r, 1, 0, 1)), ([255, 0, 0], [0, 0, 255]));
        let r = run(&rb, Transform { rotate: 270, ..stretch }, 1, 2);
        assert_eq!(at(&r, 1, 0, 0), [0, 0, 255]);
        let m = run(&rb, Transform { mirror: true, ..stretch }, 2, 1);
        assert_eq!((at(&m, 2, 0, 0), at(&m, 2, 1, 0)), ([0, 0, 255], [255, 0, 0]));

        let half = frame(10, 1, &[[RED; 5], [BLUE; 5]].concat());
        let c = run(&half, Transform { crop: [0.0, 0.0, 0.45, 0.0], ..stretch }, 2, 1);
        assert_eq!(at(&c, 2, 1, 0)[2], 0, "right half cropped away");
    }

    #[test]
    fn blend_midpoint() {
        let mut out = [0u8; 2];
        blend(&[0, 200], &[200, 0], 128, &mut out);
        assert_eq!(out, [100, 100]);
    }
}

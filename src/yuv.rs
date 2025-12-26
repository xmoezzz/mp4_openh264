/// Minimal I420 (YUV420p) -> RGBA8 conversion.
///
/// This is good enough for debugging and correctness checks.
/// For production, you'd typically do this on GPU (or use libyuv), and you'd also
/// handle BT.601 vs BT.709 properly.
pub fn i420_to_rgba(width: usize, height: usize, y: &[u8], u: &[u8], v: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; width * height * 4];

    let chroma_w = width / 2;
    let chroma_h = height / 2;
    debug_assert_eq!(y.len(), width * height);
    debug_assert_eq!(u.len(), chroma_w * chroma_h);
    debug_assert_eq!(v.len(), chroma_w * chroma_h);

    for j in 0..height {
        for i in 0..width {
            let yv = y[j * width + i] as i32;
            let uv = u[(j / 2) * chroma_w + (i / 2)] as i32;
            let vv = v[(j / 2) * chroma_w + (i / 2)] as i32;

            // BT.601 limited range (approx). Many streams are this; close enough for debug.
            let c = yv - 16;
            let d = uv - 128;
            let e = vv - 128;

            let r = (298 * c + 409 * e + 128) >> 8;
            let g = (298 * c - 100 * d - 208 * e + 128) >> 8;
            let b = (298 * c + 516 * d + 128) >> 8;

            let r = clamp_u8(r);
            let g = clamp_u8(g);
            let b = clamp_u8(b);

            let off = (j * width + i) * 4;
            out[off] = r;
            out[off + 1] = g;
            out[off + 2] = b;
            out[off + 3] = 255;
        }
    }

    out
}

#[inline]
fn clamp_u8(x: i32) -> u8 {
    if x < 0 {
        0
    } else if x > 255 {
        255
    } else {
        x as u8
    }
}

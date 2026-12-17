//! Pixels: ScreenCaptureKit's BGRA rows to RGB, Private-mode masking and
//! JPEG. Pure, so it is tested on any OS.

/// Frame size for an area of `w_pt` x `h_pt` points at `scale` pixels per
/// point, the long edge capped at `max_edge` (the Swift client's
/// `Mapping.frameSize`).
pub fn frame_size(w_pt: f64, h_pt: f64, scale: f64, max_edge: u32) -> [u32; 2] {
    let (pw, ph) = (w_pt * scale, h_pt * scale);
    let long = pw.max(ph);
    let k = if long > max_edge as f64 {
        max_edge as f64 / long
    } else {
        1.0
    };
    [((pw * k).round() as u32).max(1), ((ph * k).round() as u32).max(1)]
}

pub const MAX_EDGE: u32 = 1280;
pub const JPEG_QUALITY: u8 = 70;

/// Global points `[x, y, w, h]` to pixels of a frame showing `region`.
pub fn to_frame(rect: [f64; 4], region: [f64; 4], size: [u32; 2]) -> [i64; 4] {
    let sx = size[0] as f64 / region[2];
    let sy = size[1] as f64 / region[3];
    let x1 = ((rect[0] - region[0]) * sx).floor() as i64;
    let y1 = ((rect[1] - region[1]) * sy).floor() as i64;
    let x2 = ((rect[0] + rect[2] - region[0]) * sx).ceil() as i64;
    let y2 = ((rect[1] + rect[3] - region[1]) * sy).ceil() as i64;
    [x1, y1, x2 - x1, y2 - y1]
}

/// BGRA rows (`stride` bytes each) to packed RGB. With `keep`, every pixel
/// outside those rects (frame pixels) is black: Private mode shows only the
/// target's windows even if the capture filter let something else through.
pub fn bgra_to_rgb(
    data: &[u8],
    width: u32,
    height: u32,
    stride: usize,
    keep: Option<&[[i64; 4]]>,
) -> Result<Vec<u8>, String> {
    let (w, h) = (width as usize, height as usize);
    if stride < w * 4 || data.len() < stride * h.saturating_sub(1) + w * 4 {
        return Err("capture: image buffer is smaller than its size".into());
    }
    let mut out = vec![0u8; w * h * 3];
    for y in 0..h {
        let row = &data[y * stride..y * stride + w * 4];
        let spans: Vec<(usize, usize)> = match keep {
            None => vec![(0, w)],
            Some(rects) => rects
                .iter()
                .filter(|r| (r[1]..r[1] + r[3]).contains(&(y as i64)))
                .map(|r| {
                    (
                        r[0].clamp(0, w as i64) as usize,
                        (r[0] + r[2]).clamp(0, w as i64) as usize,
                    )
                })
                .filter(|(a, b)| b > a)
                .collect(),
        };
        for (a, b) in spans {
            for x in a..b {
                let s = x * 4;
                let d = (y * w + x) * 3;
                out[d] = row[s + 2];
                out[d + 1] = row[s + 1];
                out[d + 2] = row[s];
            }
        }
    }
    Ok(out)
}

pub fn jpeg(rgb: &[u8], width: u32, height: u32, quality: u8) -> Result<Vec<u8>, String> {
    let (Ok(w), Ok(h)) = (u16::try_from(width), u16::try_from(height)) else {
        return Err("frame too large for JPEG".into());
    };
    let mut out = Vec::new();
    jpeg_encoder::Encoder::new(&mut out, quality)
        .encode(rgb, w, h, jpeg_encoder::ColorType::Rgb)
        .map_err(|e| format!("jpeg: {e}"))?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_follow_the_swift_client() {
        assert_eq!(frame_size(1440.0, 900.0, 2.0, MAX_EDGE), [1280, 800]);
        assert_eq!(frame_size(800.0, 600.0, 1.0, MAX_EDGE), [800, 600]);
        assert_eq!(frame_size(0.1, 0.1, 1.0, MAX_EDGE), [1, 1]);
        assert_eq!(
            to_frame([110.0, 120.0, 50.0, 30.0], [100.0, 100.0, 400.0, 300.0], [800, 600]),
            [20, 40, 100, 60]
        );
    }

    #[test]
    fn converts_and_masks() {
        // 2x2, stride 12 (4 bytes padding): blue, red / green, white.
        let data = [
            255, 0, 0, 255, 0, 0, 255, 255, 9, 9, 9, 9, //
            0, 255, 0, 255, 255, 255, 255, 255, 9, 9, 9, 9,
        ];
        let rgb = bgra_to_rgb(&data, 2, 2, 12, None).unwrap();
        assert_eq!(rgb, [0, 0, 255, 255, 0, 0, 0, 255, 0, 255, 255, 255]);
        let masked = bgra_to_rgb(&data, 2, 2, 12, Some(&[[1, 0, 5, 1]])).unwrap();
        assert_eq!(
            masked,
            [0, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0],
            "only the kept pixel shows"
        );
        assert!(bgra_to_rgb(&data, 2, 2, 12, Some(&[])).unwrap().iter().all(|b| *b == 0));
        assert!(bgra_to_rgb(&data[..10], 2, 2, 12, None).is_err());
        let j = jpeg(&rgb, 2, 2, JPEG_QUALITY).unwrap();
        assert_eq!(&j[..2], &[0xff, 0xd8]);
    }
}

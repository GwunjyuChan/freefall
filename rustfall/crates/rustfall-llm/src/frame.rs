//! One screen frame as the model sees it: JPEG, long edge at most `max_edge`.

use std::io::Cursor;
use std::sync::Arc;

use base64::Engine;
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, ImageReader, Rgb, RgbImage};

#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub jpeg: Arc<Vec<u8>>,
    /// Pixel size of the screenshot the model sees.
    pub width: u32,
    pub height: u32,
}

impl Frame {
    pub fn mime(&self) -> &'static str {
        "image/jpeg"
    }

    pub fn b64(&self) -> String {
        base64::engine::general_purpose::STANDARD.encode(self.jpeg.as_slice())
    }

    pub fn data_url(&self) -> String {
        format!("data:image/jpeg;base64,{}", self.b64())
    }

    /// Decode a PNG or JPEG, shrink it so its long edge is at most `max_edge`
    /// (never enlarged), and encode it as JPEG at `quality`.
    pub fn from_image_bytes(bytes: &[u8], max_edge: u32, quality: u8) -> Result<Self, String> {
        let img = ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|e| e.to_string())?
            .decode()
            .map_err(|e| format!("cannot decode image: {e}"))?;
        Self::from_image(img, max_edge, quality)
    }

    pub fn from_image(img: DynamicImage, max_edge: u32, quality: u8) -> Result<Self, String> {
        let (w, h) = (img.width(), img.height());
        if w == 0 || h == 0 {
            return Err("image is empty".into());
        }
        let long = w.max(h);
        let img = if max_edge > 0 && long > max_edge {
            let scale = max_edge as f64 / long as f64;
            let nw = ((w as f64 * scale).round() as u32).max(1);
            let nh = ((h as f64 * scale).round() as u32).max(1);
            img.resize_exact(nw, nh, FilterType::Triangle)
        } else {
            img
        };
        let rgb = img.to_rgb8();
        let mut out = Vec::new();
        JpegEncoder::new_with_quality(&mut out, quality.clamp(1, 100))
            .encode_image(&rgb)
            .map_err(|e| format!("cannot encode JPEG: {e}"))?;
        Ok(Self {
            jpeg: Arc::new(out),
            width: rgb.width(),
            height: rgb.height(),
        })
    }

    /// A plain frame of one colour (doctor's vision check, offline demo).
    pub fn solid(width: u32, height: u32, rgb: [u8; 3]) -> Self {
        let img = RgbImage::from_pixel(width, height, Rgb(rgb));
        Self::from_image(DynamicImage::ImageRgb8(img), 0, 85).expect("a solid frame always encodes")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shrinks_long_edge_and_keeps_aspect() {
        let img = DynamicImage::ImageRgb8(RgbImage::from_pixel(2560, 1600, Rgb([10, 20, 30])));
        let mut png = Vec::new();
        img.write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let f = Frame::from_image_bytes(&png, 1280, 70).unwrap();
        assert_eq!((f.width, f.height), (1280, 800));
        assert_eq!(&f.jpeg[..2], &[0xFF, 0xD8]);
        assert!(f.data_url().starts_with("data:image/jpeg;base64,/9j/"));
    }

    #[test]
    fn never_enlarges() {
        let f = Frame::solid(64, 32, [255, 0, 0]);
        assert_eq!((f.width, f.height), (64, 32));
    }

    #[test]
    fn rejects_garbage() {
        assert!(Frame::from_image_bytes(b"not an image", 1280, 70).is_err());
    }
}

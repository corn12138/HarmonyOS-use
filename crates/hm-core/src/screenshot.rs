//! 截图在宿主机裁切与缩放。坐标始终相对原始屏幕，裁切后只缩小图片。

use crate::{FailureKind, HmError};
use image::{imageops::FilterType, ImageFormat};
use std::io::{Cursor, Write};
use std::path::Path;

/// 将屏幕比例换成原图的像素框，截图与 OCR 必须对齐到同一组像素边界。
pub(crate) fn pixel_region(crop: Option<[f64; 4]>, width: u32, height: u32) -> [u32; 4] {
    let [x, y, w, h] = crop.unwrap_or([0.0, 0.0, 1.0, 1.0]);
    let rect = |start: f64, size: f64, total: u32| {
        let lo = ((start * total as f64).floor() as u32).min(total - 1);
        let hi = (((start + size) * total as f64).ceil() as u32).clamp(lo + 1, total);
        (lo, hi)
    };
    let (left, right) = rect(x, w, width);
    let (top, bottom) = rect(y, h, height);
    [left, top, right, bottom]
}

#[derive(Clone, Copy, Default)]
pub struct ScreenshotOptions {
    pub crop: Option<[f64; 4]>,
    pub max_width: Option<u32>,
}

impl ScreenshotOptions {
    pub fn validate(&self) -> Result<(), HmError> {
        if self.max_width == Some(0) {
            return Err(HmError::invalid_action("max_width 必须是正整数。", ""));
        }
        if let Some([x, y, w, h]) = self.crop {
            if ![x, y, w, h].into_iter().all(f64::is_finite)
                || x < 0.0
                || y < 0.0
                || w <= 0.0
                || h <= 0.0
                || x + w > 1.0
                || y + h > 1.0
            {
                return Err(HmError::invalid_action("crop 需要落在屏幕内的 x,y,w,h 比例。", ""));
            }
        }
        Ok(())
    }

    pub fn render(&self, png: Vec<u8>) -> Result<Vec<u8>, HmError> {
        self.validate()?;
        let invalid = |e: image::ImageError| {
            HmError::new(
                FailureKind::Io,
                "无法读取或生成 PNG 截图。",
                "重新获取截图。",
                e.to_string(),
            )
        };
        let mut img = image::ImageReader::with_format(Cursor::new(&png), ImageFormat::Png)
            .decode()
            .map_err(invalid)?;
        if self.crop.is_none() && self.max_width.is_none_or(|limit| img.width() <= limit) {
            // 按原尺寸传输时保留设备生成的 PNG 字节。
            return Ok(png);
        }
        if self.crop.is_some() {
            let [x, y, right, bottom] = pixel_region(self.crop, img.width(), img.height());
            img = img.crop_imm(x, y, right - x, bottom - y);
        }
        if let Some(limit) = self.max_width.filter(|limit| *limit < img.width()) {
            img = img.resize(limit, img.height(), FilterType::Triangle);
        }
        let mut bytes = Cursor::new(Vec::new());
        img.write_to(&mut bytes, ImageFormat::Png).map_err(invalid)?;
        Ok(bytes.into_inner())
    }
}

pub fn save(path: &Path, png: &[u8]) -> Result<(), HmError> {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(parent).map_err(HmError::from_io)?;
    file.write_all(png).map_err(HmError::from_io)?;
    file.persist(path).map_err(|e| HmError::from_io(e.error))?;
    Ok(())
}

pub fn save_new_in(dir: &Path, png: &[u8]) -> Result<std::path::PathBuf, HmError> {
    let mut file = tempfile::Builder::new()
        .prefix("hmos-")
        .suffix(".png")
        .tempfile_in(dir)
        .map_err(HmError::from_io)?;
    file.write_all(png).map_err(HmError::from_io)?;
    file.keep().map(|(_, path)| path).map_err(|e| HmError::from_io(e.error))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crop_before_downscaling_and_preserve_original_by_default() {
        let img = image::RgbImage::from_fn(12, 8, |x, _| {
            image::Rgb([if x >= 6 { 255 } else { 0 }, 0, 0])
        });
        let mut buf = Cursor::new(Vec::new());
        img.write_to(&mut buf, ImageFormat::Png).unwrap();
        let png = buf.into_inner();
        assert!(ScreenshotOptions::default().render(png[..33].to_vec()).is_err());
        assert_eq!(ScreenshotOptions::default().render(png.clone()).unwrap(), png);
        let options = ScreenshotOptions { crop: Some([0.5, 0.0, 0.5, 1.0]), max_width: Some(3) };
        let cropped = image::load_from_memory(&options.render(png).unwrap()).unwrap().to_rgb8();
        assert_eq!(cropped.dimensions(), (3, 4));
        assert!(cropped.pixels().all(|p| p[0] == 255));
        assert!(ScreenshotOptions { crop: Some([0.5, 0.0, 0.6, 1.0]), max_width: None }
            .validate()
            .is_err());
    }
}

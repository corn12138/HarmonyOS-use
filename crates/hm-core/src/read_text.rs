//! 自绘页面的按需读屏。在本机识别截图，只向调用方返回文字及原屏坐标。
use crate::screenshot::{pixel_region, ScreenshotOptions};
use crate::{FailureKind, HmError};
use image::{ImageFormat, ImageReader};
use serde::{Deserialize, Serialize};
use std::io::Cursor;
use std::time::{Duration, Instant};

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TextOptions {
    pub crop: Option<[f64; 4]>,
    pub query: Option<String>,
    pub exact: bool,
    pub min_confidence: f64,
    pub wait_ms: u64,
}

impl TextOptions {
    pub fn validate(&self) -> Result<(), HmError> {
        ScreenshotOptions {
            crop: self.crop,
            max_width: None,
        }
        .validate()?;
        if self.query.as_ref().is_some_and(|q| q.trim().is_empty())
            || (self.query.is_none() && (self.exact || self.wait_ms > 0))
        {
            return Err(HmError::invalid_action(
                "精确匹配和等待需要非空 query。",
                "",
            ));
        }
        if !(0.0..=1.0).contains(&self.min_confidence) || self.wait_ms > 30_000 {
            return Err(HmError::invalid_action(
                "min_confidence 范围 0..1，wait_ms 范围 0..30000。",
                "",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Deserialize)]
struct Candidate {
    text: String,
    confidence: f64,
    bounds: [f64; 4],
}

#[derive(Debug, Serialize)]
pub struct TextLine {
    pub text: String,
    pub bounds: [u32; 4],
    pub confidence: f64,
}

#[derive(Debug, Serialize)]
pub struct TextRead {
    pub source: &'static str,
    pub screen: [u32; 2],
    pub region: [u32; 4],
    pub found: bool,
    pub lines: Vec<TextLine>,
    pub frames: u32,
    pub recognitions: u32,
}

pub fn read(
    opts: &TextOptions,
    capture: impl FnMut() -> Result<Vec<u8>, HmError>,
) -> Result<TextRead, HmError> {
    opts.validate()?;
    read_frames(opts.wait_ms, capture, |png| recognize(opts, png))
}

fn read_frames(
    wait_ms: u64,
    mut capture: impl FnMut() -> Result<Vec<u8>, HmError>,
    mut recognize_frame: impl FnMut(&[u8]) -> Result<TextRead, HmError>,
) -> Result<TextRead, HmError> {
    let deadline = Instant::now() + Duration::from_millis(wait_ms);
    let mut frame = capture()?;
    let mut report = recognize_frame(&frame)?;
    while !report.found && wait_ms > 0 {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        std::thread::sleep(remaining.min(Duration::from_millis(120)));
        if Instant::now() >= deadline {
            break;
        }
        let next = capture()?;
        report.frames += 1;
        // 仍然从目标设备取新帧；只有本次调用中逐字节相同的图像才复用识别结果。
        if next != frame {
            let frames = report.frames;
            let count = report.recognitions;
            report = recognize_frame(&next)?;
            report.frames = frames;
            report.recognitions += count;
            frame = next;
        }
    }
    Ok(report)
}

fn recognize(opts: &TextOptions, png: &[u8]) -> Result<TextRead, HmError> {
    let (w, h) = ImageReader::with_format(Cursor::new(png), ImageFormat::Png)
        .into_dimensions()
        .map_err(|e| HmError::invalid_action("无法读取 PNG 尺寸。", e.to_string()))?;
    if w == 0 || h == 0 || u64::from(w) * u64::from(h) > 64 * 1024 * 1024 {
        return Err(HmError::invalid_action("截图尺寸超出可处理范围。", ""));
    }
    let region = pixel_region(opts.crop, w, h);
    let full = [0, 0, w, h];
    let mut lines = recognize_region(opts, png, region)?;
    let mut recognitions = 1;
    if opts.exact && lines.is_empty() && region != full {
        // 紧裁切会让海报上的小字失去周边对比。只在精确查询落空时复核同一帧，
        // 且整行必须落在原区域内，避免把键盘或邻近卡片里的同名词当成命中。
        lines = recognize_region(opts, png, full)?;
        lines.retain(|row| {
            row.bounds[0] >= region[0]
                && row.bounds[1] >= region[1]
                && row.bounds[2] <= region[2]
                && row.bounds[3] <= region[3]
        });
        recognitions += 1;
    }
    Ok(TextRead {
        source: backend::NAME,
        screen: [w, h],
        region,
        found: !lines.is_empty(),
        lines,
        frames: 1,
        recognitions,
    })
}

fn recognize_region(
    opts: &TextOptions,
    png: &[u8],
    region: [u32; 4],
) -> Result<Vec<TextLine>, HmError> {
    let [left, top, right, bottom] = region;
    let query = opts.query.as_deref().map(str::trim);
    let mut lines = Vec::new();
    for row in backend::recognize(png, region)? {
        let text = row.text.trim();
        if text.is_empty()
            || !(0.0..=1.0).contains(&row.confidence)
            || row.confidence < opts.min_confidence
            || query.is_some_and(|q| {
                if opts.exact {
                    text != q
                } else {
                    !text.contains(q)
                }
            })
            || !row.bounds.iter().all(|v| v.is_finite())
        {
            continue;
        }
        let [x1, y1, x2, y2] = row.bounds.map(|v| v.clamp(0.0, 1.0));
        if x2 <= x1 || y2 <= y1 {
            continue;
        }
        let width = f64::from(right - left);
        let height = f64::from(bottom - top);
        lines.push(TextLine {
            text: text.into(),
            confidence: (row.confidence * 1000.0).round() / 1000.0,
            bounds: [
                left + (x1 * width).floor() as u32,
                top + (y1 * height).floor() as u32,
                left + (x2 * width).ceil() as u32,
                top + (y2 * height).ceil() as u32,
            ],
        });
    }
    lines.sort_by_key(|line| (line.bounds[1], line.bounds[0]));
    Ok(lines)
}

fn unavailable(detail: impl Into<String>) -> HmError {
    HmError::new(
        FailureKind::OcrUnavailable,
        "本机文字识别不可用。",
        "macOS 使用系统 Vision。Windows / Linux 需安装 Tesseract 和 chi_sim、eng 语言包。",
        detail,
    )
}

#[cfg(target_os = "macos")]
mod backend {
    use super::*;
    use std::ffi::{c_char, CStr};
    pub const NAME: &str = "apple_vision";
    extern "C" {
        fn hm_vision_read(
            png: *const u8,
            len: usize,
            x: u32,
            y: u32,
            w: u32,
            h: u32,
        ) -> *mut c_char;
        fn hm_vision_free(result: *mut c_char);
    }
    #[derive(Deserialize)]
    struct Reply {
        lines: Option<Vec<Candidate>>,
        error: Option<String>,
    }

    pub(super) fn recognize(
        png: &[u8],
        [x, y, right, bottom]: [u32; 4],
    ) -> Result<Vec<Candidate>, HmError> {
        // Vision 在调用返回前读完借用的图像。桥接层返回独立分配的 UTF-8 JSON，错误也在此释放。
        unsafe {
            let ptr = hm_vision_read(png.as_ptr(), png.len(), x, y, right - x, bottom - y);
            if ptr.is_null() {
                return Err(unavailable("Vision 未产生结果。"));
            }
            let result = serde_json::from_slice::<Reply>(CStr::from_ptr(ptr).to_bytes());
            hm_vision_free(ptr);
            let reply = result.map_err(HmError::from_json)?;
            reply
                .lines
                .ok_or_else(|| unavailable(reply.error.unwrap_or_default()))
        }
    }
}

#[cfg(any(not(target_os = "macos"), test))]
mod tesseract;
#[cfg(not(target_os = "macos"))]
use tesseract as backend;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fresh_frame_is_required_each_poll_but_only_changed_images_rerun_ocr() {
        let mut frames = [vec![1], vec![1], vec![2]].into_iter();
        let mut recognitions = vec![];
        let report = read_frames(
            3000,
            || Ok(frames.next().unwrap()),
            |frame| {
                recognitions.push(frame[0]);
                Ok(TextRead {
                    source: "fixture",
                    screen: [10, 10],
                    region: [0, 0, 10, 10],
                    found: frame == [2],
                    lines: vec![],
                    frames: 1,
                    recognitions: 1,
                })
            },
        )
        .unwrap();
        assert_eq!(recognitions, [1, 2]);
        assert!(report.found);
        assert_eq!((report.frames, report.recognitions), (3, 2));
    }
}

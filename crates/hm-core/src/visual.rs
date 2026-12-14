//! 连续操作同一自绘界面。只把首尾图交给模型，中间各步在本机用新帧核对。
use crate::HmError;
use image::{codecs::jpeg::JpegEncoder, ImageReader, RgbImage};
use serde::{Deserialize, Serialize};
use std::io::Cursor;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

pub type Rect = [u32; 4];
pub const MAX_TARGETS: usize = 12;

pub struct Frame {
    screen: (u32, u32),
    image: RgbImage,
    device_bytes: usize,
}

impl Frame {
    pub fn decode(bytes: &[u8]) -> Result<Self, HmError> {
        let invalid =
            |e: image::ImageError| HmError::invalid_action("无法读取设备画面。", e.to_string());
        let reader = || {
            ImageReader::new(Cursor::new(bytes))
                .with_guessed_format()
                .map_err(HmError::from_io)
        };
        let screen = reader()?.into_dimensions().map_err(invalid)?;
        if screen.0 == 0
            || screen.1 == 0
            || u64::from(screen.0) * u64::from(screen.1) > 64 * 1024 * 1024
        {
            return Err(HmError::invalid_action("画面尺寸超出范围。", ""));
        }
        let image = reader()?.decode().map_err(invalid)?;
        let image = if screen.0 > 640 || screen.1 > 1600 {
            image.thumbnail(640, 1600)
        } else {
            image
        }
        .into_rgb8();
        Ok(Self {
            screen,
            image,
            device_bytes: bytes.len(),
        })
    }

    pub fn jpeg(&self) -> Result<Vec<u8>, HmError> {
        let mut data = Vec::new();
        JpegEncoder::new_with_quality(&mut data, 82)
            .encode_image(&self.image)
            .map_err(|e| HmError::invalid_action("无法编码预览图。", e.to_string()))?;
        Ok(data)
    }

    fn native_center(&self, [x, y, r, b]: Rect) -> (i32, i32) {
        let scale = |a: u32, b: u32, n: u32, p: u32| {
            ((u64::from(a + b) * u64::from(n)) / (2 * u64::from(p))) as i32
        };
        (
            scale(x, r, self.screen.0, self.image.width()),
            scale(y, b, self.screen.1, self.image.height()),
        )
    }

    fn check_box(&self, rect: Rect) -> Result<(), HmError> {
        let [x, y, r, b] = rect;
        if r.saturating_sub(x) < 6
            || b.saturating_sub(y) < 6
            || r > self.image.width()
            || b > self.image.height()
        {
            return Err(HmError::invalid_action(
                "框须在返回的预览图内，各边至少 6 像素。",
                format!("{rect:?}"),
            ));
        }
        // 纯色背景在不同页面可能完全相同，不能作为定位证据。
        let mut histogram = [0u32; 16];
        for yy in y..b {
            for xx in x..r {
                let [red, g, blue] = self.image.get_pixel(xx, yy).0;
                let luma = (u32::from(red) * 77 + u32::from(g) * 150 + u32::from(blue) * 29) / 256;
                histogram[(luma / 16) as usize] += 1;
            }
        }
        let area = (r - x) * (b - y);
        // 取两端各 5% 像素的亮度。少量压缩噪声无法让空白区域通过。
        let quantile = |n: u32| {
            let mut sum = 0;
            histogram
                .iter()
                .position(|&v| {
                    sum += v;
                    sum >= n
                })
                .unwrap_or(15)
        };
        if quantile(area * 95 / 100).saturating_sub(quantile((area / 20).max(1))) < 2 {
            return Err(HmError::invalid_action(
                "框内缺少可辨认的图形或文字。",
                format!("{rect:?}"),
            ));
        }
        Ok(())
    }

    fn same_geometry(&self, other: &Self) -> bool {
        self.screen == other.screen && self.image.dimensions() == other.image.dimensions()
    }

    fn changed_percent(&self, other: &Self, [x, y, r, b]: Rect) -> u32 {
        let mut changed = 0;
        for yy in y..b {
            for xx in x..r {
                let a = self.image.get_pixel(xx, yy).0;
                let c = other.image.get_pixel(xx, yy).0;
                if a.iter().zip(c).any(|(&v, w)| v.abs_diff(w) > 30) {
                    changed += 1;
                }
            }
        }
        100 * changed / ((r - x) * (b - y))
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Request {
    pub frame: Option<String>,
    pub guard: Option<Rect>,
    pub targets: Vec<Rect>,
}

#[derive(Default, Serialize)]
pub struct Report {
    pub frame: Option<String>,
    pub screen: Option<(u32, u32)>,
    pub preview: Option<(u32, u32)>,
    /// acknowledged 只表示输入命令已确认，changed 另需画面证据。
    pub acknowledged: usize,
    pub changed: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub capture_ms: Vec<u64>,
    /// 相对本次调用开始的发送时刻，便于区分连续点击的节奏和单次输入回执耗时。
    pub tap_at_ms: Vec<u64>,
    pub input_ms: Vec<u64>,
    pub device_image_bytes: usize,
}

impl Report {
    fn capture(
        &mut self,
        get: &mut impl FnMut() -> Result<Frame, HmError>,
    ) -> Result<Frame, HmError> {
        let start = Instant::now();
        let result = get();
        self.capture_ms.push(start.elapsed().as_millis() as u64);
        if let Ok(frame) = &result {
            self.device_image_bytes += frame.device_bytes;
        }
        result
    }
}

#[derive(Default)]
pub struct VisualSession {
    reference: Option<(String, String, Frame)>,
    seq: u64,
}

impl VisualSession {
    pub fn clear(&mut self) {
        self.reference = None;
    }
    pub fn image(&self) -> Option<&Frame> {
        self.reference.as_ref().map(|r| &r.2)
    }

    fn remember(&mut self, target: &str, frame: Frame, report: &mut Report) {
        self.seq += 1;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_micros();
        let id = format!("v{now:x}-{}", self.seq);
        report.frame = Some(id.clone());
        report.preview = Some(frame.image.dimensions());
        report.screen = Some(frame.screen);
        self.reference = Some((id, target.into(), frame));
    }

    pub fn run(
        &mut self,
        target: &str,
        request: &Request,
        mut capture: impl FnMut() -> Result<Frame, HmError>,
        mut claim: impl FnMut() -> Result<(), HmError>,
        mut tap: impl FnMut(i32, i32) -> Result<(), HmError>,
    ) -> Result<Report, HmError> {
        let started = Instant::now();
        let mut report = Report::default();
        if request.frame.is_none() && request.guard.is_none() && request.targets.is_empty() {
            let frame = report.capture(&mut capture)?;
            self.remember(target, frame, &mut report);
            return Ok(report);
        }
        let guard = request
            .guard
            .ok_or_else(|| HmError::invalid_action("请提供本页固定图标的 guard 框。", ""))?;
        if request.targets.is_empty() || request.targets.len() > MAX_TARGETS {
            return Err(HmError::invalid_action("一次提交 1 到 12 个目标框。", ""));
        }
        let Some((id, device, base)) = &self.reference else {
            return Err(expired());
        };
        if request.frame.as_deref() != Some(id) || device != target {
            return Err(expired());
        }
        base.check_box(guard)?;
        for &rect in &request.targets {
            base.check_box(rect)?;
        }
        // 先校验整个计划。开始执行后该引用即消费，断线重试不会重复已发送的点击。
        let (_, _, base) = self.reference.take().expect("validated reference");
        let mut current = report.capture(&mut capture)?;
        'steps: for &rect in &request.targets {
            if !base.same_geometry(&current) || base.changed_percent(&current, guard) > 5 {
                report.stop = Some("scene_changed".into());
                break;
            }
            if base.changed_percent(&current, rect) > 5 {
                report.stop = Some("target_changed".into());
                break;
            }
            if let Err(e) = claim() {
                report.stop = Some("lease_failed".into());
                report.detail = Some(e.headline);
                break;
            }
            let (x, y) = base.native_center(rect);
            let start = Instant::now();
            report.tap_at_ms.push(started.elapsed().as_millis() as u64);
            let sent = tap(x, y);
            report.input_ms.push(start.elapsed().as_millis() as u64);
            if let Err(e) = sent {
                report.stop = Some("input_unknown".into());
                report.detail = Some(e.headline);
                return Ok(report);
            }
            report.acknowledged += 1;
            // 新帧既验证本步，也验证下一目标。动画尚未开始只重取画面，绝不重发输入。
            for attempt in 0..3 {
                let next = match report.capture(&mut capture) {
                    Ok(f) => f,
                    Err(e) => {
                        report.stop = Some("observation_failed".into());
                        report.detail = Some(e.headline);
                        return Ok(report);
                    }
                };
                if !base.same_geometry(&next) || base.changed_percent(&next, guard) > 5 {
                    current = next;
                    report.stop = Some("scene_changed".into());
                    break 'steps;
                }
                if current.changed_percent(&next, rect) >= 10 {
                    current = next;
                    report.changed += 1;
                    break;
                }
                if attempt == 2 {
                    current = next;
                    report.stop = Some("no_visible_change".into());
                    break 'steps;
                }
                std::thread::sleep(std::time::Duration::from_millis(45));
            }
        }
        self.remember(target, current, &mut report);
        Ok(report)
    }
}

fn expired() -> HmError {
    HmError::invalid_action(
        "画面引用已失效。",
        "用 hm_visual {} 重新取图，再选择当前可见目标。",
    )
}

#[cfg(test)]
mod tests;

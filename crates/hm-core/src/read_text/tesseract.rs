use super::*;

#[cfg(not(target_os = "macos"))]
pub(super) const NAME: &str = "tesseract";

#[cfg(not(target_os = "macos"))]
pub(super) fn recognize(
    png: &[u8],
    [x, y, right, bottom]: [u32; 4],
) -> Result<Vec<Candidate>, HmError> {
    let dir = tempfile::tempdir().map_err(HmError::from_io)?;
    let image_path = dir.path().join("region.png");
    let mut image = image::load_from_memory_with_format(png, ImageFormat::Png)
        .map_err(|e| HmError::invalid_action("无法解码截图。", e.to_string()))?;
    let width = right - x;
    let height = bottom - y;
    if image.width() != width || image.height() != height {
        image = image.crop_imm(x, y, width, height);
        image
            .save(&image_path)
            .map_err(|e| unavailable(e.to_string()))?;
    } else {
        std::fs::write(&image_path, png).map_err(HmError::from_io)?;
    }
    let output = crate::hdc::bounded_output(
        std::process::Command::new("tesseract")
            .arg(&image_path)
            .args(["stdout", "-l", "chi_sim+eng", "--psm", "11", "tsv"]),
        Duration::from_secs(30),
    )
    .map_err(|e| unavailable(e.to_string()))?;
    let diagnostic = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() || diagnostic.contains("Failed loading language") {
        return Err(unavailable(
            diagnostic.chars().take(350).collect::<String>(),
        ));
    }
    parse_tsv(&String::from_utf8_lossy(&output.stdout), width, height)
}

fn parse_tsv(tsv: &str, width: u32, height: u32) -> Result<Vec<Candidate>, HmError> {
    let mut rows: Vec<Candidate> = Vec::new();
    let mut previous = None;
    let mut input = tsv.lines();
    let header = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext";
    if input.next() != Some(header) {
        return Err(unavailable("Tesseract 未返回有效的 TSV 表头。"));
    }
    for line in input {
        let fields: Vec<_> = line.splitn(12, '\t').collect();
        if fields.first() != Some(&"5") {
            continue;
        }
        if fields.len() != 12 {
            return Err(unavailable("Tesseract TSV 行不完整。"));
        }
        let value = fields[11].trim();
        if value.is_empty() {
            continue;
        }
        let number = |i: usize| {
            fields[i]
                .parse::<f64>()
                .map_err(|_| unavailable("无效的 TSV 数值。"))
        };
        let (x, y, w, h) = (number(6)?, number(7)?, number(8)?, number(9)?);
        let conf = number(10)? / 100.0;
        let bounds = [
            x / f64::from(width),
            y / f64::from(height),
            (x + w) / f64::from(width),
            (y + h) / f64::from(height),
        ];
        let key = [fields[1], fields[2], fields[3], fields[4]];
        if previous == Some(key) {
            let row = rows.last_mut().expect("previous line exists");
            // TSV 逐字输出中文时保留原连续文字，英文单词之间恢复空格。
            if row.text.ends_with(|c: char| c.is_ascii_alphanumeric())
                && value.starts_with(|c: char| c.is_ascii_alphanumeric())
            {
                row.text.push(' ');
            }
            row.text.push_str(value);
            row.confidence = row.confidence.min(conf);
            row.bounds = [
                row.bounds[0].min(bounds[0]),
                row.bounds[1].min(bounds[1]),
                row.bounds[2].max(bounds[2]),
                row.bounds[3].max(bounds[3]),
            ];
        } else {
            rows.push(Candidate {
                text: value.into(),
                confidence: conf,
                bounds,
            });
            previous = Some(key);
        }
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn chinese_word_boxes_reconstruct_one_line_without_combining_distinct_blocks() {
        let data = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n5\t1\t1\t1\t1\t1\t0\t10\t20\t10\t98\t诛\n5\t1\t1\t1\t1\t2\t20\t10\t20\t10\t83\t仙\n5\t1\t2\t1\t1\t1\t0\t70\t40\t10\t92\t搜索\n";
        let lines = parse_tsv(data, 100, 100).unwrap();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].text, "诛仙");
        assert_eq!(lines[0].bounds, [0.0, 0.1, 0.4, 0.2]);
        assert_eq!(lines[0].confidence, 0.83);
    }
}

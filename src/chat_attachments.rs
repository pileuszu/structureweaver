//! Bounded, local attachment decoding. Call `load` on a worker thread.
use crate::{domain::Document, ingest};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use image::{ImageDecoder, ImageFormat, ImageReader};
use serde::Serialize;
use serde_json::json;
use std::{
    fs::File,
    io::{Cursor, Read},
    path::Path,
};

pub const MAX_ATTACHMENTS: usize = 4;
pub const TEXT_LIMIT: usize = 6_000;
const TEXT_INPUT_LIMIT: u64 = 4 * 1024 * 1024;
const IMAGE_INPUT_LIMIT: u64 = 10 * 1024 * 1024;
const WORKBOOK_INPUT_LIMIT: u64 = 20 * 1024 * 1024;
const IMAGE_URL_LIMIT: usize = 2 * 1024 * 1024;
const MAX_PIXELS: u64 = 16_000_000;
const MAX_IMAGE_EDGE: u32 = 8_192;
const MAX_CELL_SCAN: usize = 100_000;

#[derive(Debug, Clone, Serialize)]
pub struct Attachment {
    pub name: String,
    pub content: AttachmentContent,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize)]
pub enum AttachmentContent {
    Text(String),
    Image { data_url: String },
}

impl Attachment {
    pub fn text_len(&self) -> usize {
        match &self.content {
            AttachmentContent::Text(text) => text.len(),
            AttachmentContent::Image { .. } => 0,
        }
    }

    pub fn image_len(&self) -> usize {
        match &self.content {
            AttachmentContent::Text(_) => 0,
            AttachmentContent::Image { data_url } => data_url.len(),
        }
    }
}

/// Reads only explicitly selected local files. The absolute path never enters model context.
pub fn load(path: &Path) -> Result<Attachment> {
    let extension = path
        .extension()
        .and_then(|v| v.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let limit = match extension.as_str() {
        "txt" | "md" | "csv" | "tsv" | "json" => TEXT_INPUT_LIMIT,
        "png" | "jpg" | "jpeg" => IMAGE_INPUT_LIMIT,
        "xlsx" | "xlsm" => WORKBOOK_INPUT_LIMIT,
        _ => bail!(
            "지원하지 않는 첨부 형식입니다. Excel, UTF-8 텍스트·CSV·JSON, PNG·JPEG 파일을 선택하세요."
        ),
    };
    let metadata = path
        .metadata()
        .context("첨부 파일 정보를 읽을 수 없습니다")?;
    ensure!(metadata.is_file(), "일반 파일만 첨부할 수 있습니다.");
    ensure!(
        metadata.len() <= limit,
        "첨부 파일이 너무 큽니다. 이 형식은 {} MiB까지 지원합니다.",
        limit / (1024 * 1024)
    );
    let name = bounded(
        path.file_name()
            .context("첨부 파일 이름이 없습니다")?
            .to_string_lossy()
            .as_ref(),
        240,
    )
    .0;
    match extension.as_str() {
        "xlsx" | "xlsm" => {
            let document =
                ingest::read_document(path).context("Excel 첨부 파일을 읽을 수 없습니다")?;
            let (text, truncated) = workbook_excerpt(&document, &name);
            Ok(Attachment {
                name,
                content: AttachmentContent::Text(text),
                truncated,
            })
        }
        "png" | "jpg" | "jpeg" => {
            let bytes = read_bounded(path, limit)?;
            let data_url = image_data_url(bytes)?;
            Ok(Attachment {
                name,
                content: AttachmentContent::Image { data_url },
                truncated: false,
            })
        }
        _ => {
            let bytes = read_bounded(path, limit)?;
            let text =
                std::str::from_utf8(&bytes).context("텍스트 첨부는 UTF-8 인코딩이어야 합니다")?;
            let text = text.strip_prefix('\u{feff}').unwrap_or(text);
            ensure!(
                !text.contains('\0'),
                "텍스트 파일에 바이너리 데이터가 포함되어 있습니다."
            );
            ensure!(!text.trim().is_empty(), "첨부 파일이 비어 있습니다.");
            let (text, truncated) = bounded(text, TEXT_LIMIT);
            Ok(Attachment {
                name,
                content: AttachmentContent::Text(text),
                truncated,
            })
        }
    }
}

fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)
        .context("첨부 파일을 열 수 없습니다")?
        .take(limit + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= limit,
        "첨부 파일이 읽는 동안 허용 크기를 초과했습니다."
    );
    Ok(bytes)
}

fn bounded(text: &str, limit: usize) -> (String, bool) {
    if text.len() <= limit {
        return (text.to_owned(), false);
    }
    let mut end = limit.saturating_sub('…'.len_utf8());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (format!("{}…", &text[..end]), true)
}

fn address(row: u32, mut col: u32) -> String {
    let mut letters = Vec::new();
    while col > 0 {
        col -= 1;
        letters.push((b'A' + (col % 26) as u8) as char);
        col /= 26;
    }
    format!("{}{row}", letters.into_iter().rev().collect::<String>())
}

fn workbook_excerpt(document: &Document, name: &str) -> (String, bool) {
    // Reserve a final coverage record even when the data budget is exhausted.
    let limit = TEXT_LIMIT - 200;
    let mut text = format!(
        "{}\n",
        json!({"file":name,"format":document.format,"sheets":document.pages.len()})
    );
    let mut truncated = !document.warnings.is_empty();
    let mut pages = Vec::new();
    for page in &document.pages {
        let (sheet_name, shortened) = bounded(&page.name, 180);
        truncated |= shortened;
        let line = format!(
            "{}\n",
            json!({"sheet":sheet_name,"hidden":page.hidden,"rows":page.grid.as_ref().map(|g|g.rows),"columns":page.grid.as_ref().map(|g|g.cols)})
        );
        if text.len() + line.len() > limit {
            truncated = true;
            break;
        }
        text.push_str(&line);
        pages.push((page, sheet_name, 0usize));
    }
    let mut scanned = 0;
    'rows: loop {
        let mut had_cell = false;
        // Fair excerpts: one nonempty cell from each sheet per round.
        for (page, sheet_name, next) in &mut pages {
            let Some(grid) = &page.grid else {
                continue;
            };
            while let Some(cell) = grid.cells.get(*next) {
                *next += 1;
                scanned += 1;
                if scanned > MAX_CELL_SCAN {
                    truncated = true;
                    break 'rows;
                }
                if !cell.has_content() {
                    continue;
                }
                had_cell = true;
                let (value, shortened) = bounded(&cell.value, 800);
                let (formula, formula_shortened) = cell
                    .formula
                    .as_deref()
                    .map(|v| bounded(v, 300))
                    .unwrap_or_default();
                truncated |= shortened || formula_shortened;
                let line = format!(
                    "{}\n",
                    json!({"sheet":sheet_name,"cell":address(cell.row,cell.col),"type":cell.kind,"value":value,"formula":if formula.is_empty(){None}else{Some(formula)}})
                );
                if text.len() + line.len() > limit {
                    truncated = true;
                    break 'rows;
                }
                text.push_str(&line);
                break;
            }
        }
        if !had_cell {
            break;
        }
    }
    text.push_str(&format!("{}\n", json!({"partial":truncated,"note":if truncated {"일부 셀·시트·긴 값 또는 지원되지 않는 통합 문서 정보가 생략되었습니다."} else {"저장된 셀 값입니다. 수식을 다시 계산하지 않았습니다."}})));
    (text, truncated)
}

fn image_data_url(bytes: Vec<u8>) -> Result<String> {
    let format = image::guess_format(&bytes).context("이미지 형식을 확인할 수 없습니다")?;
    ensure!(
        matches!(format, ImageFormat::Png | ImageFormat::Jpeg),
        "첨부 이미지는 PNG 또는 JPEG여야 합니다."
    );
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_EDGE);
    limits.max_image_height = Some(MAX_IMAGE_EDGE);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    let decoder = reader
        .into_decoder()
        .context("이미지를 읽을 수 없거나 허용 해상도를 초과했습니다")?;
    let (width, height) = decoder.dimensions();
    ensure!(
        u64::from(width) * u64::from(height) <= MAX_PIXELS
            && decoder.total_bytes() <= 64 * 1024 * 1024,
        "이미지는 최대 1,600만 화소까지 첨부할 수 있습니다."
    );
    let decoded = image::DynamicImage::from_decoder(decoder)
        .context("이미지 데이터가 손상되었거나 메모리 제한을 초과했습니다")?;
    let rgba = decoded.thumbnail(1280, 1280).to_rgba8();
    // Composite transparency onto white so chart/table labels retain their background.
    let rgb = image::RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let pixel = rgba.get_pixel(x, y).0;
        let alpha = u32::from(pixel[3]);
        image::Rgb(std::array::from_fn(|i| {
            ((u32::from(pixel[i]) * alpha + 255 * (255 - alpha) + 127) / 255) as u8
        }))
    });
    let mut encoded = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut encoded, 82).encode_image(&rgb)?;
    let data_url = format!("data:image/jpeg;base64,{}", STANDARD.encode(encoded));
    ensure!(
        data_url.len() <= IMAGE_URL_LIMIT,
        "이미지 첨부가 너무 큽니다. 더 작은 이미지로 다시 시도하세요."
    );
    Ok(data_url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_excerpt_is_utf8_bounded_and_reports_omission() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("메모.txt");
        std::fs::write(&path, "한글🙂".repeat(1000)).unwrap();
        let attachment = load(&path).unwrap();
        assert_eq!(attachment.name, "메모.txt");
        assert!(attachment.truncated);
        assert!(attachment.text_len() <= TEXT_LIMIT);
        let AttachmentContent::Text(text) = attachment.content else {
            panic!()
        };
        assert!(text.ends_with('…'));
        assert!(!text.contains(temp.path().to_str().unwrap()));
    }

    #[test]
    fn rejects_unsupported_binary_and_oversized_input() {
        let temp = tempfile::tempdir().unwrap();
        assert!(load(&temp.path().join("document.pdf")).is_err());
        let path = temp.path().join("binary.txt");
        std::fs::write(&path, b"\xff\x00").unwrap();
        assert!(load(&path).is_err());
        File::create(&path)
            .unwrap()
            .set_len(TEXT_INPUT_LIMIT + 1)
            .unwrap();
        assert!(load(&path).unwrap_err().to_string().contains("너무 큽니다"));
    }

    #[test]
    fn excel_excerpt_keeps_all_sheet_names_and_typed_cell_coordinates() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/demo.xlsx");
        let attachment = load(&path).unwrap();
        assert!(attachment.text_len() <= TEXT_LIMIT);
        let AttachmentContent::Text(text) = attachment.content else {
            panic!()
        };
        let rows: Vec<serde_json::Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        for name in ["Customers", "Orders", "LineItems"] {
            assert!(
                rows.iter()
                    .any(|row| row["sheet"] == name && row["cell"] == "A1")
            );
        }
        assert!(rows.iter().any(|row| row["sheet"] == "Customers"
            && row["cell"] == "A2"
            && row["type"] == "number"));
        assert_eq!(rows.last().unwrap()["partial"], attachment.truncated);
    }

    #[test]
    fn images_resize_and_composite_transparency_and_reject_corruption() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("large.png");
        image::RgbaImage::from_pixel(1600, 800, image::Rgba([0, 0, 0, 0]))
            .save(&path)
            .unwrap();
        let attachment = load(&path).unwrap();
        assert!(attachment.image_len() <= IMAGE_URL_LIMIT);
        let AttachmentContent::Image { data_url } = attachment.content else {
            panic!()
        };
        let jpeg = STANDARD
            .decode(data_url.strip_prefix("data:image/jpeg;base64,").unwrap())
            .unwrap();
        let image = image::load_from_memory(&jpeg).unwrap().to_rgb8();
        assert_eq!(image.dimensions(), (1280, 640));
        assert!(image.get_pixel(0, 0).0.into_iter().all(|v| v > 245));
        std::fs::write(&path, b"not an image").unwrap();
        assert!(load(&path).is_err());
    }

    #[test]
    fn image_dimensions_are_checked_before_pixel_allocation() {
        // A real, compressible PNG is tiny on disk but exceeds the decoded pixel budget.
        let mut bytes = Vec::new();
        image::DynamicImage::ImageLuma8(image::GrayImage::new(4001, 4000))
            .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
            .unwrap();
        assert!(bytes.len() < IMAGE_INPUT_LIMIT as usize);
        assert!(
            image_data_url(bytes)
                .unwrap_err()
                .to_string()
                .contains("화소")
        );
    }
}

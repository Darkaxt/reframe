//! Consumer of https://github.com/Darkaxt/Pathweft/tree/v1.1.262/native/office.
//! File selection and approval stay in Read. The isolated renderer sees bytes, not a document path.
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::{json, Value};
use std::io::Read;
#[allow(unsafe_code)]
mod native;
use native::{Document, View};
type Result<T> = std::result::Result<T, String>;
pub(super) const MAX_INPUT: usize = 64 << 20;

pub(super) fn core(ext: &str) -> Option<&'static str> {
    Some(match ext {
        "pdf" => "pdfcraft",
        "doc" | "docx" | "docm" | "odt" => "wordcraft",
        "xls" | "xlsx" | "xlsb" | "xlsm" | "ods" => "gridcraft",
        "pptx" => "deckcraft",
        "pcraft" | "psd" | "psb" => "photocraft",
        "vectorcraft" | "drawcraft" | "svg" | "svgz" | "ai" => "vectorcraft",
        "figcraft" | "fig" => "figcraft",
        _ => return None,
    })
}

fn selection(spec: &str, total: u32, pdf: bool) -> Result<std::ops::Range<u32>> {
    if total == 0 {
        return Err("No printable pages or views".into());
    }
    if spec.is_empty() {
        if pdf && total > 10 {
            return Err(format!(
                "PDF has {total} pages; specify pages, e.g. 1-5 (maximum 20 per Read)"
            ));
        }
        return Ok(0..if pdf { total } else { 1 });
    }
    let parse = |s: &str| s.trim().parse::<u32>().map_err(|_| "Expected pages like 3 or 1-5");
    let (first, last) = match spec.trim().split_once('-') {
        Some((a, b)) => (parse(a)?, if b.is_empty() { total } else { parse(b)? }),
        None => {
            let n = parse(spec)?;
            (n, n)
        }
    };
    if first == 0 || last < first || last > total {
        return Err(format!("Expected a page range within 1-{total}"));
    }
    if last - first >= 20 {
        return Err("Read at most 20 pages at once".into());
    }
    Ok(first - 1..last)
}

fn image(view: View) -> Result<Vec<u8>> {
    let View::Rgba(w, h, mut pixels) = view else {
        return Err("Expected a raster page".into());
    };
    // Composite premultiplied RGBA over paper white before JPEG drops alpha.
    for px in pixels.as_chunks_mut::<4>().0 {
        let white = 255 - px[3];
        for c in &mut px[..3] {
            *c = c.saturating_add(white);
        }
    }
    let mut bytes = Vec::new();
    jpeg_encoder::Encoder::new(&mut bytes, 85)
        .encode(&pixels, w, h, jpeg_encoder::ColorType::Rgba)
        .map_err(|e| e.to_string())?;
    Ok(bytes)
}

fn located(doc: &mut Document, page: Option<u32>, text: &mut String) -> Result<()> {
    let (mut unit, mut offset) = (u64::from(page.unwrap_or(0)) << 32, 0);
    loop {
        let reply = doc.text(unit, offset)?;
        let line = format!(
            "{}\n",
            json!({"coverage":reply["coverage"],"status":reply["status"],"records":reply["records"]})
        );
        if text.len() + line.len() > 60 * 1024 {
            text.push_str("[Located text truncated; request individual visual pages]\n");
            break;
        }
        text.push_str(&line);
        let next = &reply["next"];
        if next.is_null() {
            break;
        }
        let cursor = (
            next["unit"].as_u64().ok_or("Missing text cursor")?,
            next["offset"].as_u64().ok_or("Missing text offset")? as usize,
        );
        if page.is_some_and(|p| cursor.0 >> 32 != u64::from(p)) {
            break;
        }
        if cursor <= (unit, offset) {
            return Err("Invalid text continuation".into());
        }
        (unit, offset) = cursor;
    }
    Ok(())
}

fn render(ext: &str, spec: &str, data: &[u8]) -> Result<Value> {
    let mut doc = Document::open(ext, data)?;
    let info = doc.info()?;
    let parts = info["parts"].as_array().ok_or("Invalid preview metadata")?;
    let counts = parts
        .iter()
        .map(|p| {
            p["pages"]
                .as_u64()
                .and_then(|v| u32::try_from(v).ok())
                .ok_or("Missing page count")
        })
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let total = counts
        .iter()
        .try_fold(0u32, |n, p| n.checked_add(*p))
        .ok_or("Page count overflow")?;
    let pdf = ext == "pdf";
    let range = selection(spec, total, pdf)?;
    let mut text = format!(
        "{}: views {}-{} of {total}, attached in order. Located text uses zero-based coordinates, no OCR.\n",
        info["engine"],
        range.start + 1,
        range.end
    );
    let notes = info["notes"].to_string();
    if notes.len() > 2048 {
        return Err("Preview has excessive import warnings; cannot guarantee a complete result".into());
    }
    if notes != "[]" {
        text.push_str(&format!("Import notes: {notes}\n"));
    }
    if !pdf && spec.is_empty() {
        text.push_str("Text scope: whole document, including imported notes or hidden text where supported.\n");
        located(&mut doc, None, &mut text)?;
    }
    let mut blocks = vec![Value::Null];
    let mut remaining = 2 << 20;
    let mut sheet = None;
    for index in range {
        let mut page = index;
        let part = counts
            .iter()
            .position(|&n| {
                if page < n {
                    true
                } else {
                    page -= n;
                    false
                }
            })
            .ok_or("Missing view")?;
        if pdf && text.len() < 60 * 1024 {
            located(&mut doc, Some(page), &mut text)?;
        }
        let view = if core(ext) == Some("gridcraft") {
            // Grid's painter returns a complete sheet as an in-memory PDF display list.
            if !matches!(sheet,Some((i,_)) if i==part) {
                let View::Sheet(bytes) = doc.view(part as u32, page)? else {
                    return Err("Expected a sheet display list".into());
                };
                sheet = Some((part, Document::open("pdf", &bytes)?));
            }
            sheet.as_mut().unwrap().1.view(0, page)?
        } else {
            doc.view(part as u32, page)?
        };
        let jpeg = image(view)?;
        if jpeg.len() > remaining {
            return Err("Rendered pages exceed 2 MiB; request a smaller page range".into());
        }
        remaining -= jpeg.len();
        blocks.push(
            json!({"type":"image","source":{"type":"base64","media_type":"image/jpeg","data":STANDARD.encode(jpeg)}}),
        );
    }
    blocks[0] = json!({"type":"text","text":text});
    Ok(Value::Array(blocks))
}

/// Private entry point shared by the packaged CLI and host, before either opens a session.
pub fn preview_worker() {
    crate::files::resource_image::worker();
    if std::env::args_os().nth(1).as_deref() != Some(std::ffi::OsStr::new("--preview-worker")) {
        return;
    }
    let run = || -> Result<Value> {
        let mut args = std::env::args().skip(2);
        let ext = args.next().ok_or("Missing extension")?;
        let spec = args.next().ok_or("Missing selection")?;
        let mut data = Vec::new();
        std::io::stdin()
            .take(MAX_INPUT as u64 + 1)
            .read_to_end(&mut data)
            .map_err(|e| e.to_string())?;
        if data.is_empty() || data.len() > MAX_INPUT {
            return Err("Expected non-empty input up to 64 MiB".into());
        }
        render(&ext, &spec, &data)
    };
    println!("{}", run().unwrap_or_else(Value::String));
    std::process::exit(0);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn page_selection_is_one_based_bounded_and_never_silently_widens() {
        assert_eq!(selection("", 10, true).unwrap(), 0..10);
        assert!(selection("", 11, true).is_err());
        assert_eq!(selection("3", 11, true).unwrap(), 2..3);
        assert_eq!(selection("3-", 22, true).unwrap(), 2..22);
        for bad in ["0", "2-1", "3-23", "1-21", "2x", "-1"] {
            assert!(selection(bad, 22, true).is_err());
        }
    }
}

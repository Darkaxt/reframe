//! Embedded resource image previews. Policy adapted from https://github.com/Twigpine/openclaude
//! at 2fb88b8f9820f2cb2a3fc3389091feb118ca4e78 (`mcp/client.ts` 4229–4256, `utils/imageResizer.ts`).
//! The caller keeps the exact original; this only produces what a provider can display.
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::{json, Value};
use std::{
    fs::File,
    io::{BufReader, ErrorKind, Read, Seek, SeekFrom, Write},
    sync::atomic::AtomicBool,
};
mod webp;
#[allow(unsafe_code)]
mod wic;
use super::{active, image_type, io_error, MAX_IMAGE};
pub(crate) use webp::worker;

/// Client-side edge of the original (`IMAGE_MAX_WIDTH/HEIGHT`), below every provider's limit.
const MAX_EDGE: u32 = 1568;
const SMALLER_EDGE: u32 = 1000;
/// Covers 50-megapixel photographs. Checked before any pixel is decoded.
const MAX_PIXELS: u64 = 52_000_000;
/// The complete encoded MCP reply is limited to 128 MiB, so no valid resource is larger.
const MAX_SOURCE: u64 = 128 * 1024 * 1024;
/// JPEG's own maximum; keeps one row small whatever the shape.
const MAX_SOURCE_EDGE: u32 = 65_535;
const STRIP_BYTES: usize = 4 * 1024 * 1024;

/// Straight-alpha BGRA rows without padding.
struct Bitmap {
    width: u32,
    height: u32,
    data: Vec<u8>,
}

/// Turns one embedded image into a canonical typed block of at most `remaining_bytes` decoded bytes.
/// The format comes from the content, never from the server's label.
pub(crate) fn project(
    source: impl Read,
    provider: &str,
    remaining_bytes: usize,
    cancel: &AtomicBool,
) -> Result<Value, String> {
    active(cancel)?;
    let budget = remaining_bytes.min(MAX_IMAGE);
    if budget == 0 {
        return Err("No image budget remains in this batch".into());
    }
    let (mut file, length) = spool(source, MAX_SOURCE, cancel)?;
    let mut head = Vec::new();
    file.rewind().map_err(io_error)?;
    (&file).take(32).read_to_end(&mut head).map_err(io_error)?;
    let mime = image_type(&head).ok_or("Expected a PNG, JPEG, GIF or WebP image")?;
    let canvas = declared(mime, &head)?;
    if let Some((width, height)) = canvas {
        check_size(width, height)?;
    }
    let complete = complete(&mut file, length, mime, &head)?;
    file.rewind().map_err(io_error)?;
    let job = Job {
        file: &file,
        mime,
        canvas,
        // An incomplete file or one over budget is never sent as it is.
        verbatim: complete && length <= budget as u64,
        gemini: provider == "gemini",
        budget,
        cancel,
    };
    // COM needs a known apartment; never change the caller's thread.
    let (mime, data) = std::thread::scope(|scope| {
        std::thread::Builder::new()
            .name("resource-image".into())
            .spawn_scoped(scope, || job.run())
            .map_err(io_error)?
            .join()
            .map_err(|_| "Image conversion stopped unexpectedly".to_string())?
    })?;
    active(cancel)?;
    Ok(json!({"type":"image","source":{"type":"base64","media_type":mime,"data":STANDARD.encode(data)}}))
}

/// Private, deleted when closed. WIC reads it by handle, so the source is never held in memory.
fn spool(mut source: impl Read, limit: u64, cancel: &AtomicBool) -> Result<(File, u64), String> {
    let mut file = tempfile::tempfile().map_err(io_error)?;
    let mut chunk = vec![0; 64 * 1024];
    let mut length = 0;
    loop {
        active(cancel)?;
        let count = match source.read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => count,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(io_error(e)),
        };
        length += count as u64;
        if length > limit {
            return Err(format!("Image exceeds {limit} bytes"));
        }
        file.write_all(&chunk[..count]).map_err(io_error)?;
    }
    if length == 0 {
        return Err("Image is empty".into());
    }
    file.rewind().map_err(io_error)?;
    Ok((file, length))
}

/// Dimensions readable from the fixed header. JPEG has none; its codec reports them before decoding.
fn declared(mime: &str, head: &[u8]) -> Result<Option<(u32, u32)>, String> {
    let short = |at: usize| Some(u32::from(u16::from_le_bytes(head.get(at..at + 2)?.try_into().ok()?)));
    let size = match mime {
        "image/jpeg" => return Ok(None),
        "image/gif" => short(6).zip(short(8)),
        "image/png" => {
            let long = |at: usize| Some(u32::from_be_bytes(head.get(at..at + 4)?.try_into().ok()?));
            (head.get(12..16) == Some(b"IHDR".as_slice()))
                .then(|| long(16).zip(long(20)))
                .flatten()
        }
        _ => match head.get(12..16) {
            Some(b"VP8X") => {
                let edge = |at: usize| Some(short(at)? + (u32::from(*head.get(at + 2)?) << 16) + 1);
                edge(24).zip(edge(27))
            }
            Some(b"VP8L") if head.get(20) == Some(&0x2f) => short(21).zip(short(23)).map(|(low, high)| {
                let bits = low | (high << 16);
                ((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1)
            }),
            Some(b"VP8 ") if head.get(23..26) == Some([0x9d, 1, 0x2a].as_slice()) => {
                short(26).zip(short(28)).map(|(w, h)| (w & 0x3fff, h & 0x3fff))
            }
            _ => None,
        },
    };
    size.map(Some).ok_or_else(|| format!("Malformed {mime} header"))
}

fn check_size(width: u32, height: u32) -> Result<(), String> {
    if width == 0 || height == 0 {
        return Err("Image has no pixels".into());
    }
    if width.max(height) > MAX_SOURCE_EDGE || u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(format!(
            "Image is {width}x{height}; previews are limited to {MAX_PIXELS} pixels and {MAX_SOURCE_EDGE} per side"
        ));
    }
    Ok(())
}

/// Codecs may fill missing data with blank pixels. A truncated PNG or WebP is refused; a JPEG or GIF
/// without its end marker is common and decodable, but must be encoded afresh (`false`).
fn complete(file: &mut File, length: u64, mime: &str, head: &[u8]) -> Result<bool, String> {
    let truncated = || format!("Truncated {mime}");
    match mime {
        "image/png" => {
            png_check(&mut *file, length).map_err(|err| match err {
                PngError::Truncated => truncated(),
                PngError::Corrupt => "Image codec rejected corrupt PNG chunk".into(),
            })?;
            Ok(true)
        }
        "image/webp" => {
            let size = head.get(4..8).and_then(|b| b.try_into().ok()).map(u32::from_le_bytes);
            size.filter(|size| u64::from(*size) + 8 <= length)
                .ok_or_else(truncated)?;
            Ok(true)
        }
        _ => {
            let mut tail = Vec::new();
            file.seek(SeekFrom::Start(length.saturating_sub(1024)))
                .map_err(io_error)?;
            file.take(1024).read_to_end(&mut tail).map_err(io_error)?;
            Ok(if mime == "image/jpeg" {
                tail.windows(2).any(|pair| pair == [0xff, 0xd9])
            } else {
                tail.iter().rfind(|b| **b != 0) == Some(&0x3b)
            })
        }
    }
}

enum PngError {
    Truncated,
    Corrupt,
}

const CRC32_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
};

fn crc32_update(mut crc: u32, bytes: &[u8]) -> u32 {
    for &byte in bytes {
        crc = CRC32_TABLE[((crc ^ u32::from(byte)) & 0xff) as usize] ^ (crc >> 8);
    }
    crc
}

/// Length of a PNG through its IEND chunk, if every chunk before it is present and its CRC matches.
fn png_end(source: impl Read + Seek, length: u64) -> Option<u64> {
    png_check(source, length).ok()
}

/// Validates PNG chunk framing, CRC-32 checksums and presence of IDAT through IEND.
fn png_check(source: impl Read + Seek, length: u64) -> Result<u64, PngError> {
    let mut source = BufReader::new(source);
    source.seek(SeekFrom::Start(8)).map_err(|_| PngError::Truncated)?;
    let mut at = 8u64;
    let mut has_idat = false;
    let mut chunk_buf = [0u8; 8192];
    loop {
        let mut header = [0u8; 8];
        source.read_exact(&mut header).map_err(|_| PngError::Truncated)?;
        let data_len = u32::from_be_bytes(header[..4].try_into().map_err(|_| PngError::Truncated)?);
        let next = at
            .checked_add(8)
            .and_then(|n| n.checked_add(u64::from(data_len)))
            .and_then(|n| n.checked_add(4))
            .ok_or(PngError::Truncated)?;
        if next > length {
            return Err(PngError::Truncated);
        }
        let mut crc = crc32_update(0xffff_ffff, &header[4..]);
        let mut remaining = data_len as usize;
        while remaining > 0 {
            let take = remaining.min(chunk_buf.len());
            source
                .read_exact(&mut chunk_buf[..take])
                .map_err(|_| PngError::Truncated)?;
            crc = crc32_update(crc, &chunk_buf[..take]);
            remaining -= take;
        }
        let mut stored_crc = [0u8; 4];
        source.read_exact(&mut stored_crc).map_err(|_| PngError::Truncated)?;
        if !crc != u32::from_be_bytes(stored_crc) {
            return Err(PngError::Corrupt);
        }
        at = next;
        if &header[4..] == b"IDAT" {
            has_idat = true;
        } else if &header[4..] == b"IEND" {
            if !has_idat {
                return Err(PngError::Corrupt);
            }
            return Ok(at);
        }
    }
}

struct Job<'a> {
    file: &'a File,
    mime: &'static str,
    canvas: Option<(u32, u32)>,
    verbatim: bool,
    gemini: bool,
    budget: usize,
    cancel: &'a AtomicBool,
}

impl Job<'_> {
    fn run(&self) -> Result<(&'static str, Vec<u8>), String> {
        let codec = wic::Codec::new()?;
        let Some(bitmap) = self.decode(&codec)? else {
            let mut file = self.file;
            let mut data = Vec::new();
            file.rewind().map_err(io_error)?;
            file.take(self.budget as u64 + 1)
                .read_to_end(&mut data)
                .map_err(io_error)?;
            return Ok((self.mime, data));
        };
        self.encode(&codec, bitmap)
    }

    /// Always decodes every pixel, so nothing malformed reaches a provider. None means the original
    /// bytes can be sent.
    fn decode(&self, codec: &wic::Codec) -> Result<Option<Bitmap>, String> {
        let small = |(w, h): (u32, u32)| w.max(h) <= MAX_EDGE;
        if self.mime == "image/webp" {
            let bitmap = webp::decode(self.file, webp::MEMORY, self.cancel)?;
            let keep = self.verbatim && self.canvas.is_some_and(small);
            return Ok((!keep).then_some(bitmap));
        }
        let frame = codec.open(self.file, self.mime)?;
        let (width, height) = (frame.width, frame.height);
        check_size(width, height)?;
        // Gemini takes no GIF and OpenAI no animated one; Claude looks only at the first frame.
        let accepted = self.mime != "image/gif" || (!self.gemini && frame.count == 1);
        let keep = self.verbatim && accepted && small((width, height)) && self.canvas.is_none_or(small);
        let mut reducer = (!keep).then(|| Reducer::new(width, height, MAX_EDGE));
        let stride = width as usize * 4;
        let rows = (STRIP_BYTES / stride).clamp(1, 256) as u32;
        let mut strip = vec![0; stride * rows.min(height) as usize];
        let mut y = 0;
        while y < height {
            active(self.cancel)?;
            let count = rows.min(height - y);
            let pixels = &mut strip[..stride * count as usize];
            frame.read(y, count, pixels)?;
            if let Some(reducer) = &mut reducer {
                pixels.chunks_exact(stride).for_each(|row| reducer.push(row));
            }
            y += count;
        }
        Ok(reducer.map(|r| r.output))
    }

    fn encode(&self, codec: &wic::Codec, bitmap: Bitmap) -> Result<(&'static str, Vec<u8>), String> {
        // Lossless first, except for photographs: keeps transparency and small text.
        if self.mime != "image/jpeg" {
            if let Some(data) = codec.png(&bitmap, self.budget, self.cancel)? {
                return Ok(("image/png", data));
            }
        }
        for quality in [80, 60, 40, 20] {
            active(self.cancel)?;
            let data = jpeg(&bitmap, quality)?;
            if data.len() <= self.budget {
                return Ok(("image/jpeg", data));
            }
        }
        if bitmap.width.max(bitmap.height) > SMALLER_EDGE {
            active(self.cancel)?;
            let data = jpeg(&reduce(&bitmap, SMALLER_EDGE), 20)?;
            if data.len() <= self.budget {
                return Ok(("image/jpeg", data));
            }
        }
        Err(format!("Image preview does not fit in {} bytes", self.budget))
    }
}

fn jpeg(bitmap: &Bitmap, quality: u8) -> Result<Vec<u8>, String> {
    let mut rgb = Vec::with_capacity(bitmap.data.len() / 4 * 3);
    for px in bitmap.data.as_chunks::<4>().0 {
        let alpha = u32::from(px[3]);
        // JPEG has no transparency: composite on white, as the document previews do.
        rgb.extend([px[2], px[1], px[0]].map(|c| ((u32::from(c) * alpha + 255 * (255 - alpha) + 127) / 255) as u8));
    }
    let mut data = Vec::new();
    jpeg_encoder::Encoder::new(&mut data, quality)
        .encode(
            &rgb,
            bitmap.width as u16,
            bitmap.height as u16,
            jpeg_encoder::ColorType::Rgb,
        )
        .map_err(|e| e.to_string())?;
    Ok(data)
}

fn reduce(bitmap: &Bitmap, edge: u32) -> Bitmap {
    let mut reducer = Reducer::new(bitmap.width, bitmap.height, edge);
    bitmap
        .data
        .chunks_exact(bitmap.width as usize * 4)
        .for_each(|row| reducer.push(row));
    reducer.output
}

/// Aspect-preserving size within `edge`; never enlarges.
fn fit(width: u32, height: u32, edge: u32) -> (u32, u32) {
    let long = u64::from(width.max(height));
    if long <= u64::from(edge) {
        return (width, height);
    }
    let scale = |n: u32| ((u64::from(n) * u64::from(edge) + long / 2) / long).max(1) as u32;
    (scale(width), scale(height))
}

/// Area-average downscale fed one source row at a time. It holds one row and the output, not the source.
/// On each axis a source pixel is `target` units long and an output pixel `source` units.
struct Reducer {
    source: (usize, usize),
    row: Vec<f32>,
    sum: Vec<f32>,
    room: usize,
    output: Bitmap,
}

impl Reducer {
    fn new(width: u32, height: u32, edge: u32) -> Self {
        let (w, h) = fit(width, height, edge);
        let channels = w as usize * 4;
        Self {
            source: (width as usize, height as usize),
            row: vec![0.0; channels],
            sum: vec![0.0; channels],
            room: height as usize,
            output: Bitmap {
                width: w,
                height: h,
                data: Vec::with_capacity(channels * h as usize),
            },
        }
    }

    fn push(&mut self, pixels: &[u8]) {
        self.row.fill(0.0);
        let (mut at, mut room) = (0, self.source.0);
        for px in pixels.as_chunks::<4>().0 {
            // Weight colour by alpha, so hidden colours do not bleed into edges.
            let alpha = f32::from(px[3]);
            let value = [px[0], px[1], px[2]].map(|c| f32::from(c) * alpha / 255.0);
            let mut left = self.output.width as usize;
            while left > 0 {
                let part = left.min(room);
                let cell = &mut self.row[at..at + 4];
                for (total, value) in cell.iter_mut().zip([value[0], value[1], value[2], alpha]) {
                    *total += value * part as f32;
                }
                left -= part;
                room -= part;
                if room == 0 {
                    at += 4;
                    room = self.source.0;
                }
            }
        }
        let mut left = self.output.height as usize;
        while left > 0 {
            let part = left.min(self.room);
            for (total, value) in self.sum.iter_mut().zip(&self.row) {
                *total += value * part as f32;
            }
            left -= part;
            self.room -= part;
            if self.room == 0 {
                self.emit();
                self.room = self.source.1;
            }
        }
    }

    fn emit(&mut self) {
        let area = self.source.0 as f32 * self.source.1 as f32;
        for px in self.sum.as_chunks::<4>().0 {
            let alpha = (px[3] / area).round() as u8;
            let colour = |c: f32| {
                if alpha == 0 {
                    0
                } else {
                    (c / px[3] * 255.0).round() as u8
                }
            };
            self.output
                .data
                .extend([colour(px[0]), colour(px[1]), colour(px[2]), alpha]);
        }
        self.sum.fill(0.0);
    }
}

#[cfg(test)]
mod tests;

//! WebP through https://github.com/image-rs/image-webp, as Windows ships no codec for it.
//! That crate's memory limit covers metadata only: a small hostile file can still make it build gigabytes
//! of Huffman tables. It therefore runs in this program's own short-lived worker, in a job with a hard
//! memory limit, and hands back an already reduced picture.
use super::{check_size, Bitmap, Reducer, MAX_EDGE};
use crate::{
    files::{active, io_error},
    job::OwnedChild,
};
use std::{
    fs::File,
    io::{BufReader, Read, Seek, Write},
    os::windows::io::AsHandle,
    process::{Command, Stdio},
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

/// Enough for the largest accepted picture with transparency, with its compressed data.
pub(super) const MEMORY: usize = 768 << 20;
const TIMEOUT: Duration = Duration::from_secs(60);
const FLAG: &str = "--image-worker";
const REPLY: &[u8] = b"REFRAME-IMAGE-1\n";
const MAX_REPLY: u64 = (MAX_EDGE as u64 * MAX_EDGE as u64 * 4) + 64 * 1024;

/// First frame, at most `MAX_EDGE` per side. The file is read through the worker's own handle.
pub(super) fn decode(mut file: &File, memory: usize, cancel: &AtomicBool) -> Result<Bitmap, String> {
    active(cancel)?;
    file.rewind().map_err(io_error)?;
    let mut reply = tempfile::tempfile().map_err(io_error)?;
    let mut command = worker_command()?;
    command
        .stdin(Stdio::from(file.try_clone().map_err(io_error)?))
        .stdout(Stdio::from(reply.try_clone().map_err(io_error)?))
        .stderr(Stdio::null());
    let until = Instant::now() + TIMEOUT;
    // Dropping the child on any early return ends its whole job.
    let mut child = OwnedChild::spawn_limited(&mut command, memory).map_err(io_error)?;
    let status = loop {
        if let Some(status) = child.0.try_wait().map_err(io_error)? {
            break status;
        }
        active(cancel)?;
        if Instant::now() >= until {
            return Err("WebP decoding timed out".into());
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    if !status.success() {
        return Err(format!("WebP decoder stopped or reached its memory limit ({status})"));
    }
    let mut data = Vec::new();
    reply.rewind().map_err(io_error)?;
    reply.take(MAX_REPLY).read_to_end(&mut data).map_err(io_error)?;
    parse(&data)
}

fn worker_command() -> Result<Command, String> {
    let exe = std::env::current_exe().map_err(io_error)?;
    let mut command = Command::new(&exe);
    command
        .current_dir(exe.parent().ok_or("Missing program folder")?)
        .env_clear();
    for key in ["SystemRoot", "WINDIR", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    #[cfg(not(test))]
    command.arg(FLAG);
    // The test program has no main of ours; one of its tests stands in for it.
    #[cfg(test)]
    command
        .args(["--exact", super::tests::WORKER, "--nocapture"])
        .env(super::tests::WORKER_ENV, "1");
    Ok(command)
}

fn parse(data: &[u8]) -> Result<Bitmap, String> {
    let invalid = || "Invalid reply from the WebP decoder".to_string();
    let start = data
        .windows(REPLY.len())
        .position(|part| part == REPLY)
        .ok_or_else(invalid)?;
    let (width, rest) = number(&data[start + REPLY.len()..]).ok_or_else(invalid)?;
    let (height, rest) = number(rest).ok_or_else(invalid)?;
    if width == 0 {
        // A zero width marks an error, its length in place of the height.
        let text = rest.get(..height as usize).ok_or_else(invalid)?;
        return Err(String::from_utf8_lossy(text).into_owned());
    }
    if height == 0 || width.max(height) > MAX_EDGE {
        return Err(invalid());
    }
    let pixels = rest.get(..width as usize * height as usize * 4).ok_or_else(invalid)?;
    Ok(Bitmap {
        width,
        height,
        data: pixels.to_vec(),
    })
}

fn number(data: &[u8]) -> Option<(u32, &[u8])> {
    let (value, rest) = data.split_first_chunk()?;
    Some((u32::from_le_bytes(*value), rest))
}

/// Private entry point, for `preview_worker`, before the program opens anything. Returns at once in every
/// other process.
pub(crate) fn worker() {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new(FLAG)) {
        serve();
    }
}

pub(super) fn serve() -> ! {
    std::process::exit(i32::from(answer().is_err()))
}

fn answer() -> std::io::Result<()> {
    let input = File::from(std::io::stdin().as_handle().try_clone_to_owned()?);
    let mut output = File::from(std::io::stdout().as_handle().try_clone_to_owned()?);
    let (width, height, data) = match picture(input) {
        Ok(bitmap) => (bitmap.width, bitmap.height, bitmap.data),
        Err(error) => (0, error.len() as u32, error.into_bytes()),
    };
    output.write_all(&[REPLY, &width.to_le_bytes(), &height.to_le_bytes()].concat())?;
    output.write_all(&data)
}

fn picture(file: File) -> Result<Bitmap, String> {
    let mut decoder = image_webp::WebPDecoder::new(BufReader::new(file)).map_err(|e| e.to_string())?;
    let (width, height) = decoder.dimensions();
    check_size(width, height)?;
    let size = decoder.output_buffer_size().ok_or("Image is too large")?;
    let channels = if decoder.has_alpha() { 4 } else { 3 };
    let mut pixels = vec![0; size];
    decoder.read_image(&mut pixels).map_err(|e| e.to_string())?;
    let mut reducer = Reducer::new(width, height, MAX_EDGE);
    let mut row = Vec::with_capacity(width as usize * 4);
    for line in pixels.chunks_exact(width as usize * channels) {
        row.clear();
        for px in line.chunks_exact(channels) {
            row.extend([px[2], px[1], px[0], px.get(3).copied().unwrap_or(255)]);
        }
        reducer.push(&row);
    }
    Ok(reducer.output)
}

use super::*;
use std::sync::atomic::Ordering;

const GIF: &str = "R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7";
pub(super) const WORKER: &str = "files::resource_image::tests::webp_worker";
pub(super) const WORKER_ENV: &str = "REFRAME_TEST_IMAGE_WORKER";
const WEBP: &str = "UklGRhoAAABXRUJQVlA4TA0AAAAvAAAAEAcQERGIiP4HAA==";

fn preview(data: &[u8], provider: &str, budget: usize) -> Result<(String, Vec<u8>), String> {
    let block = project(data, provider, budget, &AtomicBool::new(false))?;
    assert_eq!(block["type"], "image");
    assert_eq!(block["source"]["type"], "base64");
    let mime = block["source"]["media_type"].as_str().unwrap().to_string();
    let data = STANDARD.decode(block["source"]["data"].as_str().unwrap()).unwrap();
    assert_eq!(image_type(&data), Some(mime.as_str()));
    assert!(data.len() <= budget);
    Ok((mime, data))
}

/// Pseudo-random opaque pixels: neither PNG nor JPEG can make them small.
fn noise(width: u32, height: u32) -> Bitmap {
    let mut seed = 1u32;
    let data = (0..width * height)
        .flat_map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let [b, g, r, _] = seed.to_le_bytes();
            [b, g, r, 255]
        })
        .collect();
    Bitmap { width, height, data }
}

fn plain(width: u32, height: u32, pixel: [u8; 4]) -> Bitmap {
    let data = pixel.repeat((width * height) as usize);
    Bitmap { width, height, data }
}

fn png(bitmap: &Bitmap) -> Vec<u8> {
    let limit = bitmap.data.len() * 2 + 4096;
    wic::Codec::new()
        .unwrap()
        .png(bitmap, limit, &AtomicBool::new(false))
        .unwrap()
        .unwrap()
}

fn webp(width: u32, height: u32, rgba: [u8; 4], lossy: bool) -> Vec<u8> {
    use image_webp::{ColorType, EncoderParams, WebPEncoder};
    let opaque = rgba[3] == 255;
    let (color, pixel) = if opaque {
        (ColorType::Rgb8, &rgba[..3])
    } else {
        (ColorType::Rgba8, &rgba[..])
    };
    let mut params = EncoderParams::default();
    params.use_lossy = lossy;
    let mut data = Vec::new();
    let mut encoder = WebPEncoder::new(&mut data);
    encoder.set_params(params);
    encoder
        .encode(&pixel.repeat((width * height) as usize), width, height, color)
        .unwrap();
    data
}

fn decoded_size(data: &[u8], mime: &str) -> (u32, u32) {
    let (file, _) = spool(data, MAX_SOURCE, &AtomicBool::new(false)).unwrap();
    let codec = wic::Codec::new().unwrap();
    let frame = codec.open(&file, mime).unwrap();
    (frame.width, frame.height)
}

#[test]
fn images_within_limits_keep_their_exact_bytes() {
    let picture = png(&plain(3, 2, [10, 20, 30, 128]));
    let photo = jpeg(&noise(40, 30), 80).unwrap();
    let gif = STANDARD.decode(GIF).unwrap();
    for (data, mime) in [(picture, "image/png"), (photo, "image/jpeg"), (gif, "image/gif")] {
        assert_eq!(preview(&data, "anthropic", MAX_IMAGE).unwrap(), (mime.into(), data));
    }
}

#[test]
fn gemini_receives_gif_as_png() {
    let gif = STANDARD.decode(GIF).unwrap();
    let (mime, data) = preview(&gif, "gemini", MAX_IMAGE).unwrap();
    assert_eq!((mime.as_str(), decoded_size(&data, "image/png")), ("image/png", (1, 1)));
}

/// Not a check: `webp::decode` starts this test program again to run only this, as its worker.
#[test]
fn webp_worker() {
    if std::env::var_os(WORKER_ENV).is_some() {
        webp::serve();
    }
}

#[test]
fn webp_within_limits_keeps_its_exact_bytes() {
    let data = STANDARD.decode(WEBP).unwrap();
    assert_eq!(
        preview(&data, "gemini", MAX_IMAGE).unwrap(),
        ("image/webp".into(), data)
    );
}

#[test]
fn large_webp_is_downsampled_with_its_colours_and_transparency() {
    for (lossy, alpha) in [(false, 255), (false, 128), (true, 255), (true, 128)] {
        let source = webp(3000, 1500, [40, 20, 200, alpha], lossy);
        let (mime, data) = preview(&source, "openai", MAX_IMAGE).unwrap();
        assert_eq!((mime.as_str(), decoded_size(&data, &mime)), ("image/png", (1568, 784)));
        let (file, _) = spool(&data[..], MAX_SOURCE, &AtomicBool::new(false)).unwrap();
        let codec = wic::Codec::new().unwrap();
        let mut row = vec![0; 1568 * 4];
        codec.open(&file, &mime).unwrap().read(400, 1, &mut row).unwrap();
        let slack = if lossy { 12 } else { 0 };
        for (found, expected) in row[..3].iter().zip([200u8, 20, 40]) {
            assert!(found.abs_diff(expected) <= slack, "{lossy} {alpha}: {:?}", &row[..4]);
        }
        assert_eq!(row[3], alpha);
    }
}

#[test]
fn webp_decoder_cannot_exceed_its_memory_limit() {
    let source = webp(4000, 4000, [1, 2, 3, 128], false);
    let cancel = AtomicBool::new(false);
    let (file, _) = spool(&source[..], MAX_SOURCE, &cancel).unwrap();
    // The pixels alone take 64 MB.
    let error = webp::decode(&file, 48 << 20, &cancel).err().unwrap();
    assert!(error.contains("memory limit"), "{error}");
    let bitmap = webp::decode(&file, webp::MEMORY, &cancel).unwrap();
    assert_eq!((bitmap.width, bitmap.height), (1568, 1568));
}

#[test]
fn large_dimensions_are_downsampled_without_changing_shape_or_format() {
    let photo = jpeg(&plain(3000, 1500, [0, 0, 200, 255]), 80).unwrap();
    let (mime, data) = preview(&photo, "openai", MAX_IMAGE).unwrap();
    assert_eq!((mime.as_str(), decoded_size(&data, &mime)), ("image/jpeg", (1568, 784)));
    let picture = png(&plain(100, 2000, [0, 0, 0, 0]));
    let (mime, data) = preview(&picture, "openai", MAX_IMAGE).unwrap();
    assert_eq!((mime.as_str(), decoded_size(&data, &mime)), ("image/png", (78, 1568)));
}

#[test]
fn images_over_the_remaining_budget_are_compressed_or_refused() {
    let picture = png(&noise(1200, 900));
    assert!(picture.len() > MAX_IMAGE);
    assert_eq!(preview(&picture, "anthropic", MAX_IMAGE).unwrap().0, "image/jpeg");
    assert!(preview(&picture, "anthropic", 1000)
        .unwrap_err()
        .contains("does not fit"));
    assert!(preview(&picture, "anthropic", 0).is_err());
}

#[test]
fn malformed_truncated_and_oversized_sources_are_refused() {
    let picture = png(&noise(64, 64));
    let mut damaged = picture.clone();
    let middle = damaged.len() / 2;
    let pixels = damaged.windows(4).position(|name| name == b"IDAT").unwrap() + 4;
    damaged[pixels..pixels + 2].fill(0xff);
    let mut bomb = picture.clone();
    bomb[16..24].copy_from_slice(&[0, 0, 0xff, 0xff, 0, 0, 0xff, 0xff]);
    let mut short = STANDARD.decode(WEBP).unwrap();
    short.truncate(30);
    // Everything after the size: an impossible colour cache.
    let mut broken = webp(64, 64, [1, 2, 3, 255], false);
    broken[25..].fill(0xff);
    let cases: [(&[u8], &str); 9] = [
        (b"", "empty"),
        (b"not an image", "Expected"),
        (b"\x89PNG\r\n\x1a\n", "Malformed"),
        (b"\xff\xd8\xff\xe0 no image", "codec"),
        (&picture[..middle], "Truncated"),
        (&short, "Truncated"),
        (&broken, "color cache"),
        (&damaged, "codec"),
        (&bomb, "limited to"),
    ];
    for (data, reason) in cases {
        let error = preview(data, "anthropic", MAX_IMAGE).unwrap_err();
        assert!(error.contains(reason), "{reason}: {error}");
    }
    assert!(spool(&[0; 9][..], 8, &AtomicBool::new(false)).is_err());
}

#[test]
fn cancellation_while_receiving_stops_the_projection() {
    struct Cancelling<'a>(&'a AtomicBool);
    impl Read for Cancelling<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            self.0.store(true, Ordering::Release);
            buffer.fill(0);
            Ok(buffer.len())
        }
    }
    let cancel = AtomicBool::new(false);
    assert_eq!(
        project(Cancelling(&cancel), "openai", MAX_IMAGE, &cancel).unwrap_err(),
        "Cancelled"
    );
}

#[test]
fn hidden_colours_do_not_bleed_into_downsampled_edges() {
    let source = Bitmap {
        width: 2,
        height: 2,
        data: [[0, 0, 255, 0], [200, 100, 50, 255]].concat().repeat(2),
    };
    assert_eq!(reduce(&source, 1).data, [200, 100, 50, 128]);
}

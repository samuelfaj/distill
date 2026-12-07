// Modified for Distill by Samuel Fajreldines, 2026.
//! Image inspection for hero screenshots (upstream `lib/image.mjs`).

use std::collections::HashMap;
use std::fs;
use std::io::Cursor;
use std::path::Path;

use serde_json::{Map, Value, json};

/// The smallest side a hero must have.
pub const MIN_SIDE: u32 = 200;
/// The share of one color that makes an image look blank.
pub const BLANK_SHARE: f64 = 0.99;

const SAMPLE_BUDGET: u64 = 60_000;
const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

fn info(
    kind: Option<&str>,
    width: Option<u32>,
    height: Option<u32>,
    problems: Vec<String>,
) -> Map<String, Value> {
    let mut map = Map::new();
    map.insert("type".to_owned(), kind.map_or(Value::Null, Value::from));
    if let Some(width) = width {
        map.insert("width".to_owned(), Value::from(width));
    }
    if let Some(height) = height {
        map.insert("height".to_owned(), Value::from(height));
    }
    map.insert(
        "problems".to_owned(),
        Value::Array(problems.into_iter().map(Value::String).collect()),
    );
    map
}

struct Chunk<'a> {
    kind: String,
    data: &'a [u8],
}

fn read_u32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn read_u32_le(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn read_u16_be(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn read_u16_le(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn chunks_of(buffer: &[u8]) -> Vec<Chunk<'_>> {
    let mut chunks = Vec::new();
    let mut offset = 8;
    while offset + 12 <= buffer.len() {
        let Some(length) = read_u32(buffer, offset) else {
            break;
        };
        let length = length as usize;
        let kind = String::from_utf8_lossy(&buffer[offset + 4..offset + 8]).into_owned();
        let end = offset + 8 + length;
        if end + 4 > buffer.len() {
            break;
        }
        chunks.push(Chunk {
            kind,
            data: &buffer[offset + 8..end],
        });
        offset = end + 4;
        if chunks.last().is_some_and(|chunk| chunk.kind == "IEND") {
            break;
        }
    }
    chunks
}

struct Decoded {
    width: u32,
    height: u32,
    channels: Option<u8>,
    pixels: Option<Vec<u8>>,
    problem: Option<&'static str>,
}

fn decode_png(buffer: &[u8]) -> Decoded {
    let chunks = chunks_of(buffer);
    let Some(header) = chunks.iter().find(|chunk| chunk.kind == "IHDR") else {
        return Decoded {
            width: 0,
            height: 0,
            channels: None,
            pixels: None,
            problem: Some("has no PNG header"),
        };
    };
    if header.data.len() < 13 {
        return Decoded {
            width: 0,
            height: 0,
            channels: None,
            pixels: None,
            problem: Some("has no PNG header"),
        };
    }
    let width = u32::from_be_bytes(header.data[0..4].try_into().expect("four bytes"));
    let height = u32::from_be_bytes(header.data[4..8].try_into().expect("four bytes"));
    let depth = header.data[8];
    let color_type = header.data[9];
    let interlaced = header.data[12] == 1;
    let mut decoded = Decoded {
        width,
        height,
        channels: None,
        pixels: None,
        problem: None,
    };
    if !chunks.iter().any(|chunk| chunk.kind == "IEND") {
        decoded.problem = Some("is cut off before the end of the file");
        return decoded;
    }
    let channels = match color_type {
        0 => Some(1),
        2 => Some(3),
        4 => Some(2),
        6 => Some(4),
        _ => None,
    };
    if depth != 8 || interlaced || channels.is_none() {
        // Upstream inflates the pixel data before it gives up on a format it
        // cannot unfilter, so a damaged IDAT still shows as damaged.
        if !idat_inflates(&chunks) {
            decoded.problem = Some("has damaged pixel data");
        }
        return decoded;
    }
    let channels = channels.expect("checked");
    let pixels = decode_png_pixels(buffer, width, height);
    match pixels {
        Ok(pixels) if pixels.len() == width as usize * channels as usize * height as usize => {
            decoded.channels = Some(channels);
            decoded.pixels = Some(pixels);
        }
        _ => decoded.problem = Some("has damaged pixel data"),
    }
    decoded
}

/// Whether the concatenated IDAT chunks are one readable zlib stream.
fn idat_inflates(chunks: &[Chunk<'_>]) -> bool {
    let data: Vec<u8> = chunks
        .iter()
        .filter(|chunk| chunk.kind == "IDAT")
        .flat_map(|chunk| chunk.data.iter().copied())
        .collect();
    let mut decoder = flate2::read::ZlibDecoder::new(Cursor::new(data));
    std::io::copy(&mut decoder, &mut std::io::sink()).is_ok()
}

fn decode_png_pixels(buffer: &[u8], width: u32, height: u32) -> Result<Vec<u8>, ()> {
    use ::image::ImageDecoder as _;
    use ::image::codecs::png::PngDecoder;
    let decoder = PngDecoder::new(Cursor::new(buffer)).map_err(|_| ())?;
    let (decoded_width, decoded_height) = decoder.dimensions();
    if decoded_width != width || decoded_height != height {
        return Err(());
    }
    // A crafted IHDR can name a size that would allocate until the process
    // dies; upstream fails such a file as "has damaged pixel data".
    const MAX_PIXEL_BYTES: u64 = 512 * 1024 * 1024;
    let total = decoder.total_bytes();
    if total > MAX_PIXEL_BYTES {
        return Err(());
    }
    let mut pixels = vec![0; total as usize];
    decoder.read_image(&mut pixels).map_err(|_| ())?;
    Ok(pixels)
}

fn dominant_share(pixels: &[u8], channels: usize, width: u32, height: u32) -> f64 {
    let total = width as u64 * height as u64;
    if total == 0 || channels == 0 {
        return 0.0;
    }
    let step = (total / SAMPLE_BUDGET).max(1);
    let mut counts: HashMap<u32, u64> = HashMap::new();
    let mut sampled = 0u64;
    let mut index = 0u64;
    while index < total {
        let at = index as usize * channels;
        let key = match channels {
            1 => u32::from(pixels[at]),
            2 => u32::from(u16::from_be_bytes([pixels[at], pixels[at + 1]])),
            3 => u32::from_be_bytes([0, pixels[at], pixels[at + 1], pixels[at + 2]]),
            4 => u32::from_be_bytes([pixels[at], pixels[at + 1], pixels[at + 2], pixels[at + 3]]),
            _ => 0,
        };
        *counts.entry(key).or_default() += 1;
        sampled += 1;
        index += step;
    }
    let best = counts.values().copied().max().unwrap_or(0);
    best as f64 / sampled as f64
}

fn inspect_png(buffer: &[u8]) -> Map<String, Value> {
    let decoded = decode_png(buffer);
    let no_header = decoded.problem == Some("has no PNG header");
    let mut map = info(
        Some("png"),
        (!no_header).then_some(decoded.width),
        (!no_header).then_some(decoded.height),
        Vec::new(),
    );
    if let Some(problem) = decoded.problem {
        map.insert("problems".to_owned(), json!([problem]));
        return map;
    }
    if let (Some(pixels), Some(channels)) = (&decoded.pixels, decoded.channels) {
        let share = dominant_share(pixels, channels as usize, decoded.width, decoded.height);
        map.insert("dominantShare".to_owned(), Value::from(share));
    }
    map
}

fn inspect_jpeg(buffer: &[u8]) -> Map<String, Value> {
    let mut offset = 2;
    while offset + 9 < buffer.len() {
        if buffer[offset] != 0xff {
            return info(
                Some("jpeg"),
                None,
                None,
                vec!["has a damaged JPEG header".to_owned()],
            );
        }
        let marker = buffer[offset + 1];
        let Some(length) = read_u16_be(buffer, offset + 2) else {
            break;
        };
        let frame = (0xc0..=0xcf).contains(&marker) && ![0xc4, 0xc8, 0xcc].contains(&marker);
        if frame {
            let height = read_u16_be(buffer, offset + 5).unwrap_or(0) as u32;
            let width = read_u16_be(buffer, offset + 7).unwrap_or(0) as u32;
            return info(Some("jpeg"), Some(width), Some(height), Vec::new());
        }
        offset += 2 + length as usize;
    }
    info(
        Some("jpeg"),
        None,
        None,
        vec!["has no JPEG frame header".to_owned()],
    )
}

fn inspect_webp(buffer: &[u8]) -> Map<String, Value> {
    let kind = String::from_utf8_lossy(&buffer[12..16]).into_owned();
    let mut problems = Vec::new();
    let mut width = None;
    let mut height = None;
    if kind == "VP8 " && buffer.len() >= 30 {
        width = read_u16_le(buffer, 26).map(|value| (value & 0x3fff) as u32);
        height = read_u16_le(buffer, 28).map(|value| (value & 0x3fff) as u32);
    } else if kind == "VP8L" && buffer.len() >= 25 {
        if let Some(bits) = read_u32_le(buffer, 21) {
            width = Some((bits & 0x3fff) + 1);
            height = Some(((bits >> 14) & 0x3fff) + 1);
        }
    } else if kind == "VP8X" && buffer.len() >= 30 {
        width = Some(u32::from_le_bytes([buffer[24], buffer[25], buffer[26], 0]) + 1);
        height = Some(u32::from_le_bytes([buffer[27], buffer[28], buffer[29], 0]) + 1);
    } else {
        problems.push("has no WebP frame header".to_owned());
    }
    // Upstream builds the object as type, problems, then width and height.
    let mut map = Map::new();
    map.insert("type".to_owned(), Value::from("webp"));
    map.insert(
        "problems".to_owned(),
        Value::Array(problems.into_iter().map(Value::String).collect()),
    );
    if let Some(width) = width {
        map.insert("width".to_owned(), Value::from(width));
    }
    if let Some(height) = height {
        map.insert("height".to_owned(), Value::from(height));
    }
    map
}

fn inspect_gif(buffer: &[u8]) -> Map<String, Value> {
    let width = read_u16_le(buffer, 6).map(u32::from);
    let height = read_u16_le(buffer, 8).map(u32::from);
    info(Some("gif"), width, height, Vec::new())
}

/// What a file is and what is wrong with it, in the shape `finish` reads:
/// `type`, `width`, `height`, `problems` and, for a PNG it could read, `dominantShare`.
pub fn inspect_image(path: &Path) -> Value {
    let Ok(buffer) = fs::read(path) else {
        return Value::Object(info(None, None, None, vec!["cannot be read".to_owned()]));
    };
    if buffer.len() < 30 {
        return Value::Object(info(
            None,
            None,
            None,
            vec!["is too small to be an image".to_owned()],
        ));
    }
    let mut map = if buffer.starts_with(PNG_SIGNATURE) {
        inspect_png(&buffer)
    } else if buffer[0] == 0xff && buffer[1] == 0xd8 {
        inspect_jpeg(&buffer)
    } else if &buffer[0..4] == b"RIFF" && &buffer[8..12] == b"WEBP" {
        inspect_webp(&buffer)
    } else if &buffer[0..3] == b"GIF" {
        inspect_gif(&buffer)
    } else {
        return Value::Object(info(
            None,
            None,
            None,
            vec!["is not a PNG, JPEG, WebP or GIF image".to_owned()],
        ));
    };
    let width = map
        .get("width")
        .and_then(Value::as_u64)
        .map(|value| value as u32);
    let height = map
        .get("height")
        .and_then(Value::as_u64)
        .map(|value| value as u32);
    if let (Some(width), Some(height)) = (width, height)
        && (width < MIN_SIDE || height < MIN_SIDE)
    {
        problems(&mut map).push(Value::String(format!(
            "is only {width} by {height} pixels. A hero is a real screenshot, at least {MIN_SIDE} by {MIN_SIDE}"
        )));
    }
    let share = map.get("dominantShare").and_then(Value::as_f64);
    if share.is_some_and(|share| share >= BLANK_SHARE) {
        let percent = (share.unwrap_or_default() * 100.0).round() as i64;
        problems(&mut map).push(Value::String(format!(
            "looks blank, {percent}% of it is one color. The page was probably not up when it was taken"
        )));
    }
    Value::Object(map)
}

fn problems(map: &mut Map<String, Value>) -> &mut Vec<Value> {
    if !map.get("problems").is_some_and(Value::is_array) {
        map.insert("problems".to_owned(), Value::Array(Vec::new()));
    }
    map.get_mut("problems")
        .and_then(Value::as_array_mut)
        .expect("an array")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    fn save(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
        let file = dir.join(name);
        fs::write(&file, bytes).expect("write");
        file
    }

    fn encode_png(width: u32, height: u32, pixel: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
        use ::image::ImageEncoder as _;
        let mut bytes = vec![0; width as usize * height as usize * 4];
        for y in 0..height {
            for x in 0..width {
                let at = (y as usize * width as usize + x as usize) * 4;
                bytes[at..at + 4].copy_from_slice(&pixel(x, y));
            }
        }
        let mut out = Vec::new();
        ::image::codecs::png::PngEncoder::new(&mut out)
            .write_image(&bytes, width, height, ::image::ExtendedColorType::Rgba8)
            .expect("encode");
        out
    }

    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = 0xffff_ffffu32;
        for &byte in bytes {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xedb8_8320 & mask);
            }
        }
        !crc
    }

    fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = (data.len() as u32).to_be_bytes().to_vec();
        out.extend(kind);
        out.extend(data);
        let mut checked = kind.to_vec();
        checked.extend(data);
        out.extend(crc32(&checked).to_be_bytes());
        out
    }

    fn huge_png() -> Vec<u8> {
        let mut header = Vec::new();
        header.extend(0x7fff_ffffu32.to_be_bytes());
        header.extend(0x7fff_ffffu32.to_be_bytes());
        header.extend([8, 6, 0, 0, 0]);
        let mut bytes = PNG_SIGNATURE.to_vec();
        bytes.extend(png_chunk(b"IHDR", &header));
        bytes.extend(png_chunk(b"IDAT", &[]));
        bytes.extend(png_chunk(b"IEND", &[]));
        bytes
    }

    #[test]
    fn a_huge_header_is_damaged_pixel_data_instead_of_an_allocation_panic() {
        let temp = tempfile::tempdir().expect("tempdir");
        let file = save(temp.path(), "huge.png", &huge_png());
        let image = inspect_image(&file);
        assert!(
            image["problems"]
                .as_array()
                .expect("problems")
                .iter()
                .any(|problem| problem.as_str() == Some("has damaged pixel data")),
            "{image}"
        );
    }

    fn corrupt_idat_png(depth: u8, color_type: u8) -> Vec<u8> {
        let mut header = Vec::new();
        header.extend(300u32.to_be_bytes());
        header.extend(300u32.to_be_bytes());
        header.extend([depth, color_type, 0, 0, 0]);
        let mut bytes = PNG_SIGNATURE.to_vec();
        bytes.extend(png_chunk(b"IHDR", &header));
        bytes.extend(png_chunk(b"IDAT", b"not a zlib stream"));
        bytes.extend(png_chunk(b"IEND", &[]));
        bytes
    }

    #[test]
    fn a_palette_or_16_bit_png_with_damaged_pixel_data_is_refused() {
        let temp = tempfile::tempdir().expect("tempdir");
        for (name, depth, color_type) in [("palette.png", 8, 3), ("wide.png", 16, 0)] {
            let file = save(temp.path(), name, &corrupt_idat_png(depth, color_type));
            let image = inspect_image(&file);
            assert!(
                image["problems"]
                    .as_array()
                    .expect("problems")
                    .iter()
                    .any(|problem| problem.as_str() == Some("has damaged pixel data")),
                "{name}: {image}"
            );
        }
    }

    #[test]
    fn a_real_screenshot_is_accepted_with_its_size() {
        let temp = tempfile::tempdir().expect("tempdir");
        let file = save(
            temp.path(),
            "real.png",
            &encode_png(400, 300, |x, y| {
                [(x * 5) as u8, (y * 9) as u8, (x * y) as u8, 255]
            }),
        );
        let image = inspect_image(&file);
        assert_eq!(image["problems"], json!([]));
        assert_eq!(image["type"], json!("png"));
        assert_eq!(image["width"], json!(400));
        assert_eq!(image["height"], json!(300));
        assert!(image["dominantShare"].as_f64().unwrap() < 0.1);
    }

    #[test]
    fn a_page_that_was_never_up_shows_as_a_blank_image() {
        let temp = tempfile::tempdir().expect("tempdir");
        let file = save(
            temp.path(),
            "blank.png",
            &encode_png(400, 300, |_, _| [255, 255, 255, 255]),
        );
        let image = inspect_image(&file);
        assert!(
            image["problems"][0]
                .as_str()
                .unwrap()
                .contains("looks blank")
        );
    }

    #[test]
    fn a_text_file_a_tiny_image_a_cut_off_file_and_a_missing_file_are_refused() {
        let temp = tempfile::tempdir().expect("tempdir");
        let text = save(
            temp.path(),
            "hosts.png",
            b"127.0.0.1 localhost\n".repeat(5).as_slice(),
        );
        assert!(
            inspect_image(&text)["problems"][0]
                .as_str()
                .unwrap()
                .contains("is not a PNG, JPEG, WebP or GIF image")
        );
        let tiny = save(
            temp.path(),
            "tiny.png",
            &encode_png(8, 8, |_, _| [0, 0, 0, 255]),
        );
        assert!(
            inspect_image(&tiny)["problems"]
                .as_array()
                .unwrap()
                .iter()
                .any(|problem| problem.as_str().unwrap().contains("is only 8 by 8 pixels"))
        );
        let whole = encode_png(300, 300, |x, y| [(x * 5) as u8, (y * 9) as u8, 7, 255]);
        let cut = save(temp.path(), "cut.png", &whole[..whole.len() - 40]);
        assert!(
            inspect_image(&cut)["problems"]
                .as_array()
                .unwrap()
                .iter()
                .any(|problem| problem.as_str().unwrap().contains("cut off"))
        );
        assert!(
            inspect_image(&temp.path().join("nothing.png"))["problems"][0]
                .as_str()
                .unwrap()
                .contains("cannot be read")
        );
    }

    #[test]
    fn jpeg_and_gif_headers_give_their_size_without_a_decoder() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut jpeg = vec![0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10];
        jpeg.extend(std::iter::repeat_n(0, 14));
        jpeg.extend([0xff, 0xc0, 0x00, 0x11, 0x08, 0x02, 0x58, 0x01, 0x90, 0x03]);
        jpeg.extend(std::iter::repeat_n(0, 30));
        let file = save(temp.path(), "photo.jpg", &jpeg);
        let image = inspect_image(&file);
        assert_eq!(format!("{}x{}", image["width"], image["height"]), "400x600");
        assert_eq!(image["problems"], json!([]));

        let mut gif = b"GIF89a".to_vec();
        gif.extend([0x90, 0x01, 0x2c, 0x01]);
        gif.extend(std::iter::repeat_n(0, 30));
        let file = save(temp.path(), "loop.gif", &gif);
        assert_eq!(inspect_image(&file)["width"], json!(400));
    }
}

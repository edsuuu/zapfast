//! Turns a picture into a WhatsApp sticker: a square crop scaled to 512
//! pixels, encoded as a still WebP under WhatsApp's 100 KB limit, with the
//! chosen emojis in its metadata.

use crate::model::StickerCrop;

/// WhatsApp's sticker side, in pixels.
pub const SIDE: u32 = 512;
/// WhatsApp rejects still stickers larger than this.
const LIMIT: usize = 100 * 1024;

/// A picture's size and whether it has any transparent pixel.
pub fn inspect(bytes: &[u8]) -> Result<(u32, u32, bool), String> {
    let picture = image::load_from_memory(bytes)
        .map_err(|error| format!("This picture could not be read: {error}"))?;
    let transparent =
        picture.color().has_alpha() && picture.to_rgba8().pixels().any(|pixel| pixel[3] < 255);
    Ok((picture.width(), picture.height(), transparent))
}

/// Makes the sticker. Without `transparent`, see-through areas become white.
pub fn make(
    bytes: &[u8],
    crop: StickerCrop,
    transparent: bool,
    emojis: &[String],
) -> Result<Vec<u8>, String> {
    let picture = image::load_from_memory(bytes)
        .map_err(|error| format!("This picture could not be read: {error}"))?
        .to_rgba8();
    let crop = crop.clamped(picture.width(), picture.height());
    let square =
        image::imageops::crop_imm(&picture, crop.x, crop.y, crop.side, crop.side).to_image();
    let mut sticker =
        image::imageops::resize(&square, SIDE, SIDE, image::imageops::FilterType::Lanczos3);
    if !transparent {
        for pixel in sticker.pixels_mut() {
            let alpha = f32::from(pixel[3]) / 255.0;
            for channel in 0..3 {
                pixel[channel] =
                    (f32::from(pixel[channel]) * alpha + 255.0 * (1.0 - alpha)).round() as u8;
            }
            pixel[3] = 255;
        }
    }
    let webp = encode(&sticker)?;
    let info = crate::sticker_meta::StickerInfo {
        pack_id: "zapfast".to_owned(),
        pack_name: "ZapFast".to_owned(),
        emojis: emojis.to_vec(),
        ..Default::default()
    };
    Ok(crate::sticker_meta::write(&webp, &info).unwrap_or(webp))
}

/// A lossy still WebP, lowering quality until it fits WhatsApp's limit.
fn encode(sticker: &image::RgbaImage) -> Result<Vec<u8>, String> {
    let mut smallest = Vec::new();
    for quality in [85.0, 70.0, 55.0, 40.0, 25.0] {
        let webp = encode_at(sticker, quality)?;
        if webp.len() <= LIMIT {
            return Ok(webp);
        }
        smallest = webp;
    }
    Ok(smallest)
}

/// One pass of libwebp's simple lossy encoder, which keeps the alpha channel.
fn encode_at(sticker: &image::RgbaImage, quality: f32) -> Result<Vec<u8>, String> {
    let (width, height) = sticker.dimensions();
    let mut output: *mut u8 = std::ptr::null_mut();
    // SAFETY: the buffer holds width * height RGBA pixels with a stride of
    // width * 4, and libwebp allocates `output`, which is copied out and
    // released with WebPFree before returning.
    let bytes = unsafe {
        let size = libwebp_sys::WebPEncodeRGBA(
            sticker.as_raw().as_ptr(),
            width as i32,
            height as i32,
            (width * 4) as i32,
            quality,
            &mut output,
        );
        if output.is_null() {
            return Err("Could not encode the sticker".to_owned());
        }
        let bytes = std::slice::from_raw_parts(output, size).to_vec();
        libwebp_sys::WebPFree(output.cast());
        bytes
    };
    if bytes.is_empty() {
        return Err("Could not encode the sticker".to_owned());
    }
    Ok(bytes)
}

/// WhatsApp rejects animated stickers larger than this.
const ANIMATED_LIMIT: usize = 500 * 1024;

/// A picture shrunk whole into the sticker square, the rest see-through, as
/// sticker bots make them: nothing of it is cropped away.
fn fit(picture: &image::RgbaImage) -> image::RgbaImage {
    let (width, height) = picture.dimensions();
    let scale = f64::from(SIDE) / f64::from(width.max(height).max(1));
    let fitted_width = ((f64::from(width) * scale).round() as u32).clamp(1, SIDE);
    let fitted_height = ((f64::from(height) * scale).round() as u32).clamp(1, SIDE);
    let resized = image::imageops::resize(
        picture,
        fitted_width,
        fitted_height,
        image::imageops::FilterType::Lanczos3,
    );
    let mut square = image::RgbaImage::new(SIDE, SIDE);
    image::imageops::overlay(
        &mut square,
        &resized,
        i64::from((SIDE - fitted_width) / 2),
        i64::from((SIDE - fitted_height) / 2),
    );
    square
}

fn with_meta(webp: Vec<u8>) -> Vec<u8> {
    let info = crate::sticker_meta::StickerInfo {
        pack_id: "zapfast".to_owned(),
        pack_name: "ZapFast".to_owned(),
        ..Default::default()
    };
    crate::sticker_meta::write(&webp, &info).unwrap_or(webp)
}

/// A still sticker of the whole picture, for the `!sticker` chat command.
pub fn fitted(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let picture = image::load_from_memory(bytes)
        .map_err(|error| format!("This picture could not be read: {error}"))?
        .to_rgba8();
    Ok(with_meta(encode(&fit(&picture))?))
}

/// How bright a pixel must get, in its brightest channel, to count as
/// picture rather than a black bar.
const BAR_LEVEL: u8 = 32;

/// The part of a video's frames inside the black bars along its edges, as
/// `(x, y, width, height)`: a row or column is a bar when, in every frame,
/// almost none of its pixels rise above [`BAR_LEVEL`]. Frames with no bars,
/// or with too little left inside them, keep their whole picture.
fn content_bounds(frames: &[&image::RgbaImage]) -> (u32, u32, u32, u32) {
    let Some(first) = frames.first() else {
        return (0, 0, 0, 0);
    };
    let (width, height) = first.dimensions();
    let mut rows = vec![0u32; height as usize];
    let mut columns = vec![0u32; width as usize];
    for frame in frames {
        if frame.dimensions() != (width, height) {
            return (0, 0, width, height);
        }
        for (x, y, pixel) in frame.enumerate_pixels() {
            let [r, g, b, a] = pixel.0;
            if a > 0 && r.max(g).max(b) > BAR_LEVEL {
                rows[y as usize] += 1;
                columns[x as usize] += 1;
            }
        }
    }
    let count = frames.len() as u32;
    // A line is picture once a few percent of it is lit in an average frame,
    // so noise or a logo's corner in a bar does not keep the bar.
    let lit = |seen: u32, length: u32| seen > count * length / 50;
    let span = |lines: &[u32], length: u32| {
        let first = lines.iter().position(|seen| lit(*seen, length))?;
        let last = lines.iter().rposition(|seen| lit(*seen, length))?;
        Some((first as u32, (last - first + 1) as u32))
    };
    match (span(&rows, width), span(&columns, height)) {
        (Some((y, inner_height)), Some((x, inner_width)))
            if inner_height * 4 >= height && inner_width * 4 >= width =>
        {
            (x, y, inner_width, inner_height)
        }
        _ => (0, 0, width, height),
    }
}

/// The middle square of `bounds` in `picture`, scaled to the sticker's side,
/// so the sticker is filled edge to edge.
fn cover(picture: &image::RgbaImage, bounds: (u32, u32, u32, u32)) -> image::RgbaImage {
    let (x, y, width, height) = bounds;
    let side = width.min(height).max(1);
    let left = x + (width - side.min(width)) / 2;
    let top = y + (height - side.min(height)) / 2;
    let square = image::imageops::crop_imm(picture, left, top, side, side).to_image();
    image::imageops::resize(&square, SIDE, SIDE, image::imageops::FilterType::Lanczos3)
}

/// An animated sticker from a video's frames and the times they show,
/// lowering quality and then frame rate until it fits WhatsApp's limit. The
/// video's black bars are cut away and the rest fills the square, as
/// WhatsApp's own sticker maker crops a video.
pub fn animated(frames: &[(std::time::Duration, image::RgbaImage)]) -> Result<Vec<u8>, String> {
    use webp_animation::prelude::*;
    if frames.is_empty() {
        return Err("The video has no frames".to_owned());
    }
    let pictures: Vec<&image::RgbaImage> = frames.iter().map(|(_, frame)| frame).collect();
    let bounds = content_bounds(&pictures);
    let squares: Vec<(i32, image::RgbaImage)> = frames
        .iter()
        .map(|(at, frame)| (at.as_millis() as i32, cover(frame, bounds)))
        .collect();
    let end = |kept: &[&(i32, image::RgbaImage)]| {
        let last = kept.last().map_or(0, |(at, _)| *at);
        let step = if kept.len() > 1 {
            (last - kept[0].0) / (kept.len() as i32 - 1)
        } else {
            100
        };
        last + step.max(40)
    };
    let mut smallest = Vec::new();
    for stride in [1usize, 2, 3, 4] {
        let kept: Vec<&(i32, image::RgbaImage)> = squares.iter().step_by(stride).collect();
        let first = kept[0].0;
        for quality in [60.0, 45.0, 30.0, 20.0] {
            let mut encoder = Encoder::new_with_options(
                (SIDE, SIDE),
                EncoderOptions {
                    encoding_config: Some(EncodingConfig {
                        quality,
                        encoding_type: EncodingType::Lossy(LossyEncodingConfig::default()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
            .map_err(|error| format!("Could not start the animated sticker: {error:?}"))?;
            for (at, frame) in &kept {
                encoder
                    .add_frame(frame.as_raw(), at - first)
                    .map_err(|error| format!("Could not encode the animated sticker: {error:?}"))?;
            }
            let webp = encoder
                .finalize(end(&kept) - first)
                .map_err(|error| format!("Could not finish the animated sticker: {error:?}"))?
                .to_vec();
            if webp.len() <= ANIMATED_LIMIT {
                return Ok(with_meta(webp));
            }
            if smallest.is_empty() || webp.len() < smallest.len() {
                smallest = webp;
            }
        }
    }
    if smallest.len() <= ANIMATED_LIMIT * 2 {
        // WhatsApp may still take it; a sticker slightly over is better than none.
        return Ok(with_meta(smallest));
    }
    Err("The video is too detailed for a sticker; try a shorter one".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(width: u32, height: u32, see_through: bool) -> Vec<u8> {
        use image::ImageEncoder;
        let picture = image::RgbaImage::from_fn(width, height, |x, _| {
            let alpha = if see_through && x < width / 2 { 0 } else { 255 };
            image::Rgba([200, (x % 256) as u8, 40, alpha])
        });
        let mut bytes = Vec::new();
        image::codecs::png::PngEncoder::new(&mut bytes)
            .write_image(&picture, width, height, image::ExtendedColorType::Rgba8)
            .expect("encodes");
        bytes
    }

    /// A frame of `width` by `height` whose picture, a bright square, fills
    /// only the rows from `top` to `bottom`, with black bars above and below.
    fn barred(width: u32, height: u32, top: u32, bottom: u32) -> image::RgbaImage {
        image::RgbaImage::from_fn(width, height, |x, y| {
            if (top..bottom).contains(&y) {
                image::Rgba([200, (x % 200) as u8 + 40, 90, 255])
            } else {
                image::Rgba([4, 6, 5, 255])
            }
        })
    }

    #[test]
    fn a_video_s_black_bars_are_cut_away_and_its_picture_fills_the_sticker() {
        // The shape of a phone video with a square clip in the middle.
        let frame = barred(464, 832, 182, 650);
        assert_eq!(content_bounds(&[&frame, &frame]), (0, 182, 464, 468));
        let filled = cover(&frame, content_bounds(&[&frame]));
        assert_eq!(filled.dimensions(), (SIDE, SIDE));
        // Every edge of the sticker is picture, none of it bar or see-through.
        for (x, y) in [
            (0, 0),
            (SIDE - 1, 0),
            (0, SIDE - 1),
            (SIDE - 1, SIDE - 1),
            (256, 4),
        ] {
            let [r, _, _, a] = filled.get_pixel(x, y).0;
            assert!(
                r > 150 && a == 255,
                "({x}, {y}) is {:?}",
                filled.get_pixel(x, y)
            );
        }
        // A tall video without bars keeps its middle square.
        let plain = barred(360, 640, 0, 640);
        assert_eq!(content_bounds(&[&plain]), (0, 0, 360, 640));
        // A dark scene is not mistaken for bars.
        let dark = barred(400, 400, 0, 0);
        assert_eq!(content_bounds(&[&dark]), (0, 0, 400, 400));
    }

    #[test]
    fn a_picture_becomes_a_still_512_pixel_sticker_with_its_emojis() {
        let source = png(800, 600, true);
        assert_eq!(inspect(&source).expect("reads"), (800, 600, true));
        let crop = StickerCrop::centered(800, 600);
        assert_eq!((crop.x, crop.y, crop.side), (100, 0, 600));
        let sticker = make(&source, crop, true, &["🎨".to_owned()]).expect("makes");
        assert!(sticker.len() <= LIMIT);
        let decoder =
            image::codecs::webp::WebPDecoder::new(std::io::Cursor::new(&sticker)).expect("webp");
        assert!(!decoder.has_animation(), "a still sticker");
        let picture = image::load_from_memory(&sticker)
            .expect("decodes")
            .to_rgba8();
        assert_eq!(picture.dimensions(), (SIDE, SIDE));
        assert!(
            picture.get_pixel(5, 256)[3] < 16,
            "the see-through half stays"
        );
        assert_eq!(crate::sticker_meta::emojis(&sticker), vec!["🎨"]);
    }

    #[test]
    fn without_transparency_the_background_turns_white() {
        let source = png(64, 64, true);
        let sticker = make(&source, StickerCrop::centered(64, 64), false, &[]).expect("makes");
        let picture = image::load_from_memory(&sticker)
            .expect("decodes")
            .to_rgba8();
        let corner = picture.get_pixel(5, 256);
        assert_eq!(corner[3], 255);
        assert!(corner[0] > 240 && corner[1] > 240 && corner[2] > 240);
        assert!(!inspect(&png(8, 8, false)).expect("reads").2);
    }

    #[test]
    fn a_whole_picture_fits_the_command_sticker_with_see_through_margins() {
        let source = png(800, 400, false);
        let sticker = fitted(&source).expect("makes");
        assert!(sticker.len() <= LIMIT);
        let picture = image::load_from_memory(&sticker)
            .expect("decodes")
            .to_rgba8();
        assert_eq!(picture.dimensions(), (SIDE, SIDE));
        assert!(
            picture.get_pixel(256, 10)[3] < 16,
            "the margin above is clear"
        );
        assert!(picture.get_pixel(256, 256)[3] > 240, "the picture is whole");
    }

    #[test]
    fn video_frames_become_an_animated_sticker_under_the_limit() {
        let frames: Vec<_> = (0..20u32)
            .map(|index| {
                (
                    std::time::Duration::from_millis(u64::from(index) * 100),
                    image::RgbaImage::from_fn(320, 240, |x, y| {
                        image::Rgba([(x + index * 10) as u8, y as u8, 90, 255])
                    }),
                )
            })
            .collect();
        let sticker = animated(&frames).expect("makes");
        assert!(sticker.len() <= ANIMATED_LIMIT);
        let decoder =
            image::codecs::webp::WebPDecoder::new(std::io::Cursor::new(&sticker)).expect("webp");
        assert!(decoder.has_animation());
        assert_eq!(image::ImageDecoder::dimensions(&decoder), (SIDE, SIDE));
    }
}

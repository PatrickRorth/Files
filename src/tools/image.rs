//! Tool 3: image converter. Converts images between PNG, JPG, WebP, BMP, GIF, ICO and TIFF, with optional resizing.

use super::jobs::{cancelled, Reporter};
use image::{imageops::FilterType, DynamicImage, ImageFormat, ImageReader, RgbImage};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Options {
    /// png, jpg, webp, bmp, gif, ico, tiff
    pub format: String,
    /// JPG quality 1–100
    #[serde(default = "default_quality")]
    pub quality: u8,
    /// "keep", "px" (longest side) or "pct"
    #[serde(default)]
    pub resize: String,
    #[serde(default)]
    pub resize_value: u32,
    /// Empty: save next to each image.
    #[serde(default)]
    pub out_dir: String,
    /// Replace an existing file with the same name instead of adding a number.
    #[serde(default)]
    pub overwrite: bool,
}

fn default_quality() -> u8 {
    85
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Converted {
    pub src: String,
    pub out: String,
    pub before: u64,
    pub after: u64,
    pub error: String,
}

fn target(fmt: &str) -> Result<(ImageFormat, &'static str), String> {
    Ok(match fmt {
        "png" => (ImageFormat::Png, "png"),
        "jpg" | "jpeg" => (ImageFormat::Jpeg, "jpg"),
        "webp" => (ImageFormat::WebP, "webp"),
        "bmp" => (ImageFormat::Bmp, "bmp"),
        "gif" => (ImageFormat::Gif, "gif"),
        "ico" => (ImageFormat::Ico, "ico"),
        "tif" | "tiff" => (ImageFormat::Tiff, "tiff"),
        _ => return Err(format!("Files can't save images as .{fmt}.")),
    })
}

/// JPG has no transparency: put transparent pixels on white instead of black.
fn flatten_white(img: &DynamicImage) -> RgbImage {
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    let mut out = RgbImage::new(w, h);
    for (x, y, p) in rgba.enumerate_pixels() {
        let a = p[3] as u32;
        let mix = |c: u8| ((c as u32 * a + 255 * (255 - a)) / 255) as u8;
        out.put_pixel(x, y, image::Rgb([mix(p[0]), mix(p[1]), mix(p[2])]));
    }
    out
}

fn resized(img: DynamicImage, opt: &Options, is_ico: bool) -> DynamicImage {
    let (w, h) = (img.width(), img.height());
    let longest = w.max(h).max(1);
    let mut want = match opt.resize.as_str() {
        "px" if opt.resize_value > 0 => opt.resize_value.min(longest),
        "pct" if opt.resize_value > 0 => ((longest as u64 * opt.resize_value.min(100) as u64) / 100).max(1) as u32,
        _ => longest,
    };
    if is_ico {
        want = want.min(256); // Icons can be at most 256 × 256
    }
    if want >= longest {
        return img;
    }
    img.resize(want, want, FilterType::Lanczos3)
}

fn convert_one(src: &str, opt: &Options) -> Result<(String, u64), String> {
    let (fmt, ext) = target(&opt.format.to_lowercase())?;
    let img = ImageReader::open(src)
        .map_err(crate::friendly)?
        .with_guessed_format()
        .map_err(crate::friendly)?
        .decode()
        .map_err(|e| format!("Couldn't read this image: {e}"))?;
    let img = resized(img, opt, fmt == ImageFormat::Ico);
    let srcp = Path::new(src);
    let dir: PathBuf = if opt.out_dir.trim().is_empty() { srcp.parent().map(Path::to_path_buf).unwrap_or_default() } else { PathBuf::from(opt.out_dir.trim()) };
    fs::create_dir_all(&dir).map_err(crate::friendly)?;
    let stem = srcp.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "image".into());
    let name = format!("{stem}.{ext}");
    let out = if opt.overwrite { dir.join(&name) } else { crate::unique_path(&dir, &name, false, false) };
    // Write next to the target first, then swap it in, so a failed save never leaves half a file.
    let tmp = dir.join(format!(".{}.files-tmp", name));
    let result = (|| -> Result<(), String> {
        let f = fs::File::create(&tmp).map_err(crate::friendly)?;
        let mut w = BufWriter::new(f);
        match fmt {
            ImageFormat::Jpeg => {
                let rgb = flatten_white(&img);
                let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut w, opt.quality.clamp(1, 100));
                rgb.write_with_encoder(enc).map_err(|e| format!("Couldn't save the JPG: {e}"))?;
            }
            ImageFormat::WebP => {
                let rgba = img.to_rgba8();
                let enc = image::codecs::webp::WebPEncoder::new_lossless(&mut w);
                rgba.write_with_encoder(enc).map_err(|e| format!("Couldn't save the WebP: {e}"))?;
            }
            ImageFormat::Gif | ImageFormat::Ico => {
                DynamicImage::ImageRgba8(img.to_rgba8()).write_to(&mut w, fmt).map_err(|e| format!("Couldn't save the image: {e}"))?;
            }
            ImageFormat::Bmp => {
                DynamicImage::ImageRgba8(img.to_rgba8()).write_to(&mut w, fmt).map_err(|e| format!("Couldn't save the image: {e}"))?;
            }
            _ => img.write_to(&mut w, fmt).map_err(|e| format!("Couldn't save the image: {e}"))?,
        }
        use std::io::Write;
        w.flush().map_err(crate::friendly)?;
        Ok(())
    })();
    if let Err(e) = result {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if out.exists() {
        fs::remove_file(&out).map_err(crate::friendly)?;
    }
    fs::rename(&tmp, &out).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        crate::friendly(e)
    })?;
    let after = fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
    Ok((out.to_string_lossy().into_owned(), after))
}

pub fn convert_all(files: &[String], opt: &Options, cancel: &AtomicBool, rep: &mut Reporter) -> Vec<Converted> {
    let total = files.len() as u64;
    let mut out = Vec::new();
    for (i, src) in files.iter().enumerate() {
        if cancelled(cancel) {
            break;
        }
        let name = Path::new(src).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        rep.report(i as u64, total, &name);
        let before = fs::metadata(src).map(|m| m.len()).unwrap_or(0);
        match convert_one(src, opt) {
            Ok((o, after)) => out.push(Converted { src: src.clone(), out: o, before, after, error: String::new() }),
            Err(e) => out.push(Converted { src: src.clone(), out: String::new(), before, after: 0, error: e }),
        }
    }
    rep.report(total, total, "Done");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opt(format: &str) -> Options {
        Options { format: format.into(), quality: 80, resize: String::new(), resize_value: 0, out_dir: String::new(), overwrite: false }
    }

    #[test]
    fn converts_between_formats() {
        let dir = std::env::temp_dir().join(format!("files-img-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let src = dir.join("pic.png");
        let mut img = image::RgbaImage::new(600, 300);
        for (x, _, p) in img.enumerate_pixels_mut() {
            *p = image::Rgba([(x % 255) as u8, 80, 160, if x < 100 { 0 } else { 255 }]);
        }
        img.save(&src).unwrap();
        let s = src.to_string_lossy().into_owned();
        let none = AtomicBool::new(false);
        for f in ["jpg", "webp", "bmp", "gif", "ico", "tiff", "png"] {
            let r = convert_all(&[s.clone()], &opt(f), &none, &mut Reporter::new(None, 0));
            assert!(r[0].error.is_empty(), "{f}: {}", r[0].error);
            let back = image::open(&r[0].out).unwrap();
            let longest = back.width().max(back.height());
            assert_eq!(longest, if f == "ico" { 256 } else { 600 }, "{f}");
        }
        // PNG→PNG without overwrite gets a numbered name
        assert!(dir.join("pic (2).png").exists());
        // Resize to 150 px on the longest side
        let mut o = opt("jpg");
        o.resize = "px".into();
        o.resize_value = 150;
        o.overwrite = true;
        let r = convert_all(&[s.clone()], &o, &none, &mut Reporter::new(None, 0));
        let back = image::open(&r[0].out).unwrap();
        assert_eq!((back.width(), back.height()), (150, 75));
        // A file that isn't an image reports an error instead of stopping the batch
        let bad = dir.join("not.png");
        fs::write(&bad, b"nope").unwrap();
        let r = convert_all(&[bad.to_string_lossy().into_owned(), s.clone()], &opt("bmp"), &none, &mut Reporter::new(None, 0));
        assert!(!r[0].error.is_empty());
        assert!(r[1].error.is_empty());
        fs::remove_dir_all(&dir).ok();
    }
}

//! 画像をパワポに貼れる形にする。
//!
//! 元の画質：JPG・PNG・GIF・BMP は中身に手を加えずに貼る。HEIC は PNG、WebP・TIFF も PNG にする。
//! 軽くする：画像は全部 JPG（画質90）・長辺1920px にする。透明な部分は背景色の上に重ねる。

use std::io::Cursor;
use std::path::Path;

use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::{DynamicImage, ImageDecoder, ImageEncoder, ImageFormat, ImageReader, Rgb, RgbImage};

use crate::scan::MediaKind;
use crate::settings::{Background, LIGHT_JPEG_QUALITY, LIGHT_LONG_EDGE, Quality};

/// パワポに入れる画像1枚分
pub struct Prepared {
    pub bytes: Vec<u8>,
    /// パワポの中でのファイルの種類（"jpeg" / "png" / "gif" / "bmp"）
    pub ext: &'static str,
    /// 画像データそのものの幅・高さ（回転前）
    pub width: u32,
    pub height: u32,
    /// まだ画像データに反映していない向き（EXIF の Orientation の番号。1 は「そのまま」）。
    /// 元の画質の JPG だけがこれを持ち、パワポ側の回転・反転で向きを起こす。
    pub exif_orientation: u8,
}

impl Prepared {
    /// 向きを起こしたあとの幅・高さ
    pub fn display_size(&self) -> (u32, u32) {
        if matches!(self.exif_orientation, 5..=8) {
            (self.height, self.width)
        } else {
            (self.width, self.height)
        }
    }
}

/// 読み込む画像の画素数の上限（これを超えると、小さなファイル1つでメモリを数GB使わされる）
pub const MAX_PIXELS: u64 = 250_000_000;

const UNREADABLE: &str = "画像として読めませんでした（壊れているか、途中までしか無いファイルです）";

fn check_pixels(w: u32, h: u32) -> Result<(), String> {
    if w as u64 * h as u64 > MAX_PIXELS {
        return Err(format!("大きすぎる画像です（{w}×{h}）。2億5千万画素までの画像を入れられます"));
    }
    Ok(())
}

pub fn prepare(path: &Path, kind: MediaKind, quality: Quality, bg: Background) -> Result<Prepared, String> {
    match kind {
        MediaKind::Heic => {
            let (img, icc) = decode_heic(path)?;
            match quality {
                Quality::Original => encode_png(&img, icc),
                Quality::Light => encode_light(img, icc, bg),
            }
        }
        MediaKind::Direct | MediaKind::Decode => {
            let bytes = std::fs::read(path).map_err(|e| format!("読めませんでした（{e}）"))?;
            let format = image::guess_format(&bytes).map_err(|_| UNREADABLE.to_string())?;
            match quality {
                Quality::Original => prepare_original(bytes, format),
                Quality::Light => {
                    let (img, icc) = decode_oriented(&bytes, format)?;
                    encode_light(img, icc, bg)
                }
            }
        }
        MediaKind::Pdf | MediaKind::Video => Err("画像ではありません".into()),
    }
}

fn prepare_original(mut bytes: Vec<u8>, format: ImageFormat) -> Result<Prepared, String> {
    let (width, height) = ImageReader::with_format(Cursor::new(&bytes), format)
        .into_dimensions()
        .map_err(|_| UNREADABLE.to_string())?;
    match format {
        ImageFormat::Jpeg => {
            // 画素には手を付けず、向きの情報だけ「そのまま」に書き換えて、向きはパワポ側で起こす。
            // こうするとパワポが EXIF を見ても見なくても、二重に回ることがない。
            let exif_orientation = take_jpeg_orientation(&mut bytes);
            Ok(Prepared { bytes, ext: "jpeg", width, height, exif_orientation })
        }
        ImageFormat::Png | ImageFormat::Gif | ImageFormat::Bmp => {
            let orientation = {
                let mut dec = ImageReader::with_format(Cursor::new(&bytes), format)
                    .into_decoder()
                    .map_err(|_| UNREADABLE.to_string())?;
                dec.orientation().unwrap_or(image::metadata::Orientation::NoTransforms)
            };
            if orientation == image::metadata::Orientation::NoTransforms {
                let ext = match format {
                    ImageFormat::Png => "png",
                    ImageFormat::Gif => "gif",
                    _ => "bmp",
                };
                Ok(Prepared { bytes, ext, width, height, exif_orientation: 1 })
            } else {
                // まれに向きの情報を持つ PNG などは、劣化しない PNG で向きを起こして作り直す
                let (img, icc) = decode_oriented(&bytes, format)?;
                encode_png(&img, icc)
            }
        }
        _ => {
            // WebP・TIFF など：PNG に作り直す（劣化なし）
            let (img, icc) = decode_oriented(&bytes, format)?;
            encode_png(&img, icc)
        }
    }
}

fn decode_oriented(bytes: &[u8], format: ImageFormat) -> Result<(DynamicImage, Option<Vec<u8>>), String> {
    let mut dec = ImageReader::with_format(Cursor::new(bytes), format)
        .into_decoder()
        .map_err(|_| UNREADABLE.to_string())?;
    let (w, h) = dec.dimensions();
    check_pixels(w, h)?;
    let icc = dec.icc_profile().ok().flatten();
    let orientation = dec.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut img = DynamicImage::from_decoder(dec).map_err(|_| UNREADABLE.to_string())?;
    img.apply_orientation(orientation);
    Ok((img, icc))
}

fn decode_heic(path: &Path) -> Result<(DynamicImage, Option<Vec<u8>>), String> {
    use libheif_rs::{ColorSpace, HeifContext, LibHeif, RgbChroma};
    const HEIC_UNREADABLE: &str = "HEICを読めませんでした（壊れているか、対応していない形式です）";
    let lib = LibHeif::new();
    // ファイルは Rust 側で読む（長いパスや変わった文字のファイル名でも読めるように）
    let bytes = std::fs::read(path).map_err(|e| format!("読めませんでした（{e}）"))?;
    let ctx = HeifContext::read_from_bytes(&bytes).map_err(|_| HEIC_UNREADABLE.to_string())?;
    let handle = ctx.primary_image_handle().map_err(|_| HEIC_UNREADABLE.to_string())?;
    check_pixels(handle.width(), handle.height())?;
    let alpha = handle.has_alpha_channel();
    let chroma = if alpha { RgbChroma::Rgba } else { RgbChroma::Rgb };
    // decode は回転・反転・切り抜きの指定も反映して返す
    let img = lib
        .decode(&handle, ColorSpace::Rgb(chroma), None)
        .map_err(|_| HEIC_UNREADABLE.to_string())?;
    let icc = handle.color_profile_raw().map(|p| p.data);
    let planes = img.planes();
    let plane = planes.interleaved.ok_or("HEICの画素を取り出せませんでした")?;
    let (w, h) = (plane.width, plane.height);
    let bpp = if alpha { 4 } else { 3 };
    let mut buf = Vec::with_capacity((w * h) as usize * bpp);
    for row in 0..h as usize {
        let start = row * plane.stride;
        buf.extend_from_slice(&plane.data[start..start + w as usize * bpp]);
    }
    let dynimg = if alpha {
        DynamicImage::ImageRgba8(image::RgbaImage::from_raw(w, h, buf).ok_or("HEICの画素の大きさが合いません")?)
    } else {
        DynamicImage::ImageRgb8(RgbImage::from_raw(w, h, buf).ok_or("HEICの画素の大きさが合いません")?)
    };
    Ok((dynimg, icc))
}

/// 色の情報（ICC）が、書き出す画像の色の種類と合っているか。
/// 合わないもの（CMYK の JPG を RGB にしたときの CMYK 用など）を付けると色が狂うので付けない。
fn icc_fits(icc: &[u8], gray: bool) -> bool {
    let want: &[u8; 4] = if gray { b"GRAY" } else { b"RGB " };
    icc.get(16..20) == Some(&want[..])
}

pub fn encode_png(img: &DynamicImage, icc: Option<Vec<u8>>) -> Result<Prepared, String> {
    let mut out = Vec::new();
    let mut enc = PngEncoder::new(&mut out);
    let gray = matches!(img.color(), image::ColorType::L8 | image::ColorType::La8);
    if let Some(icc) = icc.filter(|i| icc_fits(i, gray)) {
        // 色の情報（iPhone の Display P3 など）を残す。付けられない場合でも画像自体は作れる
        let _ = enc.set_icc_profile(icc);
    }
    let (w, h) = (img.width(), img.height());
    let color = img.color();
    // 16bit などは 8bit にそろえる（パワポで確実に表示できる形）
    let img8;
    let (data, ct) = match color {
        image::ColorType::Rgb8 | image::ColorType::Rgba8 | image::ColorType::L8 | image::ColorType::La8 => {
            (img.as_bytes(), color.into())
        }
        _ if color.has_alpha() => {
            img8 = DynamicImage::ImageRgba8(img.to_rgba8());
            (img8.as_bytes(), image::ExtendedColorType::Rgba8)
        }
        _ => {
            img8 = DynamicImage::ImageRgb8(img.to_rgb8());
            (img8.as_bytes(), image::ExtendedColorType::Rgb8)
        }
    };
    enc.write_image(data, w, h, ct).map_err(|e| format!("PNGにできませんでした（{e}）"))?;
    Ok(Prepared { bytes: out, ext: "png", width: w, height: h, exif_orientation: 1 })
}

/// 軽くする：長辺 1920px 以下・JPG 画質90。透明は背景色に重ねる。小さい画像は拡大しない。
pub fn encode_light(img: DynamicImage, icc: Option<Vec<u8>>, bg: Background) -> Result<Prepared, String> {
    let img = shrink_to(img, LIGHT_LONG_EDGE);
    let rgb = flatten(&img, bg);
    encode_jpeg(&rgb, icc)
}

pub fn shrink_to(img: DynamicImage, long_edge: u32) -> DynamicImage {
    let (w, h) = (img.width(), img.height());
    if w.max(h) <= long_edge {
        return img;
    }
    let (nw, nh) = if w >= h {
        (long_edge, ((h as u64 * long_edge as u64 + w as u64 / 2) / w as u64).max(1) as u32)
    } else {
        (((w as u64 * long_edge as u64 + h as u64 / 2) / h as u64).max(1) as u32, long_edge)
    };
    img.resize_exact(nw, nh, image::imageops::FilterType::Lanczos3)
}

pub fn flatten(img: &DynamicImage, bg: Background) -> RgbImage {
    if !img.color().has_alpha() {
        return img.to_rgb8();
    }
    let [br, bg_, bb] = bg.rgb();
    let rgba = img.to_rgba8();
    let mut out = RgbImage::new(rgba.width(), rgba.height());
    for (o, p) in out.pixels_mut().zip(rgba.pixels()) {
        let a = p[3] as u32;
        let mix = |c: u8, b: u8| ((c as u32 * a + b as u32 * (255 - a) + 127) / 255) as u8;
        *o = Rgb([mix(p[0], br), mix(p[1], bg_), mix(p[2], bb)]);
    }
    out
}

pub fn encode_jpeg(rgb: &RgbImage, icc: Option<Vec<u8>>) -> Result<Prepared, String> {
    let mut out = Vec::new();
    let mut enc = JpegEncoder::new_with_quality(&mut out, LIGHT_JPEG_QUALITY);
    if let Some(icc) = icc.filter(|i| icc_fits(i, false)) {
        let _ = enc.set_icc_profile(icc);
    }
    enc.write_image(rgb.as_raw(), rgb.width(), rgb.height(), image::ExtendedColorType::Rgb8)
        .map_err(|e| format!("JPGにできませんでした（{e}）"))?;
    Ok(Prepared { bytes: out, ext: "jpeg", width: rgb.width(), height: rgb.height(), exif_orientation: 1 })
}

/// JPEG の EXIF にある向き（Orientation）を読み取り、その場で 1（そのまま）に書き換える。
/// 画素データには触れない。見つからなければ 1 を返す。
pub fn take_jpeg_orientation(bytes: &mut [u8]) -> u8 {
    let Some((pos, big_endian)) = find_jpeg_orientation(bytes) else { return 1 };
    let v = if big_endian {
        u16::from_be_bytes([bytes[pos], bytes[pos + 1]])
    } else {
        u16::from_le_bytes([bytes[pos], bytes[pos + 1]])
    };
    if !(1..=8).contains(&v) {
        return 1;
    }
    let one = if big_endian { 1u16.to_be_bytes() } else { 1u16.to_le_bytes() };
    bytes[pos] = one[0];
    bytes[pos + 1] = one[1];
    v as u8
}

/// Orientation の値が入っている場所（バイト位置）と、ビッグエンディアンかどうか
fn find_jpeg_orientation(b: &[u8]) -> Option<(usize, bool)> {
    if b.len() < 4 || b[0] != 0xFF || b[1] != 0xD8 {
        return None;
    }
    let mut i = 2;
    while i + 4 <= b.len() {
        if b[i] != 0xFF {
            return None;
        }
        let marker = b[i + 1];
        if marker == 0xD9 || marker == 0xDA {
            return None; // 画像データの始まり（ここから先に EXIF は無い）
        }
        if (0xD0..=0xD7).contains(&marker) || marker == 0x01 || marker == 0xFF {
            i += if marker == 0xFF { 1 } else { 2 };
            continue;
        }
        let len = u16::from_be_bytes([b[i + 2], b[i + 3]]) as usize;
        let seg_start = i + 4;
        let seg_end = (i + 2 + len).min(b.len());
        if marker == 0xE1 && seg_end >= seg_start + 14 && &b[seg_start..seg_start + 6] == b"Exif\0\0" {
            let tiff = seg_start + 6;
            let big = match &b[tiff..tiff + 2] {
                b"MM" => true,
                b"II" => false,
                _ => return None,
            };
            let rd16 = |p: usize| -> Option<u16> {
                let s = b.get(p..p + 2)?;
                Some(if big { u16::from_be_bytes([s[0], s[1]]) } else { u16::from_le_bytes([s[0], s[1]]) })
            };
            let rd32 = |p: usize| -> Option<u32> {
                let s = b.get(p..p + 4)?;
                Some(if big {
                    u32::from_be_bytes([s[0], s[1], s[2], s[3]])
                } else {
                    u32::from_le_bytes([s[0], s[1], s[2], s[3]])
                })
            };
            let ifd0 = tiff + rd32(tiff + 4)? as usize;
            let count = rd16(ifd0)? as usize;
            for n in 0..count {
                let e = ifd0 + 2 + n * 12;
                if e + 12 > seg_end {
                    return None;
                }
                if rd16(e)? == 0x0112 && rd16(e + 2)? == 3 {
                    return Some((e + 8, big));
                }
            }
            return None;
        }
        i = i + 2 + len;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jpeg_with_orientation(o: u16, big: bool) -> Vec<u8> {
        let img = RgbImage::from_pixel(4, 2, Rgb([200, 10, 10]));
        let mut plain = Vec::new();
        JpegEncoder::new(&mut plain).encode_image(&img).unwrap();
        let w16 = |v: u16| if big { v.to_be_bytes() } else { v.to_le_bytes() };
        let w32 = |v: u32| if big { v.to_be_bytes() } else { v.to_le_bytes() };
        let mut tiff = Vec::new();
        tiff.extend_from_slice(if big { b"MM" } else { b"II" });
        tiff.extend_from_slice(&w16(42));
        tiff.extend_from_slice(&w32(8));
        tiff.extend_from_slice(&w16(1));
        tiff.extend_from_slice(&w16(0x0112));
        tiff.extend_from_slice(&w16(3));
        tiff.extend_from_slice(&w32(1));
        tiff.extend_from_slice(&w16(o));
        tiff.extend_from_slice(&[0, 0]);
        tiff.extend_from_slice(&w32(0));
        let mut app1 = b"Exif\0\0".to_vec();
        app1.extend_from_slice(&tiff);
        let mut out = vec![0xFF, 0xD8, 0xFF, 0xE1];
        out.extend_from_slice(&((app1.len() + 2) as u16).to_be_bytes());
        out.extend_from_slice(&app1);
        out.extend_from_slice(&plain[2..]);
        out
    }

    #[test]
    fn orientation_is_taken_and_reset() {
        for big in [true, false] {
            let mut j = jpeg_with_orientation(6, big);
            let before = j.clone();
            assert_eq!(take_jpeg_orientation(&mut j), 6);
            assert_eq!(take_jpeg_orientation(&mut j), 1);
            // 書き換わったのは2バイトだけ
            let diff = before.iter().zip(&j).filter(|(a, b)| a != b).count();
            assert_eq!(diff, 1);
            let p = prepare_original(jpeg_with_orientation(8, big), ImageFormat::Jpeg).unwrap();
            assert_eq!((p.width, p.height, p.exif_orientation), (4, 2, 8));
            assert_eq!(p.display_size(), (2, 4));
        }
    }

    #[test]
    fn icc_only_when_color_type_matches() {
        let mut rgb = vec![0u8; 128];
        rgb[16..20].copy_from_slice(b"RGB ");
        let mut cmyk = vec![0u8; 128];
        cmyk[16..20].copy_from_slice(b"CMYK");
        assert!(icc_fits(&rgb, false));
        assert!(!icc_fits(&cmyk, false));
        assert!(!icc_fits(&rgb, true));
        assert!(!icc_fits(&[0u8; 8], false));
        // CMYK 用の色の情報は、RGB の JPG に付けない
        let p = encode_jpeg(&RgbImage::new(4, 4), Some(cmyk)).unwrap();
        assert!(!p.bytes.windows(4).any(|w| w == b"CMYK"));
        let p = encode_jpeg(&RgbImage::new(4, 4), Some(rgb)).unwrap();
        assert!(p.bytes.windows(4).any(|w| w == b"RGB "));
    }

    #[test]
    fn huge_images_are_refused_before_decoding() {
        assert!(check_pixels(20_000, 12_500).is_ok());
        assert!(check_pixels(20_000, 20_000).is_err());
    }

    #[test]
    fn light_shrinks_and_flattens() {
        let img = DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(4000, 1000, image::Rgba([0, 0, 0, 0])));
        let p = encode_light(img, None, Background::White).unwrap();
        assert_eq!((p.width, p.height, p.ext), (1920, 480, "jpeg"));
        let back = image::load_from_memory(&p.bytes).unwrap().to_rgb8();
        assert!(back.get_pixel(10, 10)[0] > 245);
        // 小さい画像は拡大しない
        let small = encode_light(DynamicImage::ImageRgb8(RgbImage::new(300, 200)), None, Background::Black).unwrap();
        assert_eq!((small.width, small.height), (300, 200));
    }
}

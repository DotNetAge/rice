//! `read` 的读图分支：解码、压缩、摘要文本。

use std::io::Cursor;

use crate::base64::base64_encode;
use crate::tool::ImageData;

use super::super::limits::{IMAGE_MAX_EDGE, image_jpeg_quality};
use crate::lang::{Lang, en_plural, pick};

/// 读图结果：摘要文本 + 图片附件。
pub(super) struct ImageRead {
    pub text: String,
    pub image: ImageData,
}

const AFTER_HINT_ZH: &str = "图像本体作为视觉附件放进紧随其后的一条消息；要判断画面内容，请看那条消息里的图，不要因为这里只有元数据而认为没读到图。";
const AFTER_HINT_SHORT_ZH: &str =
    "图像本体作为视觉附件放进紧随其后的一条消息，请以那条消息里的图为准。";
const AFTER_HINT_EN: &str = "The image itself is attached as a visual part of the very next message; to judge what is on screen, look at the image in that message, and do not assume it was not read just because only metadata appears here.";
const AFTER_HINT_SHORT_EN: &str =
    "The image itself is attached as a visual part of the very next message; rely on the image in that message.";

fn after_hint(lang: Lang) -> &'static str {
    pick(lang, AFTER_HINT_ZH, AFTER_HINT_EN)
}

fn after_hint_short(lang: Lang) -> &'static str {
    pick(lang, AFTER_HINT_SHORT_ZH, AFTER_HINT_SHORT_EN)
}

/// 读一张图片：`detail` 为 `high`（缺省，压缩到长边 ≤ 512）或 `original`（原样回传）。
///
/// SVG 恒为原始字节、宽高记 0；解码失败时原样回传并注明「未能解码，按原始字节回传」。
pub(super) fn read_image(
    lang: Lang,
    name: &str,
    mime: &str,
    bytes: &[u8],
    detail: &str,
) -> ImageRead {
    let orig = bytes.len();
    let is_svg = mime == "image/svg+xml";

    if is_svg || detail == "original" {
        let (w, h) = if is_svg {
            (0, 0)
        } else {
            dimensions(bytes).unwrap_or((0, 0))
        };
        let text = if w == 0 || h == 0 {
            format!(
                "{} {after_hint_short}",
                pick(
                    lang,
                    &format!("[图片已读取：{name} (原始 {orig} 字节)]"),
                    &format!(
                        "[image read: {name} (original {orig} {})]",
                        en_plural(orig, "byte", "bytes")
                    ),
                ),
                after_hint_short = after_hint_short(lang),
            )
        } else if detail == "original" {
            format!(
                "{} {after_hint}",
                pick(
                    lang,
                    &format!(
                        "[图片已读取（原始分辨率）：{name} ({w}×{h} px, 原始 {orig} 字节)]"
                    ),
                    &format!(
                        "[image read at original resolution: {name} ({w}×{h} px, original {orig} {})]",
                        en_plural(orig, "byte", "bytes")
                    ),
                ),
                after_hint = after_hint(lang),
            )
        } else {
            format!(
                "{} {after_hint}",
                pick(
                    lang,
                    &format!("[图片已读取：{name} ({w}×{h} px, 原始 {orig} 字节)]"),
                    &format!(
                        "[image read: {name} ({w}×{h} px, original {orig} {})]",
                        en_plural(orig, "byte", "bytes")
                    ),
                ),
                after_hint = after_hint(lang),
            )
        };
        return ImageRead {
            text,
            image: ImageData {
                mime: mime.to_string(),
                data: base64_encode(bytes).into(),
            },
        };
    }

    // detail=high：解码 → 长边 ≤ 512（不放大）→ 最近邻缩放 → JPEG 质量分档
    match compress(bytes, orig as u64) {
        Ok((w, h, jpeg)) => ImageRead {
            text: format!(
                "{} {after_hint}",
                pick(
                    lang,
                    &format!(
                        "[图片已读取并压缩：{name} ({w}×{h} px, 原始 {orig} 字节, 压缩后 {} 字节)]",
                        jpeg.len()
                    ),
                    &format!(
                        "[image read and compressed: {name} ({w}×{h} px, original {orig} {}, {} after compression)]",
                        en_plural(orig, "byte", "bytes"),
                        {
                            let n = jpeg.len();
                            format!("{n} {}", en_plural(n, "byte", "bytes"))
                        }
                    ),
                ),
                after_hint = after_hint(lang),
            ),
            image: ImageData {
                mime: "image/jpeg".to_string(),
                data: base64_encode(&jpeg).into(),
            },
        },
        Err(_) => ImageRead {
            text: format!(
                "{} {} {}",
                pick(
                    lang,
                    &format!("[图片已读取：{name} (原始 {orig} 字节)]"),
                    &format!(
                        "[image read: {name} (original {orig} {})]",
                        en_plural(orig, "byte", "bytes")
                    ),
                ),
                after_hint_short(lang),
                pick(
                    lang,
                    "未能解码，按原始字节回传。",
                    "It could not be decoded, so the original bytes are returned."
                ),
            ),
            image: ImageData {
                mime: mime.to_string(),
                data: base64_encode(bytes).into(),
            },
        },
    }
}
/// 解码并压缩为 JPEG；返回原始宽高与压缩后的字节。
fn compress(bytes: &[u8], orig_len: u64) -> Result<(u32, u32, Vec<u8>), image::ImageError> {
    let img = image::load_from_memory(bytes)?;
    let (w, h) = (img.width(), img.height());
    let scaled = if w.max(h) > IMAGE_MAX_EDGE {
        let scale = f64::from(IMAGE_MAX_EDGE) / f64::from(w.max(h));
        let nw = ((f64::from(w) * scale).round() as u32).max(1);
        let nh = ((f64::from(h) * scale).round() as u32).max(1);
        img.resize_exact(nw, nh, image::imageops::FilterType::Nearest)
    } else {
        img
    };
    let rgb = scaled.to_rgb8();
    let mut buf = Vec::new();
    let mut encoder =
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, image_jpeg_quality(orig_len));
    encoder.encode(
        &rgb,
        rgb.width(),
        rgb.height(),
        image::ExtendedColorType::Rgb8,
    )?;
    Ok((w, h, buf))
}

/// 只读文件头取宽高（不解码整图）。
fn dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    reader.into_dimensions().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    /// 生成一张 `w×h` 的 PNG（纯色，便于断言尺寸）。
    fn png_bytes(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbImage::from_pixel(w, h, image::Rgb([10, 20, 30]));
        let mut buf = Vec::new();
        img.write_to(&mut Cursor::new(&mut buf), image::ImageFormat::Png)
            .unwrap();
        buf
    }

    #[test]
    fn high_detail_compresses_large_image_to_jpeg_within_edge() {
        let bytes = png_bytes(1024, 256);
        let out = read_image(Lang::Zh, "big.png", "image/png", &bytes, "high");
        assert_eq!(out.image.mime, "image/jpeg");
        assert!(
            out.text.contains("图片已读取并压缩：big.png (1024×256 px"),
            "得到 {}",
            out.text
        );
        assert!(out.text.contains(&format!("原始 {} 字节", bytes.len())));
        assert!(out.text.contains("压缩后"));
        assert!(out.text.contains("不要因为这里只有元数据而认为没读到图"));
        assert_eq!(
            out.image.data.chars().count() % 4,
            0,
            "base64 长度应为 4 的倍数"
        );
    }

    #[test]
    fn compress_scales_long_edge_to_512_without_upscaling() {
        let bytes = png_bytes(1024, 256);
        let (w, h, jpeg) = compress(&bytes, bytes.len() as u64).unwrap();
        assert_eq!((w, h), (1024, 256), "报告原始宽高");
        let decoded = image::load_from_memory(&jpeg).unwrap();
        assert_eq!(
            (decoded.width(), decoded.height()),
            (512, 128),
            "长边缩到 512"
        );

        let small = png_bytes(64, 48);
        let (_, _, jpeg) = compress(&small, small.len() as u64).unwrap();
        let decoded = image::load_from_memory(&jpeg).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (64, 48), "小图不放大");
    }

    #[test]
    fn small_image_is_not_upscaled() {
        let bytes = png_bytes(64, 48);
        let out = read_image(Lang::Zh, "small.png", "image/png", &bytes, "high");
        assert!(
            out.text.contains("(64×48 px"),
            "不放大，仍报告原始宽高: {}",
            out.text
        );
        assert_eq!(out.image.mime, "image/jpeg");
    }

    #[test]
    fn original_detail_keeps_raw_bytes_and_mime() {
        let bytes = png_bytes(100, 80);
        let out = read_image(Lang::Zh, "orig.png", "image/png", &bytes, "original");
        assert_eq!(out.image.mime, "image/png");
        assert!(
            out.text
                .contains("图片已读取（原始分辨率）：orig.png (100×80 px"),
            "得到 {}",
            out.text
        );
        assert!(!out.text.contains("压缩后"));
        assert_eq!(
            out.image.data.as_ref(),
            base64_encode(&bytes),
            "original 应原样回传原始字节"
        );
    }

    #[test]
    fn svg_is_always_original_with_zero_dims() {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"></svg>"#;
        let out = read_image(Lang::Zh, "pic.svg", "image/svg+xml", svg, "high");
        assert_eq!(out.image.mime, "image/svg+xml");
        assert!(
            out.text.contains("[图片已读取：pic.svg (原始 "),
            "得到 {}",
            out.text
        );
        assert!(out.text.contains("请以那条消息里的图为准"));
        assert_eq!(out.image.data.as_ref(), base64_encode(svg));
    }

    #[test]
    fn undecodable_image_falls_back_to_raw_bytes() {
        let garbage = b"not an image at all";
        let out = read_image(Lang::Zh, "bad.png", "image/png", garbage, "high");
        assert_eq!(out.image.mime, "image/png", "回退时用扩展名对应的 mime");
        assert!(
            out.text.contains("未能解码，按原始字节回传"),
            "得到 {}",
            out.text
        );
        assert_eq!(out.image.data.as_ref(), base64_encode(garbage));
    }

    #[test]
    fn image_data_shares_payload_via_arc() {
        let img = ImageData {
            mime: "image/png".into(),
            data: Arc::from("QUJD"),
        };
        let cloned = img.clone();
        assert!(Arc::ptr_eq(&img.data, &cloned.data));
    }
}

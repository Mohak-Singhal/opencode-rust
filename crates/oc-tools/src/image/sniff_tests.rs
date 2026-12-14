//! `tool-registry.test.ts` "repairs tool image MIME from magic bytes and omits invalid base64 or non-image payloads"
//! and `image-photon.test.ts` "rejects invalid or empty base64 as DecodeError" (v2.4.6, #69008).

use base64::Engine;
use oc_schema::ToolContent;

use super::{ImageError, encode_jpeg, normalize, normalize_content};
use crate::tool::ImageLimits;

fn jpeg() -> String {
    let pixels = image::RgbImage::from_pixel(4, 4, image::Rgb([200, 10, 10]));
    let bytes = encode_jpeg(&image::DynamicImage::ImageRgb8(pixels), 80).unwrap();
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn file(b64: &str, mime: &str, name: &str) -> ToolContent {
    ToolContent::File {
        uri: format!("data:image/png;base64,{b64}"),
        mime: mime.into(),
        name: Some(name.into()),
    }
}

#[test]
fn repairs_mislabeled_images_and_omits_invalid_or_non_image_payloads() {
    let jpeg = jpeg();
    let pdf = base64::engine::general_purpose::STANDARD.encode(b"%PDF-1.7");
    let out = normalize_content(
        vec![
            file(&jpeg, "IMAGE/PNG; charset=binary", "photo.png"),
            file("not!valid", "image/png", "bad.png"),
            file(&pdf, "image/png", "doc.png"),
        ],
        &ImageLimits::default(),
    );
    assert_eq!(
        out,
        vec![
            ToolContent::File {
                uri: format!("data:image/jpeg;base64,{jpeg}"),
                mime: "image/jpeg".into(),
                name: Some("photo.png".into()),
            },
            ToolContent::Text {
                text: "[2 images omitted: could not be decoded.]".into()
            },
        ]
    );
}

#[test]
fn rejects_invalid_or_empty_base64_as_decode_error() {
    for content in ["", "not!valid!base64"] {
        assert!(matches!(
            normalize("x.png", content, "image/png", &ImageLimits::default()),
            Err(ImageError::Decode { .. })
        ));
    }
}

//! `session-model-request.test.ts` `unsupportedParts` cases added in v2.4.6 (#68388, #68911, #69008).

use base64::Engine;
use oc_ai::media::MediaAsset;
use oc_ai::types::{ContentPart, MediaPart, Message, ToolContent, ToolResultPart, ToolResultValue};

use super::{MediaRules, unsupported_parts};

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn media(data: &str, mime: &str, name: &str) -> ContentPart {
    ContentPart::Media(MediaPart {
        media: Box::new(MediaAsset::base64(data.to_string(), mime.to_string())),
        filename: Some(name.into()),
        cache: None,
        metadata: None,
        provider_metadata: None,
    })
}

fn file(data: &str, mime: &str, name: &str) -> ToolContent {
    ToolContent::File {
        uri: format!("data:{mime};base64,{data}"),
        mime: mime.into(),
        name: Some(name.into()),
    }
}

fn tool(items: Vec<ToolContent>) -> Message {
    Message::tool(ToolResultPart {
        id: "call_1".into(),
        name: "mcp_screenshot".into(),
        namespace: None,
        result: ToolResultValue::Content(items),
        provider_executed: None,
        cache: None,
        metadata: None,
        provider_metadata: None,
    })
}

fn tool_items(message: &Message) -> &[ToolContent] {
    match &message.content[0] {
        ContentPart::ToolResult(r) => match &r.result {
            ToolResultValue::Content(items) => items,
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    }
}

fn text(value: &str) -> ContentPart {
    ContentPart::text(value)
}

fn input(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

fn pdf(name: &str) -> String {
    let path = format!(
        "{}/../oc-util/testdata/pdf/{name}.pdf",
        env!("CARGO_MANIFEST_DIR")
    );
    b64(&std::fs::read(path).unwrap())
}

#[test]
fn repairs_mismatched_image_mime_and_rejects_empty_invalid_or_unsupported_formats() {
    let jpeg = b64(&[0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10]);
    let gif = b64(b"GIF89a");
    let pdf = b64(b"%PDF-1.7");
    let mut messages = vec![
        Message::user(vec![
            media(&jpeg, "image/png", "photo.png"),
            media(&gif, "image/png", "anim.png"),
            media("", "image/png", "empty.png"),
            media("not!valid!b64", "image/png", "bad.png"),
        ]),
        tool(vec![
            file(&jpeg, "image/png", "shot.png"),
            file(&pdf, "image/png", "fake.png"),
        ]),
    ];
    let accepts = input(&["text", "image"]);
    let rules = MediaRules {
        input: &accepts,
        provider: "xai",
        protocol: None,
    };
    unsupported_parts(&mut messages, &rules);
    assert_eq!(
        messages[0].content[0],
        media(&jpeg, "image/jpeg", "photo.png")
    );
    assert_eq!(
        messages[0].content[1..],
        [
            text(
                "ERROR: Cannot read \"anim.png\" (this model does not support image/gif input). Inform the user."
            ),
            text(
                "ERROR: Cannot read \"empty.png\" (the image data is empty or not valid base64). Inform the user."
            ),
            text(
                "ERROR: Cannot read \"bad.png\" (the image data is empty or not valid base64). Inform the user."
            ),
        ]
    );
    assert_eq!(
        tool_items(&messages[1]),
        [
            file(&jpeg, "image/jpeg", "shot.png"),
            ToolContent::Text {
                text: "ERROR: Cannot read \"fake.png\" (unsupported image format: application/pdf). Inform the user."
                    .into()
            },
        ]
    );
}

#[test]
fn keeps_a_valid_bmp_on_models_that_accept_it() {
    let mut bmp = vec![0u8; 18];
    bmp[..2].copy_from_slice(b"BM");
    bmp[10..14].copy_from_slice(&54u32.to_le_bytes());
    bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
    let original = vec![Message::user(vec![media(
        &b64(&bmp),
        "image/bmp",
        "ok.bmp",
    )])];
    let mut messages = original.clone();
    let accepts = input(&["text", "image/bmp"]);
    unsupported_parts(
        &mut messages,
        &MediaRules {
            input: &accepts,
            provider: "",
            protocol: None,
        },
    );
    assert_eq!(messages, original);
}

#[test]
fn refuses_audio_and_video_on_protocols_that_cannot_carry_them() {
    let original = vec![Message::user(vec![
        media("AAAA", "audio/wav", "clip.wav"),
        media("AAAA", "video/mp4", "clip.mp4"),
    ])];
    let accepts = input(&["text", "audio", "video"]);
    for protocol in ["gemini", "google-interactions"] {
        let mut messages = original.clone();
        let rules = MediaRules {
            input: &accepts,
            provider: "google",
            protocol: Some(protocol),
        };
        unsupported_parts(&mut messages, &rules);
        assert_eq!(messages, original, "{protocol}");
    }
    let mut messages = original.clone();
    let rules = MediaRules {
        input: &accepts,
        provider: "openrouter",
        protocol: Some("openai-chat"),
    };
    unsupported_parts(&mut messages, &rules);
    assert_eq!(
        messages[0].content,
        [
            text(
                "ERROR: Cannot read \"clip.wav\" (this model does not support audio input). Inform the user."
            ),
            text(
                "ERROR: Cannot read \"clip.mp4\" (this model does not support video input). Inform the user."
            ),
        ]
    );
}

#[test]
fn replaces_pdfs_that_need_a_password_and_keeps_permissions_only_ones() {
    let owner = media(&pdf("owner-rc4"), "application/pdf", "terms.pdf");
    let mut messages = vec![
        Message::user(vec![
            media(&pdf("user-rc4"), "application/pdf", "statement.pdf"),
            owner.clone(),
        ]),
        tool(vec![file(
            &pdf("user-aes256"),
            "application/pdf",
            "payslip.pdf",
        )]),
    ];
    let accepts = input(&["text", "pdf"]);
    unsupported_parts(
        &mut messages,
        &MediaRules {
            input: &accepts,
            provider: "",
            protocol: None,
        },
    );
    assert_eq!(
        messages[0].content,
        [
            text(
                "ERROR: Cannot read \"statement.pdf\" (the PDF is password protected). Inform the user and ask for a copy without a password."
            ),
            owner,
        ]
    );
    assert_eq!(
        tool_items(&messages[1]),
        [ToolContent::Text {
            text: "ERROR: Cannot read \"payslip.pdf\" (the PDF is password protected). Inform the user and ask for a copy without a password.".into()
        }]
    );
}

#[test]
fn classifies_the_bare_type() {
    let mut messages = vec![tool(vec![ToolContent::File {
        uri: "data:application/pdf;base64,AAAA".into(),
        mime: "Application/PDF; name=a.pdf".into(),
        name: Some("a.pdf".into()),
    }])];
    let accepts = input(&["text"]);
    unsupported_parts(
        &mut messages,
        &MediaRules {
            input: &accepts,
            provider: "",
            protocol: None,
        },
    );
    assert_eq!(
        tool_items(&messages[0]),
        [ToolContent::Text {
            text: "ERROR: Cannot read \"a.pdf\" (this model does not support pdf input). Inform the user.".into()
        }]
    );
}

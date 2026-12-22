//! `tool-read.test.ts` "returns audio as native media that only reaches models accepting audio" (v2.4.6, #68388).

use base64::Engine;
use oc_schema::ToolContent;

use super::{Page, ReadOutput, read, to_model_content};

#[test]
fn reads_audio_and_video_as_media() {
    let dir = tempfile::tempdir().unwrap();
    let m4a = b"\0\0\0\x18ftypM4A \0\0\0\0M4A isom".to_vec();
    let file = dir.path().join("clip.m4a");
    std::fs::write(&file, &m4a).unwrap();
    let out = read(&file, "clip.m4a", Page::default()).unwrap();
    let ReadOutput::Media { mime, bytes, .. } = &out else {
        panic!("{out:?}");
    };
    assert_eq!((mime.as_str(), bytes), ("audio/mp4", &m4a));
    assert_eq!(
        to_model_content("clip.m4a", None, &out),
        vec![
            ToolContent::Text {
                text: "Audio read successfully: clip.m4a [audio/mp4]".into()
            },
            ToolContent::File {
                uri: format!(
                    "data:audio/mp4;base64,{}",
                    base64::engine::general_purpose::STANDARD.encode(&m4a)
                ),
                mime: "audio/mp4".into(),
                name: Some("clip.m4a".into()),
            },
        ]
    );
    let webm = b"\x1a\x45\xdf\xa3\x9f\x42\x86\x81\x01\x42\x82\x84webm\0\0".to_vec();
    let file = dir.path().join("clip.webm");
    std::fs::write(&file, &webm).unwrap();
    let out = read(&file, "clip.webm", Page::default()).unwrap();
    assert!(matches!(&out, ReadOutput::Media { mime, .. } if mime == "video/webm"));
    assert_eq!(
        to_model_content("clip.webm", None, &out)[0],
        ToolContent::Text {
            text: "Video read successfully: clip.webm [video/webm]".into()
        }
    );
}

#[test]
fn leaves_containers_outside_the_audio_video_list_binary() {
    let dir = tempfile::tempdir().unwrap();
    // Matroska is detected but is not a type Gemini documents, so it stays a binary file.
    let mkv = b"\x1a\x45\xdf\xa3\xa3\x42\x86\x81\x01\x42\x82\x88matroska\0\0".to_vec();
    let file = dir.path().join("clip.mkv");
    std::fs::write(&file, &mkv).unwrap();
    assert!(!matches!(
        read(&file, "clip.mkv", Page::default()),
        Ok(ReadOutput::Media { .. })
    ));
}

use super::*;

/// Extract one PNG frame through the terminal graphics image path used for normal attachments.
pub(in crate::app) struct DecodedVideoFrame {
    pub png: Vec<u8>,
    pub duration_ms: Option<u64>,
}

pub(in crate::app) async fn decode_video_frame(
    uri: String,
    position_ms: u64,
    directory: Option<String>,
    prefer_server: bool,
    client: Client,
    media: Arc<MediaCache>,
    probe: bool,
) -> anyhow::Result<DecodedVideoFrame> {
    use std::process::Stdio;
    use tokio::io::AsyncWriteExt;
    use tokio::process::Command;
    let source = if media_hash(&uri).is_some() {
        Some(media.read(&client, &uri).await?.as_ref().clone())
    } else {
        None
    };
    let (input, bytes) = match crate::graphics::decode::source_of(&uri) {
        crate::graphics::decode::Source::File(path) => {
            if path.exists() && !prefer_server {
                (path.to_string_lossy().to_string(), source)
            } else {
                let bytes = client
                    .fs_read(&path.to_string_lossy(), directory.as_deref())
                    .await?;
                ("pipe:0".to_string(), Some(bytes))
            }
        }
        crate::graphics::decode::Source::Bytes(bytes) => ("pipe:0".to_string(), Some(bytes)),
        crate::graphics::decode::Source::Media(_) => ("pipe:0".to_string(), source),
        crate::graphics::decode::Source::Remote(url) => {
            let response = reqwest::get(url).await?.error_for_status()?;
            ("pipe:0".to_string(), Some(response.bytes().await?.to_vec()))
        }
        crate::graphics::decode::Source::Invalid => anyhow::bail!("Unsupported video source"),
    };
    let duration_ms = if probe {
        probe_video_duration(&input, bytes.as_deref()).await
    } else {
        None
    };
    let mut command = Command::new("ffmpeg");
    command
        .args(["-hide_banner", "-loglevel", "error", "-ss"])
        .arg(format!("{:.3}", position_ms as f64 / 1000.0))
        .args([
            "-i",
            &input,
            "-frames:v",
            "1",
            "-f",
            "image2pipe",
            "-vcodec",
            "png",
            "pipe:1",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if input == "pipe:0" {
        command.stdin(Stdio::piped());
    } else {
        command.stdin(Stdio::null());
    }
    let mut child = command.spawn()?;
    if let Some(bytes) = bytes
        && let Some(mut stdin) = child.stdin.take()
    {
        stdin.write_all(&bytes).await?;
    }
    let output = tokio::time::timeout(std::time::Duration::from_secs(3), child.wait_with_output())
        .await
        .map_err(|_| anyhow::anyhow!("ffmpeg frame extraction timed out"))??;
    if !output.status.success() || output.stdout.is_empty() {
        anyhow::bail!("ffmpeg could not decode a frame");
    }
    Ok(DecodedVideoFrame {
        png: output.stdout,
        duration_ms,
    })
}

pub(in crate::app) async fn probe_video_duration(input: &str, bytes: Option<&[u8]>) -> Option<u64> {
    use std::process::Stdio;
    use tokio::io::AsyncWriteExt;
    use tokio::process::Command;
    let mut command = Command::new("ffprobe");
    command
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "default=noprint_wrappers=1:nokey=1",
            input,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if input == "pipe:0" {
        command.stdin(Stdio::piped());
    } else {
        command.stdin(Stdio::null());
    }
    let mut child = command.spawn().ok()?;
    if let (Some(bytes), Some(mut stdin)) = (bytes, child.stdin.take())
        && stdin.write_all(bytes).await.is_err()
    {
        return None;
    }
    let output = tokio::time::timeout(std::time::Duration::from_secs(2), child.wait_with_output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let seconds = std::str::from_utf8(&output.stdout)
        .ok()?
        .trim()
        .parse::<f64>()
        .ok()?;
    (seconds.is_finite() && seconds >= 0.0).then_some((seconds * 1000.0).round() as u64)
}

/// The PiP's width and video rows for a screen and a video's aspect: a third of the width
/// within 24 to 48 cells (upstream cli-rs `media::pip::size`, mirrored verbatim).
pub(in crate::app) fn pip_size(screen: (u16, u16), aspect: f64, cell_aspect: f64) -> (u16, u16) {
    let width = screen
        .0
        .min(24)
        .max(((f64::from(screen.0) / 3.0).round() as u16).min(48));
    let rows = (f64::from(width) / (aspect * cell_aspect))
        .round()
        .min(f64::from(screen.1 / 2))
        .max(2.0);
    (width, rows as u16)
}

/// The PiP's place: until dragged, at the right above the prompt; always inside the screen
/// (upstream cli-rs `media::pip::place`, mirrored verbatim; `size` is the video rows only,
/// and the bottom clamp reserves the 2 chrome rows below the stage).
pub(in crate::app) fn pip_place(
    screen: (u16, u16),
    size: (u16, u16),
    moved: Option<(i32, i32)>,
) -> (u16, u16) {
    let (width, height) = (i32::from(screen.0), i32::from(screen.1));
    let (pip, video) = (i32::from(size.0), i32::from(size.1));
    let (left, top) = moved.unwrap_or((width - pip - 2, height - video - 10));
    let left = left.min(width - pip).max(0);
    let top = top.min(height - video - 2).max(0);
    (left as u16, top as u16)
}

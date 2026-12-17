use super::*;

impl App {
    /// `imageAttachments`: the prompt's inline images, deduplicated like `deduplicatePromptImages`, with their
    /// mentions.
    pub fn prompt_images(&self) -> Vec<(String, Option<String>)> {
        prompt_images(&self.editor.info().files)
    }

    /// Prompt attachments supported by the viewer, with video kinds retained for hidden `media:` URIs.
    pub fn prompt_media(&self) -> Vec<(String, Option<String>, bool)> {
        self.editor
            .info()
            .files
            .iter()
            .filter_map(|file| {
                let uri = file.get("uri")?.as_str()?;
                let mime = file.get("mime").and_then(Value::as_str);
                let name = file.get("name").and_then(Value::as_str);
                let kind = super::super::media::media_kind(mime, name)?;
                Some((
                    uri.to_string(),
                    file.get("mention")
                        .and_then(|m| m.get("text"))
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    kind == super::super::media::MediaKind::Video,
                ))
            })
            .collect()
    }

    /// `dialog.replace(() => <DialogImagePreview images initial />)`.
    pub fn open_image_preview(
        &mut self,
        uris: Vec<String>,
        mentions: Vec<Option<String>>,
        initial: usize,
    ) {
        if uris.is_empty() {
            return;
        }
        let mut d = Dialog::new(
            PREVIEW_PURPOSE,
            Body::Image(Box::new(ImagePreview::new(uris, mentions, initial))),
        );
        d.size = Size::XLarge;
        d.centered = true;
        self.open_dialog(d);
    }

    /// `prompt.images.view`: the preview of the prompt's images, from the first.
    pub(in crate::app) fn view_prompt_images(&mut self) -> bool {
        let media = self.prompt_media();
        if media.is_empty() {
            return false;
        }
        if media.iter().any(|(_, _, video)| *video) {
            let items = media
                .into_iter()
                .enumerate()
                .map(|(index, (uri, _, video))| super::super::media::MediaItem {
                    id: format!("prompt:{index}"),
                    kind: if video {
                        super::super::media::MediaKind::Video
                    } else {
                        super::super::media::MediaKind::Image
                    },
                    mime: String::new(),
                    uri,
                    name: None,
                    path: None,
                    source: None,
                    directory: None,
                })
                .collect();
            let mut dialog = Dialog::new(
                "prompt-media",
                Body::Media(Box::new(super::super::media::MediaViewer::new(items, 0))),
            );
            dialog.size = Size::Large;
            self.open_dialog(dialog);
        } else {
            let (uris, mentions) = media
                .into_iter()
                .map(|(uri, mention, _)| (uri, mention))
                .unzip();
            self.open_image_preview(uris, mentions, 0);
        }
        true
    }
}

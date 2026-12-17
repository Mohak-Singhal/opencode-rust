use super::*;

impl App {
    pub(in crate::app) fn media_pip_command(&mut self, id: &str) -> bool {
        match id {
            "media.pip.toggle" => {
                let Some(viewer) = self.pip_media.as_mut() else {
                    return false;
                };
                viewer.toggle_play();
            }
            "media.pip.close" => {
                if self.pip_media.take().is_none() {
                    return false;
                }
            }
            "media.pip.expand" => {
                let Some(pip) = self.pip_media.take() else {
                    return false;
                };
                let Some(item) = pip.items.get(pip.index).cloned() else {
                    return false;
                };
                let mut viewer = super::super::media::MediaViewer::new(vec![item], 0);
                viewer.position_ms = pip.position_ms;
                viewer.playing = pip.playing;
                viewer.volume = pip.volume;
                viewer.muted = pip.muted;
                viewer.looping = pip.looping;
                viewer.zoom = pip.zoom;
                viewer.view_mode = pip.view_mode;
                let mut dialog = Dialog::new("session-media", Body::Media(Box::new(viewer)));
                dialog.size = Size::Large;
                self.open_dialog(dialog);
            }
            "media.pip.move.left"
            | "media.pip.move.right"
            | "media.pip.move.up"
            | "media.pip.move.down" => {
                let Some(viewer) = self.pip_media.as_mut() else {
                    return false;
                };
                let (dx, dy) = match id {
                    "media.pip.move.left" => (-2, 0),
                    "media.pip.move.right" => (2, 0),
                    "media.pip.move.up" => (0, -1),
                    _ => (0, 1),
                };
                viewer.move_pip(dx, dy);
            }
            _ => return false,
        }
        self.dirty = true;
        true
    }
}

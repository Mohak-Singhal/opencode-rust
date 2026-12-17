use super::super::{MediaItem, MediaKind};
use super::*;

fn image(id: &str) -> MediaItem {
    MediaItem {
        id: id.into(),
        kind: MediaKind::Image,
        mime: "image/png".into(),
        uri: id.into(),
        name: None,
        path: None,
        source: None,
        directory: None,
    }
}

#[test]
fn window_keeps_its_place_among_the_groups() {
    let live = |id: &str| (id.to_owned(), vec![image(id)]);
    let groups = [("msg_1".to_owned(), Some(vec![image("msg_1")]))];
    let items = arrange(
        &groups,
        Some("msg_3"),
        None,
        &[],
        &[live("msg_4"), live("msg_3")],
    );
    assert_eq!(
        items.into_iter().map(|item| item.id).collect::<Vec<_>>(),
        ["msg_1", "msg_3", "msg_4"]
    );
}

#[test]
fn revert_hides_by_position() {
    for (boundary, end, shown) in [
        ("msg_1", false, &["msg_5"][..]),
        ("gone", false, &[]),
        ("gone", true, &["msg_9", "msg_1", "msg_5"]),
    ] {
        let (mut revert, mut kept) = (
            Revert {
                boundary: Some(boundary.into()),
                held: Vec::new(),
            },
            Vec::new(),
        );
        ["msg_9", "msg_1", "msg_5"]
            .iter()
            .for_each(|id| revert.feed(((*id).into(), None), &mut kept));
        if end {
            revert.end(&mut kept);
        }
        assert_eq!(
            kept.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(),
            shown
        );
    }
}

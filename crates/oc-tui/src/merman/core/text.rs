//! Port of upstream `core/text.ts`.
pub use super::text_lines::{
    DiagramTextLine, DiagramTextRun, parse_diagram_text_lines, split_diagram_lines,
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiagramTextBoxSize {
    pub width: i32,
    pub height: i32,
    pub lines: Vec<String>,
}

pub fn diagram_text_width(value: &str) -> i32 {
    UnicodeWidthStr::width(value) as i32
}
pub const DIAGRAM_LABEL_PADDING_X: i32 = 1;

pub fn pad_diagram_label_line(value: &str) -> String {
    let p = " ".repeat(DIAGRAM_LABEL_PADDING_X as usize);
    format!("{p}{value}{p}")
}
pub fn measure_diagram_label_width(value: &str, measure: fn(&str) -> i32) -> i32 {
    split_diagram_lines(value)
        .iter()
        .map(|l| measure(l) + DIAGRAM_LABEL_PADDING_X * 2)
        .max()
        .unwrap_or(0)
}
pub fn diagram_text_graphemes(value: &str) -> Vec<String> {
    value.graphemes(true).map(|g| g.to_string()).collect()
}

pub fn measure_diagram_text_box(
    value: &str,
    padding_x: i32,
    padding_y: i32,
    min_inner_width: Option<i32>,
) -> DiagramTextBoxSize {
    let lines = split_diagram_lines(value);
    let inner = lines
        .iter()
        .map(|l| diagram_text_width(l))
        .max()
        .unwrap_or(0)
        .max(min_inner_width.unwrap_or(1));
    DiagramTextBoxSize {
        width: inner + padding_x * 2,
        height: lines.len() as i32 + padding_y * 2,
        lines,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn splits_br() {
        assert_eq!(
            split_diagram_lines("one<br/> two <br>three"),
            vec!["one", "two", "three"]
        );
    }
    #[test]
    fn extracts_italic() {
        let lines = parse_diagram_text_lines("plain <i>italic</i><br/><em>again</em>");
        assert_eq!(lines[0].text, "plain italic");
        assert_eq!(
            lines[0].runs,
            vec![
                DiagramTextRun {
                    text: "plain ".into(),
                    italic: false,
                    bold: false
                },
                DiagramTextRun {
                    text: "italic".into(),
                    italic: true,
                    bold: false
                }
            ]
        );
        assert_eq!(
            lines[1].runs,
            vec![DiagramTextRun {
                text: "again".into(),
                italic: true,
                bold: false
            }]
        );
    }
    #[test]
    fn extracts_bold_nested() {
        let lines = parse_diagram_text_lines("<b>Service A</b> and <strong><i>both</i></STRONG>");
        assert_eq!(lines[0].text, "Service A and both");
        assert_eq!(
            lines[0].runs,
            vec![
                DiagramTextRun {
                    text: "Service A".into(),
                    italic: false,
                    bold: true
                },
                DiagramTextRun {
                    text: " and ".into(),
                    italic: false,
                    bold: false
                },
                DiagramTextRun {
                    text: "both".into(),
                    italic: true,
                    bold: true
                }
            ]
        );
    }
    #[test]
    fn measures_box() {
        let s = measure_diagram_text_box("wide<br/>x", 2, 1, None);
        assert_eq!((s.width, s.height), (8, 4));
        assert_eq!(s.lines, vec!["wide", "x"]);
    }
    #[test]
    fn measures_width() {
        assert_eq!(diagram_text_width("abc"), 3);
    }
}

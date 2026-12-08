//! Port of upstream `core/canvas.ts`.
use super::text::{diagram_text_graphemes, diagram_text_width};
use std::fmt;

pub const MAX_DIAGRAM_CELLS: i64 = 250_000;
pub type MeasureFn = fn(&str) -> i32;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiagramCanvasCell<Style, Metadata> {
    pub char: String,
    pub style: Option<Style>,
    pub metadata: Metadata,
}
impl<Style, Metadata: Default> DiagramCanvasCell<Style, Metadata> {
    pub fn empty() -> Self {
        Self {
            char: " ".to_string(),
            style: None,
            metadata: Metadata::default(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct DiagramCanvasRun<Style, Metadata> {
    pub text: String,
    pub style: Option<Style>,
    pub cell: DiagramCanvasCell<Style, Metadata>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct DiagramCanvasTextOptions {
    pub trim_top: bool,
    pub trim_bottom: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiagramCanvasTextSize {
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiagramCanvasSizeError {
    Negative { width: i32, height: i32 },
    TooLarge { width: i32, height: i32 },
}
impl fmt::Display for DiagramCanvasSizeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Negative { width, height } => write!(
                f,
                "Diagram canvas dimensions must be non-negative safe integers, received {width}x{height}"
            ),
            Self::TooLarge { width, height } => write!(
                f,
                "Diagram canvas {width}x{height} exceeds the {MAX_DIAGRAM_CELLS} cell limit"
            ),
        }
    }
}
impl std::error::Error for DiagramCanvasSizeError {}

pub type MergeCellFn<Style, Metadata> = Box<
    dyn Fn(
        &DiagramCanvasCell<Style, Metadata>,
        &DiagramCanvasCell<Style, Metadata>,
    ) -> DiagramCanvasCell<Style, Metadata>,
>;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RunKeyMode {
    StyleOnly,
    Keyed,
}

pub struct DiagramCanvas<Style, Metadata>
where
    Style: Clone + PartialEq,
    Metadata: Clone + Default + PartialEq,
{
    pub width: i32,
    pub height: i32,
    cells: Vec<Vec<DiagramCanvasCell<Style, Metadata>>>,
    measure: MeasureFn,
    is_default_measure: bool,
    merge_cell: Option<MergeCellFn<Style, Metadata>>,
    row_ends: Vec<usize>,
}

impl<Style: Clone + PartialEq, Metadata: Clone + Default + PartialEq>
    DiagramCanvas<Style, Metadata>
{
    pub fn new(width: i32, height: i32) -> Result<Self, DiagramCanvasSizeError> {
        Self::with_options(width, height, None, None)
    }
    pub fn with_measure(
        width: i32,
        height: i32,
        m: MeasureFn,
    ) -> Result<Self, DiagramCanvasSizeError> {
        Self::with_options(width, height, Some(m), None)
    }
    pub fn with_merge(
        width: i32,
        height: i32,
        f: MergeCellFn<Style, Metadata>,
    ) -> Result<Self, DiagramCanvasSizeError> {
        Self::with_options(width, height, None, Some(f))
    }
    pub fn with_options(
        width: i32,
        height: i32,
        measure: Option<MeasureFn>,
        merge_cell: Option<MergeCellFn<Style, Metadata>>,
    ) -> Result<Self, DiagramCanvasSizeError> {
        if width < 0 || height < 0 {
            return Err(DiagramCanvasSizeError::Negative { width, height });
        }
        if width as i64 * height as i64 > MAX_DIAGRAM_CELLS {
            return Err(DiagramCanvasSizeError::TooLarge { width, height });
        }
        let is_default = measure.is_none();
        let cells = (0..height)
            .map(|_| (0..width).map(|_| DiagramCanvasCell::empty()).collect())
            .collect();
        Ok(Self {
            width,
            height,
            cells,
            measure: measure.unwrap_or(diagram_text_width),
            is_default_measure: is_default,
            merge_cell,
            row_ends: vec![0; height as usize],
        })
    }
    pub fn rows(&self) -> &[Vec<DiagramCanvasCell<Style, Metadata>>] {
        &self.cells
    }
    fn row_text(&self, row: &[DiagramCanvasCell<Style, Metadata>], row_end: usize) -> String {
        row[..row_end].iter().map(|c| c.char.as_str()).collect()
    }
    fn text_row_range(&self, trim_top: bool, trim_bottom: bool) -> (usize, usize) {
        let (mut start, mut end) = (0usize, self.cells.len());
        if trim_top {
            while start < end && self.row_ends[start] == 0 {
                start += 1;
            }
        }
        if trim_bottom {
            while end > start && self.row_ends[end - 1] == 0 {
                end -= 1;
            }
        }
        (start, end)
    }
    pub fn set_cell(&mut self, x: i32, y: i32, ch: &str, style: Option<Style>, md: Metadata) {
        self.write_cell(x, y, ch, style, md, true);
    }
    pub fn replace_cell(&mut self, x: i32, y: i32, ch: &str, style: Option<Style>, md: Metadata) {
        self.write_cell(x, y, ch, style, md, false);
    }
    fn write_cell(
        &mut self,
        x: i32,
        y: i32,
        ch: &str,
        style: Option<Style>,
        md: Metadata,
        merge: bool,
    ) {
        if y < 0 || y >= self.height || x < 0 || x >= self.width {
            return;
        }
        let (xu, yu) = (x as usize, y as usize);
        let incoming = DiagramCanvasCell {
            char: ch.to_string(),
            style,
            metadata: md,
        };
        let cell = if merge {
            match &self.merge_cell {
                Some(f) => f(&self.cells[yu][xu], &incoming),
                None => incoming,
            }
        } else {
            incoming
        };
        let is_space = cell.char == " ";
        self.cells[yu][xu] = cell;
        if !is_space {
            if xu + 1 > self.row_ends[yu] {
                self.row_ends[yu] = xu + 1;
            }
        } else if self.row_ends[yu] == xu + 1 {
            let mut end = xu;
            while end > 0 && self.cells[yu][end - 1].char == " " {
                end -= 1;
            }
            self.row_ends[yu] = end;
        }
    }
    pub fn get_cell(&self, x: i32, y: i32) -> Option<&DiagramCanvasCell<Style, Metadata>> {
        if x < 0 || y < 0 {
            return None;
        }
        self.cells.get(y as usize).and_then(|r| r.get(x as usize))
    }
    pub fn set_text<F: Fn(i32, i32) -> Metadata>(
        &mut self,
        x: i32,
        y: i32,
        text: &str,
        style: Option<Style>,
        md_at: F,
    ) {
        if self.is_default_measure && text.bytes().all(|b| (0x20..=0x7e).contains(&b)) {
            for (i, b) in text.bytes().enumerate() {
                let cx = x + i as i32;
                self.set_cell(cx, y, &(b as char).to_string(), style.clone(), md_at(cx, y));
            }
            return;
        }
        let mut offset = 0i32;
        for g in diagram_text_graphemes(text) {
            let w = (self.measure)(&g).max(1);
            if x + offset < 0 || x + offset + w > self.width {
                offset += w;
                continue;
            }
            self.set_cell(x + offset, y, &g, style.clone(), md_at(x + offset, y));
            for c in 1..w {
                self.set_cell(
                    x + offset + c,
                    y,
                    "",
                    style.clone(),
                    md_at(x + offset + c, y),
                );
            }
            offset += w;
        }
    }
    pub fn set_text_meta(
        &mut self,
        x: i32,
        y: i32,
        text: &str,
        style: Option<Style>,
        md: Metadata,
    ) {
        self.set_text(x, y, text, style, |_, _| md.clone());
    }
    pub fn to_string_with(&self, o: DiagramCanvasTextOptions) -> String {
        let (s, e) = self.text_row_range(o.trim_top, o.trim_bottom);
        (s..e)
            .map(|i| self.row_text(&self.cells[i], self.row_ends[i]))
            .collect::<Vec<_>>()
            .join("\n")
    }
    pub fn to_string_default(&self) -> String {
        self.to_string_with(DiagramCanvasTextOptions::default())
    }
    pub fn get_text_size(&self, o: DiagramCanvasTextOptions) -> DiagramCanvasTextSize {
        let (s, e) = self.text_row_range(o.trim_top, o.trim_bottom);
        let mut w = 0i32;
        for i in s..e {
            if self.row_ends[i] > 0 {
                w = w.max((self.measure)(
                    &self.row_text(&self.cells[i], self.row_ends[i]),
                ));
            }
        }
        DiagramCanvasTextSize {
            width: w,
            height: (e - s) as i32,
        }
    }
    pub fn get_text_height(&self, o: DiagramCanvasTextOptions) -> i32 {
        let (s, e) = self.text_row_range(o.trim_top, o.trim_bottom);
        (e - s) as i32
    }
    pub fn for_each_run<F: FnMut(DiagramCanvasRun<Style, Metadata>), G: FnMut()>(
        &self,
        mut on_run: F,
        mut on_end: G,
        o: DiagramCanvasTextOptions,
    ) {
        self.for_each_run_keyed::<String, _, _>(
            |_| None,
            &mut on_run,
            &mut on_end,
            RunKeyMode::StyleOnly,
            o,
        );
    }
    pub fn for_each_run_keyed<
        K: PartialEq,
        F: FnMut(DiagramCanvasRun<Style, Metadata>),
        G: FnMut(),
    >(
        &self,
        key_fn: impl Fn(&DiagramCanvasCell<Style, Metadata>) -> Option<K>,
        on_run: &mut F,
        on_end: &mut G,
        mode: RunKeyMode,
        o: DiagramCanvasTextOptions,
    ) {
        let (start, end) = self.text_row_range(o.trim_top, o.trim_bottom);
        for row_index in start..end {
            let row = &self.cells[row_index];
            let mut row_end = self.row_ends[row_index];
            while row_end < row.len() && row[row_end].style.is_some() {
                row_end += 1;
            }
            let mut current: Option<DiagramCanvasCell<Style, Metadata>> = None;
            let mut current_key: Option<K> = None;
            let mut text = String::new();
            for x in 0..row_end {
                let cell = &row[x];
                let nk = key_fn(cell);
                let same = match &current {
                    None => false,
                    Some(c) => match mode {
                        RunKeyMode::StyleOnly => c.style == cell.style,
                        RunKeyMode::Keyed => current_key == nk,
                    },
                };
                if !same {
                    if !text.is_empty() {
                        if let Some(c) = &current {
                            on_run(DiagramCanvasRun {
                                text: std::mem::take(&mut text),
                                style: c.style.clone(),
                                cell: c.clone(),
                            });
                        }
                    }
                    current = Some(cell.clone());
                    current_key = nk;
                }
                text.push_str(&cell.char);
            }
            if !text.is_empty() {
                if let Some(c) = &current {
                    on_run(DiagramCanvasRun {
                        text,
                        style: c.style.clone(),
                        cell: c.clone(),
                    });
                }
            }
            if row_index + 1 < end {
                on_end();
            }
        }
    }
}
impl<Style: Clone + PartialEq, Metadata: Clone + Default + PartialEq> fmt::Display
    for DiagramCanvas<Style, Metadata>
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.to_string_default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[derive(Clone, Debug, Default, PartialEq)]
    struct E;
    #[test]
    fn rejects() {
        assert!(DiagramCanvas::<String, E>::new(1000, 251).is_err());
        assert!(DiagramCanvas::<String, E>::new(-1, 10).is_err());
        assert!(DiagramCanvas::<String, E>::new(10, -1).is_err());
    }
    #[test]
    fn writes() {
        let mut c = DiagramCanvas::<String, E>::new(5, 2).unwrap();
        c.set_cell(0, 0, "A", Some("label".into()), E);
        c.set_cell(9, 0, "X", Some("label".into()), E);
        c.set_text_meta(2, 1, "hey", Some("label".into()), E);
        assert_eq!(c.to_string_default(), "A\n  hey");
    }
    #[test]
    fn widths() {
        let mut c = DiagramCanvas::<String, E>::new(5, 1).unwrap();
        c.set_text_meta(0, 0, "a界b", Some("label".into()), E);
        assert_eq!(c.to_string_default(), "a界b");
        assert_eq!(diagram_text_width(&c.to_string_default()), 4);
        let mut cl = DiagramCanvas::<String, E>::new(1, 1).unwrap();
        cl.set_text_meta(0, 0, "界", Some("label".into()), E);
        assert_eq!(cl.to_string_default(), "");
    }
    #[test]
    fn custom_measure() {
        fn m2(_: &str) -> i32 {
            2
        }
        let mut c = DiagramCanvas::<String, E>::with_measure(5, 1, m2).unwrap();
        c.set_text_meta(0, 0, "ab", Some("label".into()), E);
        assert_eq!(c.get_cell(2, 0).unwrap().char, "b");
    }
    #[test]
    fn graphemes() {
        let mut c = DiagramCanvas::<String, E>::new(4, 1).unwrap();
        c.set_text_meta(0, 0, "e\u{301}x", Some("label".into()), E);
        assert_eq!(c.to_string_default(), "e\u{301}x");
        assert_eq!(diagram_text_width(&c.to_string_default()), 2);
    }
    #[test]
    fn merge_fn() {
        let mut c = DiagramCanvas::<&str, E>::with_merge(
            3,
            1,
            Box::new(|e, i| {
                let mut n = i.clone();
                if e.char == "─" && i.char == "│" {
                    n.char = "┼".into();
                }
                n
            }),
        )
        .unwrap();
        c.set_cell(1, 0, "─", Some("line"), E);
        c.set_cell(1, 0, "│", Some("line"), E);
        assert_eq!(c.to_string_default(), " ┼");
        c.replace_cell(1, 0, "│", Some("line"), E);
        assert_eq!(c.to_string_default(), " │");
    }
    #[derive(Clone, Debug, Default, PartialEq)]
    struct Meta {
        state_id: Option<String>,
    }
    #[test]
    fn runs_keyed() {
        let mut c = DiagramCanvas::<&str, Meta>::new(4, 1).unwrap();
        c.set_text_meta(
            0,
            0,
            "AB",
            Some("state"),
            Meta {
                state_id: Some("A".into()),
            },
        );
        c.set_text_meta(
            2,
            0,
            "CD",
            Some("state"),
            Meta {
                state_id: Some("B".into()),
            },
        );
        let runs = Vec::new();
        let runs = std::cell::RefCell::new(runs);
        c.for_each_run_keyed(
            |cell| Some(format!("{:?}:{:?}", cell.style, cell.metadata.state_id)),
            &mut |r| {
                runs.borrow_mut().push(format!(
                    "{}:{:?}:{}",
                    r.text,
                    r.style,
                    r.cell.metadata.state_id.as_deref().unwrap_or("")
                ))
            },
            &mut || runs.borrow_mut().push("newline".into()),
            RunKeyMode::Keyed,
            DiagramCanvasTextOptions::default(),
        );
        assert_eq!(
            runs.into_inner(),
            vec!["AB:Some(\"state\"):A", "CD:Some(\"state\"):B"]
        );
    }
    #[test]
    fn trailing_padding_runs() {
        let mut c = DiagramCanvas::<&str, E>::new(8, 1).unwrap();
        c.set_text_meta(1, 0, " start ", Some("label"), E);
        let mut runs = Vec::new();
        c.for_each_run(
            |r| runs.push(r.text),
            || {},
            DiagramCanvasTextOptions::default(),
        );
        assert_eq!(c.to_string_default(), "  start");
        assert_eq!(runs, vec![" ", " start "]);
    }
    #[test]
    fn trims() {
        let mut c = DiagramCanvas::<&str, E>::new(3, 3).unwrap();
        c.set_text_meta(0, 0, "top", Some("label"), E);
        assert_eq!(c.to_string_default(), "top\n\n");
        assert_eq!(
            c.to_string_with(DiagramCanvasTextOptions {
                trim_top: false,
                trim_bottom: true
            }),
            "top"
        );
        assert_eq!(
            c.get_text_size(DiagramCanvasTextOptions::default()),
            DiagramCanvasTextSize {
                width: 3,
                height: 3
            }
        );
        let mut c2 = DiagramCanvas::<&str, E>::new(3, 3).unwrap();
        c2.set_text_meta(0, 2, "end", Some("label"), E);
        assert_eq!(
            c2.to_string_with(DiagramCanvasTextOptions {
                trim_top: true,
                trim_bottom: false
            }),
            "end"
        );
        assert_eq!(
            c2.get_text_size(DiagramCanvasTextOptions {
                trim_top: true,
                trim_bottom: false
            }),
            DiagramCanvasTextSize {
                width: 3,
                height: 1
            }
        );
    }
    #[test]
    fn row_extents() {
        let mut c = DiagramCanvas::<&str, E>::new(8, 1).unwrap();
        c.set_text_meta(1, 0, "abc", None, E);
        c.set_cell(3, 0, " ", None, E);
        assert_eq!(c.to_string_default(), " ab");
        assert_eq!(
            c.get_text_size(DiagramCanvasTextOptions::default()),
            DiagramCanvasTextSize {
                width: 3,
                height: 1
            }
        );
    }
    #[test]
    fn height_trim_no_measure() {
        // Upstream: getTextHeight doesn't measure rows.
        let mut c = DiagramCanvas::<&str, E>::new(8, 5).unwrap();
        c.set_text_meta(1, 2, "middle", None, E);
        assert_eq!(
            c.get_text_height(DiagramCanvasTextOptions {
                trim_top: true,
                trim_bottom: true
            }),
            1
        );
    }
}

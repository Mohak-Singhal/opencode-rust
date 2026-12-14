//! Port of upstream `packages/latex/src/types.ts`.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MathVariant {
    Normal,
    Bold,
    Italic,
    Sans,
    Monospace,
    DoubleStruck,
    Script,
    Fraktur,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SymbolRole {
    Ordinary,
    Binary,
    Relation,
    Operator,
    Punctuation,
    Opening,
    Closing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MatrixEnvironment {
    Matrix,
    Pmatrix,
    Bmatrix,
    BMatrixCap,
    Vmatrix,
    VMatrixCap,
    Cases,
    Aligned,
    Align,
    Gathered,
    Gather,
    Smallmatrix,
    Array,
}
impl MatrixEnvironment {
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "matrix" => Self::Matrix,
            "pmatrix" => Self::Pmatrix,
            "bmatrix" => Self::Bmatrix,
            "Bmatrix" => Self::BMatrixCap,
            "vmatrix" => Self::Vmatrix,
            "Vmatrix" => Self::VMatrixCap,
            "cases" => Self::Cases,
            "aligned" => Self::Aligned,
            "align" => Self::Align,
            "gathered" => Self::Gathered,
            "gather" => Self::Gather,
            "smallmatrix" => Self::Smallmatrix,
            "array" => Self::Array,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AccentKind {
    Hat,
    Widehat,
    Bar,
    Overline,
    Underline,
    Vec,
    Tilde,
    Dot,
    Ddot,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MathNode {
    Row(Vec<MathNode>),
    Symbol {
        value: String,
        role: Option<SymbolRole>,
    },
    Text(String),
    Space(i32),
    Fraction {
        numerator: Box<MathNode>,
        denominator: Box<MathNode>,
        bar: bool,
        numerator_align: Option<NumeratorAlign>,
    },
    Root {
        body: Box<MathNode>,
        index: Option<Box<MathNode>>,
    },
    Scripts {
        base: Box<MathNode>,
        superscript: Option<Box<MathNode>>,
        subscript: Option<Box<MathNode>>,
    },
    Delimited {
        left: String,
        body: Box<MathNode>,
        right: String,
    },
    Matrix {
        rows: Vec<Vec<MathNode>>,
        environment: MatrixEnvironment,
        columns: Option<String>,
    },
    Brace {
        body: Box<MathNode>,
        over: bool,
    },
    Accent {
        accent: AccentKind,
        body: Box<MathNode>,
    },
    Variant {
        variant: MathVariant,
        body: Box<MathNode>,
    },
    Operator {
        value: String,
        limits: bool,
    },
    OverUnder {
        base: Box<MathNode>,
        over: Option<Box<MathNode>>,
        under: Option<Box<MathNode>>,
    },
    Color {
        color: String,
        body: Box<MathNode>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NumeratorAlign {
    Left,
    Right,
}

pub fn row_node(body: Vec<MathNode>) -> MathNode {
    if body.len() == 1 {
        body.into_iter()
            .next()
            .expect("body has exactly one element")
    } else {
        MathNode::Row(body)
    }
}

#[derive(Debug, Clone)]
pub struct LatexParseError {
    pub message: String,
    pub position: usize,
}
impl std::fmt::Display for LatexParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} at offset {}", self.message, self.position)
    }
}
impl std::error::Error for LatexParseError {}
pub type LatexResult<T> = Result<T, LatexParseError>;

#[derive(Clone, Debug, Default)]
pub struct ParseOptions {
    pub macros: Option<std::collections::HashMap<String, String>>,
    pub max_expand: Option<i64>,
    pub max_source_length: Option<i64>,
    pub max_expanded_length: Option<i64>,
    pub max_depth: Option<i64>,
    pub strict: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MathStyle {
    pub color: Option<String>,
    pub bold: bool,
    pub italic: bool,
    pub dim: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MathCell {
    pub ch: String,
    pub style: Option<MathStyle>,
}

#[derive(Clone, Debug)]
pub struct MathLayoutData {
    pub width: i32,
    pub height: i32,
    pub baseline: i32,
    pub cells: Vec<Vec<Option<MathCell>>>,
}
impl std::fmt::Display for MathLayoutData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = self
            .cells
            .iter()
            .map(|row| {
                let mut out = String::new();
                let mut x = 0usize;
                while x < row.len() {
                    if let Some(cell) = &row[x] {
                        out.push_str(&cell.ch);
                        let w = cell_width(&cell.ch);
                        if w > 1 {
                            x += (w - 1) as usize;
                        }
                    } else {
                        out.push(' ');
                    }
                    x += 1;
                }
                out.trim_end().to_string()
            })
            .collect::<Vec<_>>()
            .join("\n");
        f.write_str(&text)
    }
}

pub fn cell_width(value: &str) -> i32 {
    if value.is_empty() {
        return 0;
    }
    let mut chars = value.chars();
    let first = chars.next().unwrap_or('\0');
    let code = first as u32;
    // Single combining/control char (upstream regex on the whole grapheme string).
    let whole = value;
    if whole.chars().count() == 1
        && ((code <= 0x1f)
            || (0x7f..=0x9f).contains(&code)
            || (0x300..=0x36f).contains(&code)
            || (0xfe00..=0xfe0f).contains(&code))
    {
        return 0;
    }
    if (0x1100..=0x115f).contains(&code)
        || code == 0x2329
        || code == 0x232a
        || (0x2e80..=0xa4cf).contains(&code)
        || (0xac00..=0xd7a3).contains(&code)
        || (0xf900..=0xfaff).contains(&code)
        || (0xfe10..=0xfe6f).contains(&code)
        || (0xff00..=0xff60).contains(&code)
        || (0xffe0..=0xffe6).contains(&code)
        || (0x1f300..=0x1faff).contains(&code)
    {
        return 2;
    }
    1
}

#[derive(Clone, Debug, Default)]
pub struct RenderLatexOptions {
    pub display_mode: Option<bool>,
    pub compact_scripts: Option<bool>,
    pub inline: Option<bool>,
    pub color: Option<String>,
    pub parse: ParseOptions,
}

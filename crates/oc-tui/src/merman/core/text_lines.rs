//! Port of upstream `core/text-lines.ts`.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiagramTextRun {
    pub text: String,
    pub italic: bool,
    pub bold: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiagramTextLine {
    pub text: String,
    pub runs: Vec<DiagramTextRun>,
}

fn split_br(value: &str) -> Vec<&str> {
    let bytes = value.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i + 1 < bytes.len() {
        if bytes[i] == b'<'
            && (bytes[i + 1] == b'b' || bytes[i + 1] == b'B')
            && (bytes[i + 2] == b'r' || bytes[i + 2] == b'R')
        {
            let mut j = i + 3;
            while j < bytes.len() && matches!(bytes[j], b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
            {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'/' {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'>' {
                parts.push(&value[start..i]);
                i = j + 1;
                start = i;
                continue;
            }
        }
        i += 1;
    }
    parts.push(&value[start..]);
    parts
}

pub fn parse_diagram_text_lines(value: &str) -> Vec<DiagramTextLine> {
    split_br(value)
        .into_iter()
        .map(|line| {
            let source = line.trim();
            let mut runs: Vec<DiagramTextRun> = Vec::new();
            let (mut italic, mut bold, mut offset) = (false, false, 0usize);
            let bytes = source.as_bytes();
            let mut i = 0usize;
            while i < bytes.len() {
                if bytes[i] == b'<' {
                    let mut j = i + 1;
                    let closing = j < bytes.len() && bytes[j] == b'/';
                    if closing {
                        j += 1;
                    }
                    let tag_start = j;
                    while j < bytes.len() && bytes[j].is_ascii_alphabetic() {
                        j += 1;
                    }
                    let lowered = source[tag_start..j].to_ascii_lowercase();
                    let mut k = j;
                    while k < bytes.len()
                        && matches!(bytes[k], b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
                    {
                        k += 1;
                    }
                    if matches!(lowered.as_str(), "i" | "em" | "b" | "strong")
                        && k < bytes.len()
                        && bytes[k] == b'>'
                    {
                        if i > offset {
                            runs.push(DiagramTextRun {
                                text: source[offset..i].to_string(),
                                italic,
                                bold,
                            });
                        }
                        let open = !closing;
                        if lowered == "i" || lowered == "em" {
                            italic = open;
                        } else {
                            bold = open;
                        }
                        offset = k + 1;
                        i = k + 1;
                        continue;
                    }
                }
                i += 1;
            }
            if offset < source.len() {
                runs.push(DiagramTextRun {
                    text: source[offset..].to_string(),
                    italic,
                    bold,
                });
            }
            let text = runs.iter().map(|r| r.text.as_str()).collect::<String>();
            DiagramTextLine { text, runs }
        })
        .collect()
}

pub fn split_diagram_lines(value: &str) -> Vec<String> {
    parse_diagram_text_lines(value)
        .into_iter()
        .map(|l| l.text)
        .collect()
}

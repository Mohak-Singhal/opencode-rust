//! Port of upstream `detect.ts`, scoped to flowchart (later leaf owns others).
use crate::merman::diagnostics::MermaidDiagramKind;
use crate::merman::flowchart::parser::is_mermaid_flowchart_diagram;

pub fn detect_mermaid_diagram(content:&str)->Option<MermaidDiagramKind>{
    if is_mermaid_flowchart_diagram(content){return Some(MermaidDiagramKind::Flowchart);}
    None
}
pub fn is_mermaid_flowchart(content:&str)->bool{ detect_mermaid_diagram(content)==Some(MermaidDiagramKind::Flowchart) }

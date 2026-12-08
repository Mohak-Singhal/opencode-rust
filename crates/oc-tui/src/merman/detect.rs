//! Port of upstream `detect.ts` (all grammars this port implements).
use crate::merman::diagnostics::MermaidDiagramKind;
use crate::merman::flowchart::parser::is_mermaid_flowchart_diagram;
use crate::merman::gantt::parser::is_mermaid_gantt_diagram;
use crate::merman::gitgraph::parser::is_mermaid_gitgraph_diagram;
use crate::merman::sequence::parser::is_mermaid_sequence_diagram;
use crate::merman::state::parser::is_mermaid_state_diagram;
use crate::merman::timeline::parser::is_mermaid_timeline_diagram;

pub fn detect_mermaid_diagram(content: &str) -> Option<MermaidDiagramKind> {
    if is_mermaid_flowchart_diagram(content) {
        return Some(MermaidDiagramKind::Flowchart);
    }
    if is_mermaid_gantt_diagram(content) {
        return Some(MermaidDiagramKind::Gantt);
    }
    if is_mermaid_gitgraph_diagram(content) {
        return Some(MermaidDiagramKind::GitGraph);
    }
    if is_mermaid_sequence_diagram(content) {
        return Some(MermaidDiagramKind::Sequence);
    }
    if is_mermaid_state_diagram(content) {
        return Some(MermaidDiagramKind::State);
    }
    if is_mermaid_timeline_diagram(content) {
        return Some(MermaidDiagramKind::Timeline);
    }
    None
}
pub fn is_mermaid_flowchart(content: &str) -> bool {
    detect_mermaid_diagram(content) == Some(MermaidDiagramKind::Flowchart)
}

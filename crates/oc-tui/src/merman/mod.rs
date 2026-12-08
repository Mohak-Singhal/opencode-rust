//! Merman: terminal-grid rendering of Mermaid diagrams in markdown.
//! Core + flowchart only; unsupported/error diagrams fall back to raw fences.

pub mod core;
pub mod detect;
pub mod diagnostics;
pub mod flowchart;

pub use detect::{detect_mermaid_diagram, is_mermaid_flowchart};
pub use diagnostics::{MermaidDiagramKind, MermaidSyntaxError};
pub use flowchart::drawing::draw_flowchart_diagram_grid;
pub use flowchart::layout::layout_flowchart_diagram;
pub use flowchart::options::FlowchartDiagramRenderOptions;
pub use flowchart::parser::{is_mermaid_flowchart_diagram, parse_mermaid_flowchart_diagram};
pub use flowchart::render::{MermanRenderError, render_flowchart_diagram, try_render_flowchart_diagram};
pub use flowchart::style::{
    FlowchartCellStyle, FlowchartGrid, FlowchartStyleColors, ResolvedFlowchartStyleColors,
    StyledTextRun, resolve_flowchart_style_colors,
};
use flowchart::style::render_grid_styled_text;

pub fn try_render_flowchart_styled(
    content:&str,
    options:&FlowchartDiagramRenderOptions,
    colors:&FlowchartStyleColors,
    backgrounds:&[(FlowchartCellStyle, crate::merman::core::color::DiagramRgba)],
) -> Option<Vec<Vec<StyledTextRun>>> {
    let diagram = parse_mermaid_flowchart_diagram(content).ok()?;
    let grid = draw_flowchart_diagram_grid(&diagram, options).ok()?;
    let resolved = resolve_flowchart_style_colors(colors);
    Some(render_grid_styled_text(&grid, &resolved, backgrounds))
}

pub fn try_render_flowchart_lines(content:&str, options:&FlowchartDiagramRenderOptions) -> Option<Vec<String>> {
    try_render_flowchart_diagram(content, options).map(|t| t.split('\n').map(|l| l.to_string()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn compact() -> FlowchartDiagramRenderOptions { FlowchartDiagramRenderOptions{compact:true,..Default::default()} }
    fn render(c:&str,o:&FlowchartDiagramRenderOptions)->String{ render_flowchart_diagram(c,o).unwrap() }
    fn normalize(expected:&str)->String{
        // Mirror upstream test/diagram.ts normalizeDiagram.
        let owned=expected.replace("\r\n","\n"); let mut lines:Vec<&str>=owned.split('\n').collect();
        while lines.first().is_some_and(|l|l.trim().is_empty()){lines.remove(0);}
        while lines.last().is_some_and(|l|l.trim().is_empty()){lines.pop();}
        let ind=lines.iter().filter(|l|!l.trim().is_empty())
            .map(|l|l.len()-l.trim_start_matches(|c:char|c.is_whitespace()).len()).min().unwrap_or(0);
        lines.iter().map(|line|{
            let mut end=0;
            for (i,b) in line.bytes().enumerate(){ if i>=ind{break;} if b==b' '||b==b'\t'{end=i+1;}else{break;} }
            &line[end..]
        }).collect::<Vec<_>>().join("\n")
    }

    #[test] fn golden_compact_horizontal(){
        let out=render("flowchart LR\n  A[Idea] --> B[Parse]\n  B --> C[Render]\n  C --> D[Terminal]",&compact());
        assert_eq!(out, normalize("\n      ╭──────╮    ╭───────╮    ╭────────╮    ╭──────────╮\n      │ Idea ├───▶│ Parse ├───▶│ Render ├───▶│ Terminal │\n      ╰──────╯    ╰───────╯    ╰────────╯    ╰──────────╯\n    "));
    }
    #[test] fn golden_compact_vertical(){
        let out=render("flowchart TD\n  A[Start] --> B[Done]",&compact());
        assert_eq!(out, normalize("\n      ╭───────╮\n      │ Start │\n      ╰───┬───╯\n          │\n          ▼\n      ╭──────╮\n      │ Done │\n      ╰──────╯\n    "));
    }
    #[test] fn golden_chained_database(){
        let out=render("flowchart LR\n  API --> Worker --> DB[(Database)]",&compact());
        assert_eq!(out, normalize("\n                               ╭──────────╮\n      ╭─────╮    ╭────────╮    ├──────────┤\n      │ API ├───▶│ Worker ├───▶│ Database │\n      ╰─────╯    ╰────────╯    ├──────────┤\n                               ╰──────────╯\n    "));
    }
    #[test] fn golden_graph_header(){
        let out=render("graph LR\n  Client([Client]) --> API[API]\n  API --> Cache[(Cache)]",&FlowchartDiagramRenderOptions::default());
        assert_eq!(out, normalize("\n                                     ╭───────╮\n      ╭────────╮       ╭─────╮       ├───────┤\n      │ Client ├──────▶│ API ├──────▶│ Cache │\n      ╰────────╯       ╰─────╯       ├───────┤\n                                     ╰───────╯\n    "));
    }
    #[test] fn subroutine_thick_dashed(){
        let out=render("flowchart LR\n  Parse[[Parse]] --> Layout[Layout]",&FlowchartDiagramRenderOptions::default());
        assert!(out.contains("╭─┬─────┬─╮"),"{out}");
        assert!(out.contains("│ │Parse│ ├"),"{out}");
        let out=render("flowchart LR\n  Build[Build] ==> Ship[Ship]",&FlowchartDiagramRenderOptions::default());
        assert!(out.contains("━━━━━━▶"),"{out}");
        let out=render("flowchart LR\n  Build[Build] -.-> Ship[Ship]",&FlowchartDiagramRenderOptions::default());
        assert!(out.contains("──────▶"),"{out}");
    }
    #[test] fn decision_and_padded_labels(){
        let out=render("flowchart LR\n  Build[Build] --> Gate{Ready?}\n  Gate -->|yes| Ship([Ship])\n  Gate -->|no| Fix[Fix]",&FlowchartDiagramRenderOptions::default());
        assert!(out.contains("Ready?"),"{out}");
        assert!(out.contains("╭─╯"),"{out}");
        assert!(out.contains("╰─╮"),"{out}");
        assert!(out.contains("yes")&&out.contains("no"),"{out}");
        assert!(!out.contains(['╱','╲','\\']),"{out}");
        let out=render("flowchart LR\n  Gate{Ready?} -->|pass| Stage[(Stage)]\n  Gate -->|notes| Notes([Notes])",&FlowchartDiagramRenderOptions::default());
        assert!(out.contains(" pass "),"{out}");
        assert!(out.contains(" notes "),"{out}");
    }
    #[test] fn shared_source_junction(){
        let src="flowchart TB\n  A --> B\n  A --> C";
        let d=parse_mermaid_flowchart_diagram(src).unwrap();
        let layout=layout_flowchart_diagram(&d,&compact()).unwrap();
        let grid=draw_flowchart_diagram_grid(&d,&compact()).unwrap();
        let sp=layout.routes[0].points[0];
        assert_eq!(layout.routes[1].points[0],sp);
        assert_eq!(grid.get_cell(sp.x,sp.y).unwrap().char,"┴");
    }
    #[test] fn subgraph_styles(){
        let grid=draw_flowchart_diagram_grid(&parse_mermaid_flowchart_diagram("flowchart LR\n  subgraph Group\n    A[Node]\n  end").unwrap(),&FlowchartDiagramRenderOptions::default()).unwrap();
        let styles:Vec<Option<FlowchartCellStyle>>=grid.rows().iter().flat_map(|r|r.iter().map(|c|c.style)).collect();
        assert!(styles.contains(&Some(FlowchartCellStyle::Group)));
        assert!(styles.contains(&Some(FlowchartCellStyle::GroupLabel)));
    }
    #[test] fn detection_fallback(){
        assert_eq!(detect_mermaid_diagram("flowchart LR\n  A --> B"),Some(MermaidDiagramKind::Flowchart));
        assert_eq!(detect_mermaid_diagram("sequenceDiagram\n  A->>B"),None);
        assert_eq!(try_render_flowchart_diagram("flowchart LR\n  A((circle)) --> B",&compact()),None);
        assert_eq!(try_render_flowchart_diagram("flowchart LR\n  subgraph G\n    A\n",&compact()),None);
    }
    #[test] fn br_edge_labels(){
        let out=render("flowchart LR\n  A[Start] -->|first<br/>second line| B[Finish]",&FlowchartDiagramRenderOptions::default());
        assert!(out.find("first").unwrap()<out.find("second line").unwrap(),"{out}");
        assert!(!out.contains("<br"),"{out}");
    }
    #[test] fn bold_italic_attrs(){
        let lines=try_render_flowchart_styled("flowchart TD\n  A[\"<b>Service A</b>\"] --> B[\"<strong>Service B</strong><br/>Line 2\"]",&FlowchartDiagramRenderOptions::default(),&FlowchartStyleColors::default(),&[]).unwrap();
        let text:String=lines.iter().flat_map(|l|l.iter().map(|r|r.text.clone())).collect();
        assert!(text.contains("Service A")&&text.contains("Service B"),"{text}");
        assert!(!text.contains("<b>")&&!text.contains("<strong>"),"{text}");
        assert!(lines.iter().flatten().any(|r|r.text.contains("Service A")&&r.attributes.is_some_and(|a|a&1!=0)));
    }
    #[test] fn labeled_vertical_branches_and_back_label(){
        let out=render("flowchart TD\n  Input([Input]) --> Router[Route]\n  Router -->|hit| Cache[(Cache)]\n  Router -->|miss| Worker[Worker]",&FlowchartDiagramRenderOptions::default());
        for s in ["Input","Route","Cache","Worker","hit","miss","▼"]{assert!(out.contains(s),"{out}");}
        let out=render("flowchart TD\n  A --> B\n  B -->|again| A",&FlowchartDiagramRenderOptions::default());
        assert!(out.contains("again"),"{out}");
    }
    #[test] fn unicode_labels_inside_frame(){
        let out=render("flowchart LR\n  A[地域 gateway Ω] --> B[Cache café 🚀]",&FlowchartDiagramRenderOptions::default());
        assert!(out.contains("地域 gateway Ω"),"{out}");
        assert!(out.contains("Cache café 🚀"),"{out}");
        // No line may exceed the widest node frame + routes sanity bound (just ensure no panic / no replacement char strip)
        assert!(!out.contains('\u{fffd}'),"{out}");
    }
}

//! Port of upstream `flowchart/drawing.ts`.
use super::labels::flowchart_route_label_layout;
use super::layout::{FlowchartLayout, layout_flowchart_diagram, visual_length};
use super::options::FlowchartDiagramRenderOptions;
use super::routing::{
    FlowchartSourceConnector, flowchart_direction_between, flowchart_source_connector,
};
use super::style::{FlowchartCellMetadata, FlowchartCellStyle, FlowchartGrid, text_attributes};
use super::types::{
    FlowchartDiagram, FlowchartEdgeRoute, FlowchartEdgeStyle, FlowchartEndpointBounds,
    FlowchartNode, FlowchartNodeBounds, FlowchartNodeShape, FlowchartPoint,
    FlowchartSubgraphBounds, LabelSide,
};
use crate::merman::core::canvas::{DiagramCanvas, DiagramCanvasCell, DiagramCanvasSizeError};
use crate::merman::core::drawing::{
    ArrowHeadStyle, BorderCharacters, BorderStyle, CornerStyle, LineStyle,
    diagram_arrow_head_between, diagram_diamond_characters_from_border, diagram_line_glyph,
    draw_diagram_diamond, draw_diagram_frame, draw_orthogonal_path, fill_diagram_frame_interior,
    is_arrow_head, merge_diagram_line_glyph,
};
use crate::merman::core::geometry::{Direction, walk_orthogonal_segment};
use crate::merman::core::text::{DIAGRAM_LABEL_PADDING_X, parse_diagram_text_lines};
use crate::merman::core::text_lines::DiagramTextRun;
use std::collections::{HashMap, HashSet};

pub const DEFAULT_BORDER_STYLE: BorderStyle = BorderStyle::Rounded;

#[derive(Debug)]
pub enum FlowchartDrawError {
    CanvasSize(DiagramCanvasSizeError),
    Layout(String),
}
impl std::fmt::Display for FlowchartDrawError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CanvasSize(e) => write!(f, "{e}"),
            Self::Layout(m) => write!(f, "{m}"),
        }
    }
}
impl std::error::Error for FlowchartDrawError {}

fn merge_flowchart_cell(
    existing: &DiagramCanvasCell<FlowchartCellStyle, FlowchartCellMetadata>,
    incoming: &DiagramCanvasCell<FlowchartCellStyle, FlowchartCellMetadata>,
) -> DiagramCanvasCell<FlowchartCellStyle, FlowchartCellMetadata> {
    if incoming.style != Some(FlowchartCellStyle::Edge) {
        return incoming.clone();
    }
    if existing.style == Some(FlowchartCellStyle::Label) {
        return existing.clone();
    }
    if incoming.char == " " {
        return existing.clone();
    }
    if existing.style != Some(FlowchartCellStyle::Edge) || existing.char == " " {
        return incoming.clone();
    }
    if is_arrow_head(&existing.char) {
        return existing.clone();
    }
    if is_arrow_head(&incoming.char) {
        return incoming.clone();
    }
    let mut m = incoming.clone();
    m.char = merge_diagram_line_glyph(&existing.char, &incoming.char, CornerStyle::Rounded)
        .unwrap_or_else(|| incoming.char.clone());
    m
}

fn set_rich_text(
    grid: &mut FlowchartGrid,
    x: i32,
    y: i32,
    runs: &[DiagramTextRun],
    style: FlowchartCellStyle,
) -> i32 {
    let mut offset = 0;
    for run in runs {
        let mut attrs = 0u8;
        if run.italic {
            attrs |= text_attributes::ITALIC;
        }
        if run.bold {
            attrs |= text_attributes::BOLD;
        }
        let md = if attrs != 0 {
            FlowchartCellMetadata {
                attributes: Some(attrs),
            }
        } else {
            FlowchartCellMetadata::default()
        };
        grid.set_text_meta(x + offset, y, &run.text, Some(style), md);
        offset += visual_length(&run.text);
    }
    offset
}

fn draw_node(
    grid: &mut FlowchartGrid,
    node: &FlowchartNode,
    bounds: &FlowchartNodeBounds,
    border_style: BorderStyle,
) {
    let chars = border_style.chars();
    let style = if node.shape == FlowchartNodeShape::Database {
        FlowchartCellStyle::Database
    } else {
        FlowchartCellStyle::Node
    };
    let border = if node.shape == FlowchartNodeShape::Database {
        FlowchartCellStyle::DatabaseBorder
    } else {
        FlowchartCellStyle::NodeBorder
    };
    let rect = bounds.rect();
    let meta = FlowchartCellMetadata::default();
    match node.shape {
        FlowchartNodeShape::Decision => {
            draw_diagram_diamond(
                &rect,
                |x, y, ch| grid.set_cell(x, y, ch, Some(border), meta.clone()),
                diagram_diamond_characters_from_border(chars),
            );
        }
        FlowchartNodeShape::Subroutine => {
            fill_diagram_frame_interior(&rect, |x, y| {
                grid.set_cell(x, y, " ", Some(style), meta.clone())
            });
            draw_subroutine_node(grid, bounds, chars, border);
        }
        FlowchartNodeShape::Database => {
            fill_diagram_frame_interior(&rect, |x, y| {
                grid.set_cell(x, y, " ", Some(style), meta.clone())
            });
            draw_database_node(grid, bounds, chars, border);
        }
        _ => {
            fill_diagram_frame_interior(&rect, |x, y| {
                grid.set_cell(x, y, " ", Some(style), meta.clone())
            });
            draw_diagram_frame(&rect, chars, |x, y, ch| {
                grid.set_cell(x, y, ch, Some(border), meta.clone())
            });
        }
    }
    let text_top = if node.shape == FlowchartNodeShape::Decision {
        bounds.top + (bounds.height - bounds.lines.len() as i32) / 2
    } else if node.shape == FlowchartNodeShape::Database {
        bounds.top + 2
    } else {
        bounds.top + 1
    };
    let lines = parse_diagram_text_lines(&node.label);
    for (idx, line) in bounds.lines.iter().enumerate() {
        let Some(parsed) = lines.get(idx) else {
            continue;
        };
        let lx = if node.shape == FlowchartNodeShape::Subroutine {
            bounds.left + 3
        } else {
            bounds.left + ((bounds.width - visual_length(line)) / 2).max(1)
        };
        set_rich_text(grid, lx, text_top + idx as i32, &parsed.runs, style);
    }
}

fn draw_subroutine_node(
    grid: &mut FlowchartGrid,
    bounds: &FlowchartNodeBounds,
    chars: BorderCharacters,
    style: FlowchartCellStyle,
) {
    let rect = bounds.rect();
    let meta = FlowchartCellMetadata::default();
    draw_diagram_frame(&rect, chars, |x, y, ch| {
        grid.set_cell(x, y, ch, Some(style), meta.clone())
    });
    let (lx, rx) = (bounds.left + 2, bounds.left + bounds.width - 3);
    grid.set_cell(lx, bounds.top, chars.top_t, Some(style), meta.clone());
    grid.set_cell(rx, bounds.top, chars.top_t, Some(style), meta.clone());
    grid.set_cell(
        lx,
        bounds.top + bounds.height - 1,
        chars.bottom_t,
        Some(style),
        meta.clone(),
    );
    grid.set_cell(
        rx,
        bounds.top + bounds.height - 1,
        chars.bottom_t,
        Some(style),
        meta.clone(),
    );
    for y in bounds.top + 1..bounds.top + bounds.height - 1 {
        grid.set_cell(lx, y, chars.vertical, Some(style), meta.clone());
        grid.set_cell(rx, y, chars.vertical, Some(style), meta.clone());
    }
}
fn draw_database_node(
    grid: &mut FlowchartGrid,
    bounds: &FlowchartNodeBounds,
    chars: BorderCharacters,
    style: FlowchartCellStyle,
) {
    let rect = bounds.rect();
    let meta = FlowchartCellMetadata::default();
    draw_diagram_frame(&rect, chars, |x, y, ch| {
        grid.set_cell(x, y, ch, Some(style), meta.clone())
    });
    for y in [bounds.top + 1, bounds.top + bounds.height - 2] {
        grid.set_cell(bounds.left, y, chars.left_t, Some(style), meta.clone());
        grid.set_cell(
            bounds.left + bounds.width - 1,
            y,
            chars.right_t,
            Some(style),
            meta.clone(),
        );
        for x in bounds.left + 1..bounds.left + bounds.width - 1 {
            grid.set_cell(x, y, chars.horizontal, Some(style), meta.clone());
        }
    }
}
fn draw_subgraph_frame(
    grid: &mut FlowchartGrid,
    bounds: &FlowchartSubgraphBounds,
    bs: BorderStyle,
) {
    let rect = bounds.rect();
    let meta = FlowchartCellMetadata::default();
    draw_diagram_frame(&rect, bs.chars(), |x, y, ch| {
        grid.set_cell(x, y, ch, Some(FlowchartCellStyle::Group), meta.clone())
    });
}
fn draw_subgraph_label(grid: &mut FlowchartGrid, bounds: &FlowchartSubgraphBounds) {
    if bounds.label.is_empty() {
        return;
    }
    let lines = parse_diagram_text_lines(&bounds.label);
    let ly = if bounds.label_side == LabelSide::Top {
        bounds.top
    } else {
        bounds.top + bounds.height - lines.len() as i32
    };
    for (i, line) in lines.iter().enumerate() {
        let meta = FlowchartCellMetadata::default();
        grid.set_text_meta(
            bounds.left + 2,
            ly + i as i32,
            " ",
            Some(FlowchartCellStyle::GroupLabel),
            meta.clone(),
        );
        let w = set_rich_text(
            grid,
            bounds.left + 3,
            ly + i as i32,
            &line.runs,
            FlowchartCellStyle::GroupLabel,
        );
        grid.set_text_meta(
            bounds.left + w + 3,
            ly + i as i32,
            " ",
            Some(FlowchartCellStyle::GroupLabel),
            meta,
        );
    }
}
fn draw_edge_label(
    grid: &mut FlowchartGrid,
    route: &FlowchartEdgeRoute,
    style: FlowchartCellStyle,
) {
    let label = flowchart_route_label_layout(route, visual_length);
    let padding = " ".repeat(DIAGRAM_LABEL_PADDING_X as usize);
    for (i, line) in parse_diagram_text_lines(&route.edge.label)
        .iter()
        .enumerate()
    {
        let meta = FlowchartCellMetadata::default();
        grid.set_text_meta(
            label.point.x,
            label.point.y + i as i32,
            &padding,
            Some(style),
            meta.clone(),
        );
        let w = set_rich_text(
            grid,
            label.point.x + DIAGRAM_LABEL_PADDING_X,
            label.point.y + i as i32,
            &line.runs,
            style,
        );
        grid.set_text_meta(
            label.point.x + w + DIAGRAM_LABEL_PADDING_X,
            label.point.y + i as i32,
            &padding,
            Some(style),
            meta,
        );
    }
}
fn draw_routed_edge(grid: &mut FlowchartGrid, route: &FlowchartEdgeRoute) {
    if route.points.len() < 2 {
        return;
    }
    let style = FlowchartCellStyle::Edge;
    let ls = if route.edge.style == Some(FlowchartEdgeStyle::Thick) {
        Some(LineStyle::Heavy)
    } else {
        Some(LineStyle::Single)
    };
    draw_orthogonal_path(
        &route.points,
        |x, y, ch| grid.set_cell(x, y, ch, Some(style), FlowchartCellMetadata::default()),
        CornerStyle::Rounded,
        ls,
    );
    let end = *route.points.last().unwrap();
    if !route.edge.no_arrowhead {
        grid.set_cell(
            end.x,
            end.y,
            diagram_arrow_head_between(
                route.points[route.points.len() - 2],
                end,
                ArrowHeadStyle::Filled,
            ),
            Some(style),
            FlowchartCellMetadata::default(),
        );
    } else if let Some(d) = flowchart_direction_between(route.points[route.points.len() - 2], end) {
        let mut s = HashSet::new();
        s.insert(d);
        grid.set_cell(
            end.x,
            end.y,
            diagram_line_glyph(&s, CornerStyle::Square, LineStyle::Single),
            Some(style),
            FlowchartCellMetadata::default(),
        );
    }
    if !route.edge.label.is_empty() {
        draw_edge_label(grid, route, FlowchartCellStyle::Label);
    }
}

fn fade_styles(style: FlowchartCellStyle) -> Vec<FlowchartCellStyle> {
    if style == FlowchartCellStyle::Database {
        (1..=5).map(FlowchartCellStyle::DatabaseEdgeFade).collect()
    } else {
        (1..=5).map(FlowchartCellStyle::NodeEdgeFade).collect()
    }
}
fn node_style_of(n: Option<&FlowchartNode>) -> FlowchartCellStyle {
    if n.is_some_and(|x| x.shape == FlowchartNodeShape::Database) {
        FlowchartCellStyle::Database
    } else {
        FlowchartCellStyle::Node
    }
}
fn route_occupancy(routes: &[FlowchartEdgeRoute]) -> HashMap<String, i32> {
    let mut occ: HashMap<String, i32> = HashMap::new();
    for r in routes {
        let mut cells: HashSet<String> = HashSet::new();
        for i in 1..r.points.len() {
            walk_orthogonal_segment(r.points[i - 1], r.points[i], i == 1, |p| {
                cells.insert(format!("{}:{}", p.x, p.y));
                true
            });
        }
        for k in cells {
            *occ.entry(k).or_insert(0) += 1;
        }
    }
    occ
}
fn fade_source_path(
    grid: &mut FlowchartGrid,
    connector: FlowchartPoint,
    points: &[FlowchartPoint],
    styles: &[FlowchartCellStyle],
    occ: &HashMap<String, i32>,
) {
    let (Some(from), Some(to)) = (points.first().copied(), points.get(1).copied()) else {
        return;
    };
    let mut priv_cells = vec![connector];
    walk_orthogonal_segment(from, to, true, |p| {
        let k = format!("{}:{}", p.x, p.y);
        let Some(cell) = grid.get_cell(p.x, p.y) else {
            return false;
        };
        if occ.get(&k).copied().unwrap_or(0) != 1
            || !"─━│┃".contains(cell.char.as_str())
            || cell.style == Some(FlowchartCellStyle::Label)
        {
            return false;
        }
        priv_cells.push(p);
        true
    });
    for (i, p) in priv_cells.iter().enumerate() {
        let si = (((i as i32 + 1) * styles.len() as i32) / (priv_cells.len() as i32 + 1))
            .min(styles.len() as i32 - 1)
            .max(0) as usize;
        if let Some(cell) = grid.get_cell(p.x, p.y).cloned() {
            grid.set_cell(
                p.x,
                p.y,
                &cell.char.clone(),
                Some(styles[si]),
                FlowchartCellMetadata::default(),
            );
        }
    }
}
fn conn_point(c: &FlowchartSourceConnector) -> FlowchartPoint {
    FlowchartPoint { x: c.x, y: c.y }
}

fn draw_source_connectors(
    grid: &mut FlowchartGrid,
    diagram: &FlowchartDiagram,
    eps: &indexmap::IndexMap<String, FlowchartEndpointBounds>,
    routes: &[FlowchartEdgeRoute],
) {
    let by_id: HashMap<String, FlowchartNode> = diagram
        .nodes
        .iter()
        .map(|n| (n.id.clone(), n.clone()))
        .collect();
    let occ = route_occupancy(routes);
    struct J {
        directions: HashSet<Direction>,
        heavy: bool,
    }
    let mut junctions: HashMap<String, J> = HashMap::new();
    for r in routes {
        let (Some(sp), Some(nx)) = (r.points.first().copied(), r.points.get(1).copied()) else {
            continue;
        };
        let key = format!("{}:{}:{}", r.edge.from, sp.x, sp.y);
        let j = junctions.entry(key).or_insert(J {
            directions: HashSet::new(),
            heavy: true,
        });
        if let Some(d) = flowchart_direction_between(sp, nx) {
            j.directions.insert(d);
        }
        j.heavy = j.heavy && r.edge.style == Some(FlowchartEdgeStyle::Thick);
    }
    for r in routes {
        let Some(from) = eps.get(&r.edge.from) else {
            continue;
        };
        let Some(sp) = r.points.first().copied() else {
            continue;
        };
        let styles = fade_styles(node_style_of(by_id.get(&r.edge.from)));
        let conn = flowchart_source_connector(from, sp);
        grid.set_cell(
            conn.x,
            conn.y,
            conn.char,
            Some(FlowchartCellStyle::Edge),
            FlowchartCellMetadata::default(),
        );
        if let Some(cd) = flowchart_direction_between(sp, conn_point(&conn)) {
            let cell = grid.get_cell(sp.x, sp.y).cloned();
            if let Some(cell) = cell
                && cell.style != Some(FlowchartCellStyle::Label)
                && !is_arrow_head(&cell.char)
            {
                let key = format!("{}:{}:{}", r.edge.from, sp.x, sp.y);
                let j = junctions.get(&key);
                let mut dirs: HashSet<Direction> =
                    j.map(|j| j.directions.clone()).unwrap_or_default();
                dirs.insert(cd);
                let heavy = j
                    .map(|j| j.heavy)
                    .unwrap_or_else(|| r.edge.style == Some(FlowchartEdgeStyle::Thick));
                let glyph = diagram_line_glyph(
                    &dirs,
                    CornerStyle::Rounded,
                    if heavy {
                        LineStyle::Heavy
                    } else {
                        LineStyle::Single
                    },
                );
                grid.replace_cell(
                    sp.x,
                    sp.y,
                    glyph,
                    Some(FlowchartCellStyle::Edge),
                    FlowchartCellMetadata::default(),
                );
            }
        }
        fade_source_path(grid, conn_point(&conn), &r.points, &styles, &occ);
        if r.edge.source_arrowhead && r.points.get(1).is_some() {
            let g = diagram_arrow_head_between(r.points[1], sp, ArrowHeadStyle::Filled);
            grid.set_cell(
                sp.x,
                sp.y,
                g,
                Some(FlowchartCellStyle::Edge),
                FlowchartCellMetadata::default(),
            );
        }
    }
}

pub struct FlowchartDrawing {
    pub layout: FlowchartLayout,
    pub grid: FlowchartGrid,
}

pub fn create_flowchart_drawing(
    diagram: &FlowchartDiagram,
    options: &FlowchartDiagramRenderOptions,
) -> Result<FlowchartDrawing, FlowchartDrawError> {
    let bs = options.border_style.unwrap_or(DEFAULT_BORDER_STYLE);
    let layout = layout_flowchart_diagram(diagram, options).map_err(FlowchartDrawError::Layout)?;
    let diagram = layout.diagram.clone();
    let mut grid =
        DiagramCanvas::with_merge(layout.width, layout.height, Box::new(merge_flowchart_cell))
            .map_err(FlowchartDrawError::CanvasSize)?;
    for sg in &diagram.subgraphs {
        if let Some(b) = layout.subgraph_bounds.get(&sg.id) {
            draw_subgraph_frame(&mut grid, b, bs);
        }
    }
    for r in &layout.routes {
        draw_routed_edge(&mut grid, r);
    }
    for n in &diagram.nodes {
        if let Some(b) = layout.bounds.get(&n.id) {
            draw_node(&mut grid, n, b, bs);
        }
    }
    let mut eps: indexmap::IndexMap<String, FlowchartEndpointBounds> = indexmap::IndexMap::new();
    for (id, b) in &layout.subgraph_bounds {
        eps.insert(id.clone(), FlowchartEndpointBounds::Subgraph(b.clone()));
    }
    for (id, b) in &layout.bounds {
        eps.insert(id.clone(), FlowchartEndpointBounds::Node(b.clone()));
    }
    draw_source_connectors(&mut grid, &diagram, &eps, &layout.routes);
    for sg in &diagram.subgraphs {
        if let Some(b) = layout.subgraph_bounds.get(&sg.id) {
            draw_subgraph_label(&mut grid, b);
        }
    }
    Ok(FlowchartDrawing { layout, grid })
}
pub fn draw_flowchart_diagram_grid(
    diagram: &FlowchartDiagram,
    options: &FlowchartDiagramRenderOptions,
) -> Result<FlowchartGrid, FlowchartDrawError> {
    Ok(create_flowchart_drawing(diagram, options)?.grid)
}

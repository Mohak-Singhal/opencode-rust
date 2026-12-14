//! Port of upstream `flowchart/layout.ts`.
use super::labels::{
    flowchart_horizontal_label_rank_gap, flowchart_label_width, flowchart_route_label_layout,
    flowchart_vertical_branch_label_gap,
};
use super::options::FlowchartDiagramRenderOptions;
use super::routing::{
    avoid_flowchart_frame_borders, flowchart_source_connector, route_flowchart_edges,
};
use super::types::{
    FlowchartDiagram, FlowchartDirection, FlowchartEdge, FlowchartEdgeRoute,
    FlowchartEndpointBounds, FlowchartNode, FlowchartNodeBounds, FlowchartNodeSize, FlowchartPoint,
    FlowchartSubgraph, FlowchartSubgraphBounds, LabelSide,
};
use crate::merman::core::geometry::{
    DiagramBounds, Point, diagram_bounds_from_bounds, diagram_bounds_from_points, point,
    segment_between, segment_span, translate_diagram_bounds,
};
use crate::merman::core::text::{
    diagram_text_width, measure_diagram_text_box, split_diagram_lines,
};
use std::collections::{HashMap, HashSet};

mod bounds;
mod local;
mod ranked;
mod ranks;
mod top_level;

use bounds::{
    bounds_from_children, choose_subgraph_label_side, freeze_route_label_points, label_slot,
    node_bounds_translate, route_overlaps_slot, route_render_bounds, subgraph_bound_from_children,
    subgraph_route_bounds, translate_routes,
};
use local::{
    collect_subgraph_node_ids, edge_direction, layout_local_subgraph_directions,
    rank_graph_components, subgraph_contains_endpoint,
};
use ranked::layout_ranked_nodes;
use ranks::{
    floor_half, horizontal_rank_gaps, is_horizontal_direction, node_size, rank_nodes,
    vertical_rank_gaps,
};
pub use ranks::{normalize_positive_int, visual_length};
use top_level::{layout_subgraphs, separate_top_level_items};

pub const DEFAULT_MIN_NODE_GAP: i32 = 5;
pub const DEFAULT_MIN_BRANCH_LABEL_GAP: i32 = 12;
const DEFAULT_MAX_UNLABELED_RANK_WIDTH: i32 = 120;
pub const DEFAULT_MIN_RANK_GAP: i32 = 7;
pub const DEFAULT_MIN_VERTICAL_RANK_GAP: i32 = 4;
pub const COMPACT_MIN_RANK_GAP: i32 = 4;
pub const COMPACT_MIN_VERTICAL_RANK_GAP: i32 = 2;
const SUBGRAPH_PADDING_X: i32 = 2;
const SUBGRAPH_PADDING_TOP: i32 = 1;
const SUBGRAPH_PADDING_BOTTOM: i32 = 1;
const MIN_SUBGRAPH_VERTICAL_EDGE_GAP: i32 = 3;
const MIN_SUBGRAPH_HORIZONTAL_EDGE_GAP: i32 = 4;

pub type OrderedMap<K, V> = indexmap::IndexMap<K, V>;

#[derive(Clone, Debug)]
pub struct FlowchartLayout {
    pub diagram: FlowchartDiagram,
    pub bounds: OrderedMap<String, FlowchartNodeBounds>,
    pub routes: Vec<FlowchartEdgeRoute>,
    pub subgraph_bounds: OrderedMap<String, FlowchartSubgraphBounds>,
    pub width: i32,
    pub height: i32,
}

fn run_route(
    target: &FlowchartDiagram,
    bounds: &OrderedMap<String, FlowchartNodeBounds>,
    dir_diagram: &FlowchartDiagram,
    frames: Option<&OrderedMap<String, FlowchartSubgraphBounds>>,
    tw: Option<i32>,
    aligned: bool,
    locked: Option<&OrderedMap<usize, FlowchartEdgeRoute>>,
) -> Vec<FlowchartEdgeRoute> {
    route_flowchart_edges(
        target,
        bounds,
        &|e| edge_direction(dir_diagram, e),
        frames,
        tw,
        aligned,
        locked,
    )
}

fn layout_flowchart_with_direction(
    src: &FlowchartDiagram,
    options: &FlowchartDiagramRenderOptions,
    direction: FlowchartDirection,
    responsive_fallback: bool,
) -> Result<FlowchartLayout, String> {
    let mut diagram = src.clone();
    diagram.direction = direction;
    let horizontal = is_horizontal_direction(direction);
    let min_node_gap = normalize_positive_int(options.min_node_gap, DEFAULT_MIN_NODE_GAP);
    let req_gap = normalize_positive_int(
        options.min_rank_gap,
        if options.compact {
            if horizontal {
                COMPACT_MIN_RANK_GAP
            } else {
                COMPACT_MIN_VERTICAL_RANK_GAP
            }
        } else if horizontal {
            DEFAULT_MIN_RANK_GAP
        } else {
            DEFAULT_MIN_VERTICAL_RANK_GAP
        },
    );
    let sizes: OrderedMap<String, FlowchartNodeSize> = diagram
        .nodes
        .iter()
        .map(|n| (n.id.clone(), node_size(n)))
        .collect();
    let target_width: Option<i32> = if !horizontal {
        options.layout_max_width.map(|v| v.max(1))
    } else {
        None
    };
    let (mut bounds, ranked_wrapped) = layout_ranked_nodes(
        &diagram,
        direction,
        &sizes,
        min_node_gap,
        req_gap,
        target_width,
    );
    let responsive = layout_local_subgraph_directions(
        &diagram,
        &mut bounds,
        min_node_gap,
        req_gap,
        target_width,
    )?;
    let aligned = responsive_fallback || responsive || ranked_wrapped;
    let node_ids = diagram.node_ids();
    let has_sg_eps = diagram
        .edges
        .iter()
        .any(|e| !e.order_only && (!node_ids.contains(&e.from) || !node_ids.contains(&e.to)));
    let member_diagram = if has_sg_eps {
        let mut m = diagram.clone();
        m.edges
            .retain(|e| node_ids.contains(&e.from) && node_ids.contains(&e.to));
        m
    } else {
        diagram.clone()
    };
    let half_gap = (req_gap / 2).max(1);
    let mut sb: OrderedMap<String, FlowchartSubgraphBounds> = OrderedMap::default();
    let mut routes: Vec<FlowchartEdgeRoute>;
    if diagram.subgraphs.is_empty() {
        routes = run_route(
            &diagram,
            &bounds,
            &diagram,
            None,
            target_width,
            aligned,
            None,
        );
    } else {
        routes = run_route(
            &member_diagram,
            &bounds,
            &diagram,
            None,
            target_width,
            aligned,
            None,
        );
        sb = layout_subgraphs(&diagram, &bounds, &routes);
        let moved =
            separate_top_level_items(&diagram, &mut bounds, &mut sb, half_gap, target_width);
        if moved {
            routes = run_route(
                &member_diagram,
                &bounds,
                &diagram,
                None,
                target_width,
                aligned,
                None,
            );
            sb = layout_subgraphs(&diagram, &bounds, &routes);
        }
        routes = run_route(
            &member_diagram,
            &bounds,
            &diagram,
            Some(&sb),
            target_width,
            aligned,
            None,
        );
        sb = layout_subgraphs(&diagram, &bounds, &routes);
        let expanded =
            separate_top_level_items(&diagram, &mut bounds, &mut sb, half_gap, target_width);
        if expanded {
            routes = run_route(
                &member_diagram,
                &bounds,
                &diagram,
                Some(&sb),
                target_width,
                aligned,
                None,
            );
        }
        if has_sg_eps {
            let locked: OrderedMap<usize, FlowchartEdgeRoute> =
                routes.iter().map(|r| (r.edge.id, r.clone())).collect();
            for e in diagram.edges.clone() {
                if e.order_only || node_ids.contains(&e.from) {
                    continue;
                }
                let Some(sf) = sb.get(&e.from).cloned() else {
                    continue;
                };
                let Some(tb) = bounds
                    .get(&e.to)
                    .map(|b| b.rect())
                    .or_else(|| sb.get(&e.to).map(|b| b.rect()))
                else {
                    continue;
                };
                if sf.label_side != LabelSide::Top {
                    continue;
                }
                if !is_horizontal_direction(edge_direction(&diagram, &e))
                    && tb.center_y < sf.center_y
                {
                    let bot = label_slot(&sf, LabelSide::Bottom);
                    if !routes
                        .iter()
                        .any(|r| route_overlaps_slot(r, &sf, &bot, &node_ids))
                        && let Some(f) = sb.get_mut(&e.from)
                    {
                        f.label_side = LabelSide::Bottom;
                    }
                }
            }
            routes = run_route(
                &diagram,
                &bounds,
                &diagram,
                Some(&sb),
                target_width,
                aligned,
                Some(&locked),
            );
            let mut changes: Vec<(String, LabelSide)> = Vec::new();
            for (id, b) in sb.iter() {
                let ns = choose_subgraph_label_side(b, &routes, &node_ids);
                if ns != b.label_side {
                    changes.push((id.clone(), ns));
                }
            }
            let changed = !changes.is_empty();
            for (id, side) in changes {
                if let Some(b) = sb.get_mut(&id) {
                    b.label_side = side;
                }
            }
            if changed {
                routes = run_route(
                    &diagram,
                    &bounds,
                    &diagram,
                    Some(&sb),
                    target_width,
                    aligned,
                    Some(&locked),
                );
            }
        }
        avoid_flowchart_frame_borders(&mut routes, &bounds, &sb);
    }
    freeze_route_label_points(&mut routes);
    let mut all: Vec<DiagramBounds> = bounds.values().map(|b| b.rect()).collect();
    all.extend(sb.values().map(|b| b.rect()));
    all.extend(route_render_bounds(&routes));
    let min_l = all.iter().map(|b| b.left).min().unwrap_or(0).min(0);
    let min_t = all.iter().map(|b| b.top).min().unwrap_or(0).min(0);
    let (dx, dy) = ((-min_l).max(0), (-min_t).max(0));
    if dx > 0 || dy > 0 {
        for b in bounds.values_mut() {
            node_bounds_translate(b, dx, dy);
        }
        for b in sb.values_mut() {
            b.translate(dx, dy);
        }
        translate_routes(&mut routes, dx, dy);
    }
    let mut shifted: Vec<DiagramBounds> = bounds.values().map(|b| b.rect()).collect();
    shifted.extend(sb.values().map(|b| b.rect()));
    shifted.extend(route_render_bounds(&routes));
    let max_x = shifted
        .iter()
        .map(|b| b.left + b.width)
        .max()
        .unwrap_or(0)
        .max(0);
    let max_y = shifted
        .iter()
        .map(|b| b.top + b.height)
        .max()
        .unwrap_or(0)
        .max(0);
    Ok(FlowchartLayout {
        diagram,
        bounds,
        routes,
        subgraph_bounds: sb,
        width: max_x + 4,
        height: max_y + 4,
    })
}

pub fn layout_flowchart_diagram(
    src: &FlowchartDiagram,
    options: &FlowchartDiagramRenderOptions,
) -> Result<FlowchartLayout, String> {
    let direction = options.direction.unwrap_or(src.direction);
    let layout = layout_flowchart_with_direction(src, options, direction, false)?;
    let Some(mw) = options.layout_max_width else {
        return Ok(layout);
    };
    if !is_horizontal_direction(direction) || layout.width <= mw.max(1) {
        return Ok(layout);
    }
    layout_flowchart_with_direction(
        src,
        options,
        if direction == FlowchartDirection::Rl {
            FlowchartDirection::Bt
        } else {
            FlowchartDirection::Td
        },
        true,
    )
}

pub fn _unused_point(_p: Point) -> Point {
    point(_p.x, _p.y)
}

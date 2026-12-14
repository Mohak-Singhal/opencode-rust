//! What a rerouted edge must avoid: nodes, frames and their titles, other routes, and labels.

use super::super::collisions::{
    AllowedContact, endpoint_conflicts, endpoint_disjoint, label_intersects_bounds,
    label_intersects_frame, label_intersects_labels, label_intersects_route_paths,
    path_intersects_bounds, path_runs_along_frame, paths_intersect, route_intersects_labels,
};
use super::super::fan::subgraph_contains_member;
use super::super::frame::flowchart_source_connector;
use super::super::paths::subgraph_title_bounds;
use crate::merman::core::text::diagram_text_width;
use crate::merman::flowchart::labels::{FlowchartEdgeLabelLayout, flowchart_route_label_layout};
use crate::merman::flowchart::types::{
    FlowchartDiagram, FlowchartEdgeRoute, FlowchartEndpointBounds, FlowchartNodeBounds,
    FlowchartSubgraph, FlowchartSubgraphBounds,
};

/// The obstacles around one route, with the collision tests candidates are filtered by.
pub(super) struct Obstacles<'a> {
    route: &'a FlowchartEdgeRoute,
    pub(super) all_nodes: Vec<FlowchartNodeBounds>,
    pub(super) all_frames: Vec<FlowchartSubgraphBounds>,
    /// The frame of the innermost subgraph whose separate children hold the two endpoints.
    pub(super) owner_bounds: Option<FlowchartSubgraphBounds>,
    others: Vec<FlowchartEdgeRoute>,
    pub(super) other_labels: Vec<FlowchartEdgeLabelLayout>,
    /// The source's frame when the edge starts at a subgraph.
    source_sg: Option<FlowchartSubgraphBounds>,
}

/// The innermost subgraph holding both endpoints in different child subgraphs.
fn find_owner<'d>(
    route: &FlowchartEdgeRoute,
    diagram: &'d FlowchartDiagram,
) -> Option<&'d FlowchartSubgraph> {
    let sgs = &diagram.subgraphs;
    let contains = |sg: &FlowchartSubgraph, id: &str| subgraph_contains_member(sgs, sg, id);
    sgs.iter().rev().find(|sg| {
        if !contains(sg, &route.edge.from) || !contains(sg, &route.edge.to) {
            return false;
        }
        let children: Vec<&FlowchartSubgraph> = sgs
            .iter()
            .filter(|c| c.parent_id.as_deref() == Some(sg.id.as_str()))
            .collect();
        children
            .iter()
            .any(|c| c.id == route.edge.from || contains(c, &route.edge.from))
            && children
                .iter()
                .any(|c| c.id == route.edge.to || contains(c, &route.edge.to))
            && !children.iter().any(|c| {
                (c.id == route.edge.from || contains(c, &route.edge.from))
                    && (c.id == route.edge.to || contains(c, &route.edge.to))
            })
    })
}

impl<'a> Obstacles<'a> {
    pub(super) fn new(
        route: &'a FlowchartEdgeRoute,
        routes: &[FlowchartEdgeRoute],
        bounds: &indexmap::IndexMap<String, FlowchartNodeBounds>,
        sb: Option<&indexmap::IndexMap<String, FlowchartSubgraphBounds>>,
        route_index: usize,
        diagram: &FlowchartDiagram,
    ) -> Self {
        let all_nodes: Vec<FlowchartNodeBounds> = bounds.values().cloned().collect();
        let all_frames: Vec<FlowchartSubgraphBounds> = sb
            .map(|m| m.values().cloned().collect())
            .unwrap_or_default();
        let owner = find_owner(route, diagram);
        let owner_bounds: Option<FlowchartSubgraphBounds> =
            owner.and_then(|o| sb.and_then(|m| m.get(&o.id).cloned()));
        let others: Vec<FlowchartEdgeRoute> = routes
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != route_index)
            .map(|(_, r)| r.clone())
            .collect();
        let other_labels: Vec<FlowchartEdgeLabelLayout> = others
            .iter()
            .filter(|o| !o.edge.label.is_empty())
            .map(|o| flowchart_route_label_layout(o, diagram_text_width))
            .collect();
        let source_sg: Option<FlowchartSubgraphBounds> = if bounds.contains_key(&route.edge.from) {
            None
        } else {
            sb.and_then(|m| m.get(&route.edge.from).cloned())
        };
        Obstacles {
            route,
            all_nodes,
            all_frames,
            owner_bounds,
            others,
            other_labels,
            source_sg,
        }
    }

    /// The candidate touches or crosses the owner subgraph's frame.
    fn leaves_owner(&self, c: &FlowchartEdgeRoute) -> bool {
        let Some(ob) = &self.owner_bounds else {
            return false;
        };
        c.points.iter().any(|p| {
            p.x <= ob.left
                || p.x >= ob.left + ob.width - 1
                || p.y <= ob.top
                || p.y >= ob.top + ob.height - 1
        })
    }

    /// The candidate crosses a node other than at its own endpoints.
    fn intersects_node(&self, c: &FlowchartEdgeRoute) -> bool {
        let route = self.route;
        self.all_nodes.iter().any(|b| {
            let (is_s, is_t) = (b.id == route.edge.from, b.id == route.edge.to);
            let allowed = if is_s && is_t {
                Some(AllowedContact::Both)
            } else if is_s {
                Some(AllowedContact::Source)
            } else if is_t {
                Some(AllowedContact::Target)
            } else {
                None
            };
            path_intersects_bounds(&c.points, &b.rect(), allowed)
        })
    }

    /// The candidate leaves a source subgraph through its title.
    fn intersects_source_title(&self, c: &FlowchartEdgeRoute) -> bool {
        let Some(s) = &self.source_sg else {
            return false;
        };
        if s.label.is_empty() || c.points.is_empty() {
            return false;
        }
        let conn =
            flowchart_source_connector(&FlowchartEndpointBounds::Subgraph(s.clone()), c.points[0]);
        let t = subgraph_title_bounds(s);
        conn.y >= t.top
            && conn.y < t.top + t.height
            && conn.x >= t.left
            && conn.x < t.left + t.width
    }

    /// The candidate hits a node, a source title, or runs along or through a frame or its title.
    pub(super) fn intersects_structural(&self, c: &FlowchartEdgeRoute) -> bool {
        self.intersects_node(c)
            || self.intersects_source_title(c)
            || self.all_frames.iter().any(|b| {
                path_runs_along_frame(&c.points, b)
                    || (!b.label.is_empty()
                        && path_intersects_bounds(&c.points, &subgraph_title_bounds(b), None))
            })
    }

    /// A structural hit, or a conflict with another route's endpoints or path.
    fn intersects_routing(&self, c: &FlowchartEdgeRoute) -> bool {
        self.intersects_structural(c)
            || endpoint_conflicts(c, &self.others)
            || self.others.iter().any(|o| {
                endpoint_disjoint(&c.edge, &o.edge) && paths_intersect(&c.points, &o.points)
            })
    }

    /// Any obstacle, including the candidate's label against nodes, frames, labels and routes.
    pub(super) fn intersects_obstacle(&self, c: &FlowchartEdgeRoute) -> bool {
        let label = if c.edge.label.is_empty() {
            None
        } else {
            Some(flowchart_route_label_layout(c, diagram_text_width))
        };
        self.leaves_owner(c)
            || self.intersects_routing(c)
            || self
                .all_nodes
                .iter()
                .any(|b| label_intersects_bounds(label.as_ref(), &b.rect()))
            || self
                .all_frames
                .iter()
                .any(|b| label_intersects_frame(label.as_ref(), b))
            || label_intersects_labels(label.as_ref(), &self.other_labels)
            || label_intersects_route_paths(label.as_ref(), &self.others)
            || route_intersects_labels(c, &self.other_labels)
    }
}

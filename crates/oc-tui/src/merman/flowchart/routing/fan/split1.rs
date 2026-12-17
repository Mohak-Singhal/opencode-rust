use super::*;

pub(crate) fn route_horizontal_subgraph_exit_fan_in(
    diagram: &FlowchartDiagram,
    eps: &EndpointsMap,
    sb: Option<&indexmap::IndexMap<String, FlowchartSubgraphBounds>>,
    handled: &mut HashSet<usize>,
    routes: &mut Vec<FlowchartEdgeRoute>,
) {
    let Some(sb) = sb else { return };
    let mut groups: indexmap::IndexMap<
        String,
        Vec<(FlowchartEdge, FlowchartSubgraph, FlowchartEndpointBounds)>,
    > = indexmap::IndexMap::new();
    for e in &diagram.edges {
        if handled.contains(&e.id) {
            continue;
        }
        let Some(sg) = horizontal_exit_subgraph(diagram, e) else {
            continue;
        };
        let (Some(src), Some(_)) = (eps.get(&e.from), eps.get(&e.to)) else {
            continue;
        };
        groups
            .entry(format!("{}:{}", sg.id, e.to))
            .or_default()
            .push((e.clone(), sg.clone(), src.clone()));
    }
    for (_k, group) in groups {
        let sg = group[0].1.clone();
        let Some(sgb) = sb.get(&sg.id) else { continue };
        let Some(target) = eps.get(&group[0].0.to) else {
            continue;
        };
        let travel = if sg.direction == Some(FlowchartDirection::Rl) {
            Direction::Left
        } else {
            Direction::Right
        };
        let bus = if sg.direction == Some(FlowchartDirection::Rl) {
            sgb.left - BUS_CLEARANCE
        } else {
            sgb.left + sgb.width + BUS_CLEARANCE
        };
        let tsg = horizontal_entry_subgraph(diagram, &group[0].0);
        let tsb = tsg.and_then(|s| sb.get(&s.id));
        let below = target.center_y() >= sgb.center_y;
        let tp = if let Some(s) = tsg {
            port_for_travel(target, horiz_entry_travel(s), PortRole::Target)
        } else {
            endpoint_side_point(
                target,
                if below { Side::Top } else { Side::Bottom },
                PortRole::Target,
            )
        };
        let join = if let Some(tb) = tsb {
            horiz_join_y(sgb, tb)
        } else {
            horiz_exit_join_y(sgb, tp, below)
        };
        let entry = if let (Some(s), Some(tb)) = (tsg, tsb) {
            horiz_entry_lane(s, tb)
        } else {
            tp.x
        };
        for (e, _s, src) in &group {
            let sp = port_for_travel(src, travel, PortRole::Source);
            routes.push(FlowchartEdgeRoute::new(
                e.clone(),
                path_through(&[
                    sp,
                    Point { x: bus, y: sp.y },
                    Point { x: bus, y: join },
                    Point { x: entry, y: join },
                    Point { x: entry, y: tp.y },
                    tp,
                ]),
            ));
            handled.insert(e.id);
        }
    }
}

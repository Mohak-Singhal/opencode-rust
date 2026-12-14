//! Placement of ranked nodes and rank-crossing reduction sweeps.

use super::ranks::{
    horizontal_rank_gaps, is_horizontal_direction, rank_nodes, vertical_rank_gaps, visual_length,
};
use super::{DEFAULT_MAX_UNLABELED_RANK_WIDTH, DEFAULT_MIN_BRANCH_LABEL_GAP, OrderedMap};
use crate::merman::flowchart::labels::{
    flowchart_label_width, flowchart_vertical_branch_label_gap,
};
use crate::merman::flowchart::types::{
    FlowchartDiagram, FlowchartDirection, FlowchartEdge, FlowchartNode, FlowchartNodeBounds,
    FlowchartNodeSize,
};
use std::collections::{HashMap, HashSet};

pub(super) fn layout_ranked_nodes(
    diagram: &FlowchartDiagram,
    direction: FlowchartDirection,
    sizes: &OrderedMap<String, FlowchartNodeSize>,
    min_node_gap: i32,
    req_gap: i32,
    target_width: Option<i32>,
) -> (OrderedMap<String, FlowchartNodeBounds>, bool) {
    let horizontal = is_horizontal_direction(direction);
    let ranks = rank_nodes(diagram);
    let max_rank = ranks.values().copied().max().unwrap_or(0).max(0);
    let mut by_index: OrderedMap<i32, Vec<FlowchartNode>> = OrderedMap::default();
    let mut nr: OrderedMap<String, i32> = OrderedMap::default();
    for n in &diagram.nodes {
        let rank = ranks.get(&n.id).copied().unwrap_or(0);
        let norm = if direction == FlowchartDirection::Rl || direction == FlowchartDirection::Bt {
            max_rank - rank
        } else {
            rank
        };
        nr.insert(n.id.clone(), norm);
        by_index.entry(norm).or_default().push(n.clone());
    }
    reduce_rank_crossings(diagram, &ranks, &nr, &mut by_index);
    let mut keys: Vec<i32> = by_index.keys().copied().collect();
    keys.sort();
    let rl = RankLayout {
        diagram,
        by_index: &by_index,
        nr: &nr,
        keys: &keys,
        sizes,
        min_node_gap,
    };
    if horizontal {
        let hgaps = horizontal_rank_gaps(diagram, &nr, &keys, req_gap);
        (rl.place_columns(&hgaps), false)
    } else {
        let vgaps = vertical_rank_gaps(diagram, &nr, &keys, req_gap);
        let mut wrapped = false;
        let rank_bands: Vec<(Vec<Band>, i32)> = keys
            .iter()
            .map(|rank| rl.rank_bands(*rank, target_width, &mut wrapped))
            .collect();
        (rl.place_bands(&rank_bands, &vgaps), wrapped)
    }
}

/// Nodes grouped into normalized ranks, with what placing them needs.
struct RankLayout<'a> {
    diagram: &'a FlowchartDiagram,
    by_index: &'a OrderedMap<i32, Vec<FlowchartNode>>,
    /// Normalized rank of each node.
    nr: &'a OrderedMap<String, i32>,
    /// Sorted rank keys.
    keys: &'a [i32],
    sizes: &'a OrderedMap<String, FlowchartNodeSize>,
    min_node_gap: i32,
}

/// One row of nodes within a rank of a vertical layout (ranks wrap into several rows at a target width).
struct Band {
    nodes: Vec<FlowchartNode>,
    width: i32,
    height: i32,
}

impl RankLayout<'_> {
    fn bounds_at(&self, n: &FlowchartNode, left: i32, top: i32) -> FlowchartNodeBounds {
        let sz = self
            .sizes
            .get(&n.id)
            .expect("sizes has an entry for every ranked node")
            .clone();
        FlowchartNodeBounds {
            id: n.id.clone(),
            width: sz.width,
            height: sz.height,
            lines: sz.lines.clone(),
            left,
            top,
            center_x: left + sz.width / 2,
            center_y: top + sz.height / 2,
        }
    }

    /// Horizontal layouts: one centered column per rank, separated by `hgaps`.
    fn place_columns(&self, hgaps: &[i32]) -> OrderedMap<String, FlowchartNodeBounds> {
        let (by_index, keys, sizes, min_node_gap) =
            (self.by_index, self.keys, self.sizes, self.min_node_gap);
        let mut bounds: OrderedMap<String, FlowchartNodeBounds> = OrderedMap::default();
        let colw: Vec<i32> = keys
            .iter()
            .map(|k| {
                by_index
                    .get(k)
                    .expect("keys come from by_index")
                    .iter()
                    .map(|n| {
                        sizes
                            .get(&n.id)
                            .expect("sizes has an entry for every ranked node")
                            .width
                    })
                    .max()
                    .unwrap_or(0)
            })
            .collect();
        let colh: Vec<i32> = keys
            .iter()
            .map(|k| {
                let nodes = by_index.get(k).expect("keys come from by_index");
                nodes
                    .iter()
                    .map(|n| {
                        sizes
                            .get(&n.id)
                            .expect("sizes has an entry for every ranked node")
                            .height
                    })
                    .sum::<i32>()
                    + (nodes.len().saturating_sub(1) as i32 * min_node_gap).max(0)
            })
            .collect();
        let canvas_h = colh.iter().copied().max().unwrap_or(1).max(1);
        let baseline = canvas_h / 2;
        let mut x = 0i32;
        for ri in 0..keys.len() {
            let nodes = by_index
                .get(&keys[ri])
                .expect("keys come from by_index")
                .clone();
            let cw = colw[ri];
            let mut y = baseline - colh[ri] / 2;
            for n in &nodes {
                let sz = sizes
                    .get(&n.id)
                    .expect("sizes has an entry for every ranked node");
                let left = x + (cw - sz.width) / 2;
                bounds.insert(n.id.clone(), self.bounds_at(n, left, y));
                y += sz.height + min_node_gap;
            }
            x += cw + hgaps.get(ri).copied().unwrap_or(0);
        }
        bounds
    }

    /// Roomy node gap of a vertical rank: wide enough for its edge labels.
    fn vertical_node_gap(&self, rank: i32) -> i32 {
        let (diagram, nr, sizes, min_node_gap) =
            (self.diagram, self.nr, self.sizes, self.min_node_gap);
        let spacious = min_node_gap.max(DEFAULT_MIN_BRANCH_LABEL_GAP);
        let widest_unlabeled = self
            .by_index
            .values()
            .map(|nodes| {
                nodes
                    .iter()
                    .map(|n| sizes.get(&n.id).map(|s| s.width).unwrap_or(0))
                    .sum::<i32>()
                    + (nodes.len().saturating_sub(1) as i32 * spacious).max(0)
            })
            .max()
            .unwrap_or(0)
            .max(0);
        let widest = diagram
            .edges
            .iter()
            .filter(|e| {
                !e.label.is_empty()
                    && (nr.get(&e.from).copied() == Some(rank)
                        || nr.get(&e.to).copied() == Some(rank))
            })
            .map(|e| flowchart_label_width(&e.label, visual_length))
            .max()
            .unwrap_or(0)
            .max(0);
        if widest > 0 {
            spacious.max(flowchart_vertical_branch_label_gap(widest))
        } else if widest_unlabeled > DEFAULT_MAX_UNLABELED_RANK_WIDTH {
            min_node_gap
        } else {
            spacious
        }
    }

    /// Whether the rank's labeled edges fan in or out within one group, so labels need separate lanes.
    fn rank_needs_lanes(&self, rank: i32) -> bool {
        let (diagram, nr) = (self.diagram, self.nr);
        let labeled: Vec<&FlowchartEdge> = diagram
            .edges
            .iter()
            .filter(|e| {
                !e.label.is_empty()
                    && (nr.get(&e.from).copied() == Some(rank)
                        || nr.get(&e.to).copied() == Some(rank))
            })
            .collect();
        labeled.len() > 1
            && labeled.iter().any(|e| {
                let targets: HashSet<String> = labeled
                    .iter()
                    .filter(|c| c.from == e.from)
                    .map(|c| c.to.clone())
                    .collect();
                let sources: HashSet<String> = labeled
                    .iter()
                    .filter(|c| c.to == e.to)
                    .map(|c| c.from.clone())
                    .collect();
                let grouped = |ids: &[String]| {
                    diagram.subgraphs.is_empty()
                        || diagram
                            .subgraphs
                            .iter()
                            .any(|sg| ids.iter().all(|id| sg.node_ids.iter().any(|n| n == id)))
                };
                let mut wf = vec![e.from.clone()];
                wf.extend(targets.iter().cloned());
                let mut wt = vec![e.to.clone()];
                wt.extend(sources.iter().cloned());
                (targets.len() > 1 && grouped(&wf)) || (sources.len() > 1 && grouped(&wt))
            })
    }

    /// The rank's nodes as rows wrapped at `target_width`, and the node gap used; sets `wrapped` on a wrap.
    fn rank_bands(
        &self,
        rank: i32,
        target_width: Option<i32>,
        wrapped: &mut bool,
    ) -> (Vec<Band>, i32) {
        let (sizes, min_node_gap) = (self.sizes, self.min_node_gap);
        let nodes = self
            .by_index
            .get(&rank)
            .expect("rank comes from by_index keys")
            .clone();
        let roomy = self.vertical_node_gap(rank);
        let natural: i32 = nodes
            .iter()
            .map(|n| {
                sizes
                    .get(&n.id)
                    .expect("sizes has an entry for every ranked node")
                    .width
            })
            .sum::<i32>()
            + (nodes.len().saturating_sub(1) as i32 * roomy).max(0);
        let needs_lanes = self.rank_needs_lanes(rank);
        let node_gap = if let Some(tw) = target_width
            && natural > tw
            && (!needs_lanes || self.diagram.subgraphs.is_empty())
        {
            min_node_gap
        } else {
            roomy
        };
        let mut bands: Vec<Band> = Vec::new();
        for n in &nodes {
            let sz = sizes
                .get(&n.id)
                .expect("sizes has an entry for every ranked node")
                .clone();
            let cur_w = bands.last().map(|b| b.width + node_gap + sz.width);
            if bands.last().is_some()
                && let Some(tw) = target_width
                && cur_w.unwrap_or(0) > tw
            {
                *wrapped = true;
                bands.push(Band {
                    nodes: vec![n.clone()],
                    width: sz.width,
                    height: sz.height,
                });
                continue;
            }
            match bands.last_mut() {
                None => bands.push(Band {
                    nodes: vec![n.clone()],
                    width: sz.width,
                    height: sz.height,
                }),
                Some(c) => {
                    c.nodes.push(n.clone());
                    c.width = cur_w.unwrap_or(sz.width);
                    c.height = c.height.max(sz.height);
                }
            }
        }
        (bands, node_gap)
    }

    /// Vertical layouts: stacks each rank's centered rows, separated by `vgaps`.
    fn place_bands(
        &self,
        rank_bands: &[(Vec<Band>, i32)],
        vgaps: &[i32],
    ) -> OrderedMap<String, FlowchartNodeBounds> {
        let (sizes, min_node_gap) = (self.sizes, self.min_node_gap);
        let mut bounds: OrderedMap<String, FlowchartNodeBounds> = OrderedMap::default();
        let canvas_w = rank_bands
            .iter()
            .flat_map(|(bs, _)| bs.iter().map(|b| b.width))
            .max()
            .unwrap_or(1)
            .max(1);
        let mut y = 0i32;
        for ((bands, node_gap), vgap) in rank_bands
            .iter()
            .take(self.keys.len())
            .zip(vgaps.iter().chain(std::iter::repeat(&0)))
        {
            for (bi, band) in bands.iter().enumerate() {
                let mut x = (canvas_w - band.width) / 2;
                for n in &band.nodes {
                    let sz = sizes
                        .get(&n.id)
                        .expect("sizes has an entry for every ranked node");
                    let top = y + (band.height - sz.height) / 2;
                    bounds.insert(n.id.clone(), self.bounds_at(n, x, top));
                    x += sz.width + node_gap;
                }
                y += band.height
                    + if bi + 1 < bands.len() {
                        min_node_gap
                    } else {
                        0
                    };
            }
            y += *vgap;
        }
        bounds
    }
}

const CROSSING_SWEEPS: usize = 8;
#[derive(Clone, Debug)]
pub(super) struct RankLink {
    layer: usize,
    upper: String,
    lower: String,
}
fn reduce_rank_crossings(
    diagram: &FlowchartDiagram,
    ranks: &OrderedMap<String, i32>,
    nr: &OrderedMap<String, i32>,
    by_index: &mut OrderedMap<i32, Vec<FlowchartNode>>,
) {
    if !diagram.subgraphs.is_empty() {
        return;
    }
    let mut keys: Vec<i32> = by_index.keys().copied().collect();
    keys.sort();
    let layer_of: HashMap<i32, usize> = keys.iter().enumerate().map(|(i, r)| (*r, i)).collect();
    let mut links: Vec<RankLink> = Vec::new();
    for e in &diagram.edges {
        let (Some(fr), Some(tr)) = (ranks.get(&e.from), ranks.get(&e.to)) else {
            continue;
        };
        if e.order_only || *tr != *fr + 1 {
            continue;
        }
        let (Some(&f), Some(&t)) = (nr.get(&e.from), nr.get(&e.to)) else {
            continue;
        };
        if (f - t).abs() != 1 {
            continue;
        }
        if f < t {
            links.push(RankLink {
                layer: layer_of[&f],
                upper: e.from.clone(),
                lower: e.to.clone(),
            });
        } else {
            links.push(RankLink {
                layer: layer_of[&t],
                upper: e.to.clone(),
                lower: e.from.clone(),
            });
        }
    }
    let original: Vec<Vec<String>> = keys
        .iter()
        .map(|k| {
            by_index
                .get(k)
                .expect("keys come from by_index")
                .iter()
                .map(|n| n.id.clone())
                .collect()
        })
        .collect();
    let initial = layer_crossings(&original, &links);
    if initial == 0 {
        return;
    }
    let mut current = original.clone();
    let mut best = original.clone();
    let mut best_c = initial;
    for sweep in 0..CROSSING_SWEEPS {
        current = sweep_layers(&current, &links, sweep % 2 == 0);
        let c = layer_crossings(&current, &links);
        if c < best_c {
            best = current.clone();
            best_c = c;
        }
    }
    if best == original {
        return;
    }
    let by_id: HashMap<String, FlowchartNode> = diagram
        .nodes
        .iter()
        .map(|n| (n.id.clone(), n.clone()))
        .collect();
    for (i, k) in keys.iter().enumerate() {
        by_index.insert(
            *k,
            best[i]
                .iter()
                .filter_map(|id| by_id.get(id).cloned())
                .collect(),
        );
    }
}
fn sweep_layers(layers: &[Vec<String>], links: &[RankLink], down: bool) -> Vec<Vec<String>> {
    let mut next: Vec<Vec<String>> = layers.to_vec();
    let order: Vec<usize> = if down {
        (1..next.len()).collect()
    } else {
        let mut v: Vec<usize> = (0..next.len().saturating_sub(1)).collect();
        v.reverse();
        v
    };
    for index in order {
        let fixed_idx = if down { index - 1 } else { index + 1 };
        let fixed = next[fixed_idx].clone();
        let fpos = |id: &str| {
            fixed
                .iter()
                .position(|c| c == id)
                .map(|p| p as i32)
                .unwrap_or(-1)
        };
        let mut keys: HashMap<String, f64> = HashMap::new();
        for (pos, id) in next[index].iter().enumerate() {
            let neigh: Vec<i32> = links
                .iter()
                .filter_map(|l| {
                    if down && l.layer == index - 1 && l.lower == *id {
                        Some(fpos(&l.upper))
                    } else if !down && l.layer == index && l.upper == *id {
                        Some(fpos(&l.lower))
                    } else {
                        None
                    }
                })
                .collect();
            let k = if neigh.is_empty() {
                pos as f64
            } else {
                neigh.iter().sum::<i32>() as f64 / neigh.len() as f64
            };
            keys.insert(id.clone(), k);
        }
        next[index].sort_by(|a, b| {
            keys.get(a)
                .copied()
                .unwrap_or(0.0)
                .partial_cmp(&keys.get(b).copied().unwrap_or(0.0))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
    }
    next
}
fn layer_crossings(layers: &[Vec<String>], links: &[RankLink]) -> i32 {
    let mut pos: HashMap<String, i32> = HashMap::new();
    for layer in layers {
        for (i, id) in layer.iter().enumerate() {
            pos.insert(id.clone(), i as i32);
        }
    }
    let mut total = 0;
    for (i, l) in links.iter().enumerate() {
        for o in links.iter().skip(i + 1) {
            if o.layer == l.layer
                && (pos[&l.upper] - pos[&o.upper]) * (pos[&l.lower] - pos[&o.lower]) < 0
            {
                total += 1;
            }
        }
    }
    total
}

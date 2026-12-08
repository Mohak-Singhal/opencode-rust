//! Port of upstream `state/search.ts`.
use crate::merman::core::geometry::DiagramPoint;
use crate::merman::core::spatial::{SpatialIndex, SpatialRole};
use std::collections::{HashMap, HashSet};

pub const MAX_RENDER_SEARCH_VISITS: i64 = 250_000;

#[derive(Clone, Copy, Debug)]
pub struct StateSearchBudget {
    pub remaining: i64,
}
pub fn create_state_search_budget() -> StateSearchBudget {
    StateSearchBudget {
        remaining: MAX_RENDER_SEARCH_VISITS,
    }
}

#[derive(Clone, Debug)]
pub struct StateSearchSpace {
    pub blocked: HashSet<String>,
    pub min_x: i32,
    pub min_y: i32,
    pub max_x: i32,
    pub max_y: i32,
}

pub fn create_state_search_space<F: Fn(SpatialRole) -> i32>(
    space: &SpatialIndex,
    clearance: F,
) -> StateSearchSpace {
    let mut blocked: HashSet<String> = HashSet::new();
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (0, 0, 0, 0);
    for claim in &space.claims {
        let padding = clearance(claim.role);
        for span in &claim.spans {
            for y in span.y - padding..=span.y + padding {
                for x in span.from_x - padding..=span.to_x + padding {
                    blocked.insert(format!("{x}:{y}"));
                    min_x = min_x.min(x);
                    min_y = min_y.min(y);
                    max_x = max_x.max(x);
                    max_y = max_y.max(y);
                }
            }
        }
    }
    StateSearchSpace {
        blocked,
        min_x,
        min_y,
        max_x,
        max_y,
    }
}

fn key(p: DiagramPoint) -> String {
    format!("{}:{}", p.x, p.y)
}

pub fn find_state_manhattan_path<F: Fn(DiagramPoint) -> bool>(
    starts: &[DiagramPoint],
    goal: DiagramPoint,
    space: &StateSearchSpace,
    bounds: &StateSearchSpace,
    budget: &mut StateSearchBudget,
    is_free: F,
) -> Option<Vec<DiagramPoint>> {
    let mut queue: Vec<DiagramPoint> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for s in starts.iter().filter(|s| is_free(**s)) {
        let k = key(*s);
        if seen.insert(k) {
            queue.push(*s);
        }
    }
    let mut parents: HashMap<String, Option<String>> = HashMap::new();
    let mut points: HashMap<String, DiagramPoint> = HashMap::new();
    for p in &queue {
        parents.insert(key(*p), None);
        points.insert(key(*p), *p);
    }
    let mut cursor = 0usize;
    while cursor < queue.len() && budget.remaining > 0 {
        let current = queue[cursor];
        cursor += 1;
        budget.remaining -= 1;
        if current.x == goal.x && current.y == goal.y {
            break;
        }
        let dx = (goal.x - current.x).signum();
        let dy = (goal.y - current.y).signum();
        let mut candidates: Vec<DiagramPoint> = Vec::new();
        if dx != 0 {
            candidates.push(DiagramPoint {
                x: current.x + dx,
                y: current.y,
            });
        }
        if dy != 0 {
            candidates.push(DiagramPoint {
                x: current.x,
                y: current.y + dy,
            });
        }
        candidates.push(DiagramPoint {
            x: current.x + 1,
            y: current.y,
        });
        candidates.push(DiagramPoint {
            x: current.x,
            y: current.y + 1,
        });
        candidates.push(DiagramPoint {
            x: current.x - 1,
            y: current.y,
        });
        candidates.push(DiagramPoint {
            x: current.x,
            y: current.y - 1,
        });
        for cand in candidates {
            if cand.x < bounds.min_x
                || cand.x > bounds.max_x
                || cand.y < bounds.min_y
                || cand.y > bounds.max_y
            {
                continue;
            }
            let k = key(cand);
            if parents.contains_key(&k) || !is_free(cand) {
                continue;
            }
            parents.insert(k.clone(), Some(key(current)));
            points.insert(k, cand);
            queue.push(cand);
        }
    }
    if !parents.contains_key(&key(goal)) {
        return None;
    }
    let mut path: Vec<DiagramPoint> = Vec::new();
    let mut cur: Option<String> = Some(key(goal));
    while let Some(k) = cur {
        path.push(points[&k]);
        cur = parents.get(&k).cloned().flatten();
    }
    path.reverse();
    let _ = space;
    Some(path)
}

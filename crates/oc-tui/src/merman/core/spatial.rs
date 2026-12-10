//! Port of upstream `core/spatial.ts`.
use super::geometry::{DiagramBounds, DiagramPoint, orthogonal_path_points};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SpatialRole {
    Body,
    Boundary,
    Terminal,
    Route,
    Label,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpatialSpan {
    pub y: i32,
    pub from_x: i32,
    pub to_x: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpatialClaim {
    pub id: String,
    pub owner: String,
    pub role: SpatialRole,
    pub spans: Vec<SpatialSpan>,
}

#[derive(Clone, Debug)]
pub struct SpatialContact {
    pub owner: String,
    pub points: Vec<DiagramPoint>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpatialConflict {
    pub moving: SpatialClaim,
    pub existing: SpatialClaim,
    pub point: DiagramPoint,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SpatialClearance {
    pub x: i32,
    pub y: i32,
}

#[derive(Clone, Debug, Default)]
pub enum SpatialClearancePolicy {
    #[default]
    None,
    Uniform(i32),
    Point(SpatialClearance),
    ByRole(HashMap<SpatialRole, SpatialClearance>),
}
impl SpatialClearancePolicy {
    pub fn uniform(v: i32) -> Self {
        Self::Uniform(v)
    }
}

#[derive(Clone, Debug, Default)]
pub struct SpatialCollisionPolicy {
    pub contacts: Vec<SpatialContact>,
    pub clearance: SpatialClearancePolicy,
}

fn normalized_span(y: i32, f: i32, t: i32) -> SpatialSpan {
    SpatialSpan {
        y,
        from_x: f.min(t),
        to_x: f.max(t),
    }
}

pub fn spatial_rect_spans(b: &DiagramBounds) -> Result<Vec<SpatialSpan>, String> {
    if b.width <= 0 || b.height <= 0 {
        return Err("Spatial bounds must have positive dimensions".into());
    }
    Ok((0..b.height)
        .map(|o| normalized_span(b.top + o, b.left, b.left + b.width - 1))
        .collect())
}

pub fn spatial_path_spans(points: &[DiagramPoint]) -> Result<Vec<SpatialSpan>, String> {
    for (i, p) in points.iter().enumerate() {
        if i > 0 && p.x != points[i - 1].x && p.y != points[i - 1].y {
            return Err("Spatial paths must be orthogonal".into());
        }
    }
    let mut cells: HashMap<i32, HashSet<i32>> = HashMap::new();
    if points.len() == 1 {
        cells.entry(points[0].y).or_default().insert(points[0].x);
    }
    for p in orthogonal_path_points(points) {
        cells.entry(p.y).or_default().insert(p.x);
    }
    let mut rows: Vec<_> = cells.into_iter().collect();
    rows.sort_by_key(|(y, _)| *y);
    let mut out = Vec::new();
    for (y, xs) in rows {
        let mut s: Vec<i32> = xs.into_iter().collect();
        s.sort();
        if s.is_empty() {
            continue;
        }
        let (mut st, mut en) = (s[0], s[0]);
        for x in s.iter().skip(1) {
            if *x == en + 1 {
                en = *x;
                continue;
            }
            out.push(normalized_span(y, st, en));
            st = *x;
            en = *x;
        }
        out.push(normalized_span(y, st, en));
    }
    Ok(out)
}

pub fn spatial_rect_claim(
    id: &str,
    owner: &str,
    role: SpatialRole,
    b: &DiagramBounds,
) -> Result<SpatialClaim, String> {
    Ok(SpatialClaim {
        id: id.into(),
        owner: owner.into(),
        role,
        spans: spatial_rect_spans(b)?,
    })
}
pub fn spatial_path_claim(
    id: &str,
    owner: &str,
    role: SpatialRole,
    p: &[DiagramPoint],
) -> Result<SpatialClaim, String> {
    Ok(SpatialClaim {
        id: id.into(),
        owner: owner.into(),
        role,
        spans: spatial_path_spans(p)?,
    })
}

fn same_claim(a: &SpatialClaim, b: &SpatialClaim) -> bool {
    a.id == b.id
        && a.owner == b.owner
        && a.role == b.role
        && a.spans.len() == b.spans.len()
        && a.spans
            .iter()
            .zip(&b.spans)
            .all(|(x, y)| x.y == y.y && x.from_x == y.from_x && x.to_x == y.to_x)
}
fn point_is_contact(p: DiagramPoint, e: &SpatialClaim, c: &[SpatialContact]) -> bool {
    c.iter()
        .any(|ct| ct.owner == e.owner && ct.points.iter().any(|x| x.x == p.x && x.y == p.y))
}
fn roles_may_overlap(m: &SpatialClaim, e: &SpatialClaim) -> bool {
    m.owner == e.owner || (m.role == SpatialRole::Route && e.role == SpatialRole::Route)
}

#[derive(Clone, Debug)]
pub struct SpatialIndex {
    pub claims: Vec<SpatialClaim>,
}
impl SpatialIndex {
    pub fn empty() -> Self {
        Self { claims: vec![] }
    }
    fn new(mut claims: Vec<SpatialClaim>) -> Self {
        for c in claims.iter_mut() {
            c.spans.sort_by(|a, b| {
                a.y.cmp(&b.y)
                    .then(a.from_x.cmp(&b.from_x))
                    .then(a.to_x.cmp(&b.to_x))
            });
        }
        claims.sort_by(|a, b| a.id.cmp(&b.id));
        Self { claims }
    }
    pub fn add(&self, claims: &[SpatialClaim]) -> Result<Self, String> {
        self.overlay(&Self::new(claims.to_vec()))
    }
    pub fn overlay(&self, other: &Self) -> Result<Self, String> {
        let mut map: indexmap::IndexMap<String, SpatialClaim> = indexmap::IndexMap::new();
        for c in &self.claims {
            map.insert(c.id.clone(), c.clone());
        }
        for c in &other.claims {
            if let Some(e) = map.get(&c.id)
                && !same_claim(e, c)
            {
                return Err(format!("Conflicting spatial claim id: {}", c.id));
            }
            map.insert(c.id.clone(), c.clone());
        }
        Ok(Self::new(map.into_values().collect()))
    }
    fn configured(p: &SpatialCollisionPolicy, role: SpatialRole) -> Option<SpatialClearance> {
        match &p.clearance {
            SpatialClearancePolicy::None => None,
            SpatialClearancePolicy::Uniform(v) => Some(SpatialClearance { x: *v, y: *v }),
            SpatialClearancePolicy::Point(c) => Some(*c),
            SpatialClearancePolicy::ByRole(m) => m.get(&role).copied(),
        }
    }
    pub fn conflicts(
        &self,
        moving: &SpatialClaim,
        policy: &SpatialCollisionPolicy,
    ) -> Result<Vec<SpatialConflict>, String> {
        let mut out = Vec::new();
        for existing in &self.claims {
            if roles_may_overlap(moving, existing) {
                continue;
            }
            let cl = Self::configured(policy, existing.role).unwrap_or_default();
            if cl.x < 0 || cl.y < 0 {
                return Err("Spatial clearance cannot be negative".into());
            }
            for ms in &moving.spans {
                for dy in -cl.y..=cl.y {
                    let inf = SpatialSpan {
                        y: ms.y + dy,
                        from_x: ms.from_x - cl.x,
                        to_x: ms.to_x + cl.x,
                    };
                    for es in &existing.spans {
                        if inf.y != es.y {
                            continue;
                        }
                        for x in inf.from_x.max(es.from_x)..=inf.to_x.min(es.to_x) {
                            let pt = DiagramPoint { x, y: inf.y };
                            let occ = moving
                                .spans
                                .iter()
                                .any(|s| s.y == pt.y && pt.x >= s.from_x && pt.x <= s.to_x);
                            if !(occ && point_is_contact(pt, existing, &policy.contacts)) {
                                out.push(SpatialConflict {
                                    moving: moving.clone(),
                                    existing: existing.clone(),
                                    point: pt,
                                });
                            }
                        }
                    }
                }
            }
        }
        Ok(out)
    }
    pub fn is_free(
        &self,
        claim: &SpatialClaim,
        p: &SpatialCollisionPolicy,
    ) -> Result<bool, String> {
        Ok(self.conflicts(claim, p)?.is_empty())
    }
}

pub fn spatial_first_fit<T: Clone>(
    index: &SpatialIndex,
    cands: &[(SpatialClaim, T)],
    p: &SpatialCollisionPolicy,
) -> Result<Option<T>, String> {
    for (c, v) in cands {
        if index.is_free(c, p)? {
            return Ok(Some(v.clone()));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::merman::core::geometry::{diagram_bounds_from_rect, point};
    fn rect(l: i32, t: i32, w: i32, h: i32) -> DiagramBounds {
        diagram_bounds_from_rect(l, t, w, h)
    }
    fn pt(x: i32, y: i32) -> DiagramPoint {
        point(x, y)
    }
    #[test]
    fn composition() {
        let body =
            spatial_rect_claim("body", "node:A", SpatialRole::Body, &rect(2, 1, 4, 3)).unwrap();
        let label =
            spatial_rect_claim("label", "edge:A-B", SpatialRole::Label, &rect(8, 1, 5, 1)).unwrap();
        let route = spatial_path_claim(
            "route",
            "edge:A-B",
            SpatialRole::Route,
            &[pt(5, 2), pt(10, 2)],
        )
        .unwrap();
        let e = SpatialIndex::empty();
        let a = e.add(std::slice::from_ref(&body)).unwrap();
        let b = e.add(std::slice::from_ref(&label)).unwrap();
        let c = e.add(std::slice::from_ref(&route)).unwrap();
        assert_eq!(e.overlay(&a).unwrap().claims, a.claims);
        assert_eq!(a.overlay(&b).unwrap().claims, b.overlay(&a).unwrap().claims);
        assert_eq!(
            a.overlay(&b).unwrap().overlay(&c).unwrap().claims,
            a.overlay(&b.overlay(&c).unwrap()).unwrap().claims
        );
        assert_eq!(a.overlay(&a).unwrap().claims, a.claims);
    }
    #[test]
    fn route_vs_body() {
        let body =
            spatial_rect_claim("body", "node:A", SpatialRole::Body, &rect(2, 1, 4, 3)).unwrap();
        let route = spatial_path_claim(
            "route",
            "edge:A-B",
            SpatialRole::Route,
            &[pt(5, 2), pt(10, 2)],
        )
        .unwrap();
        let idx = SpatialIndex::empty().add(&[body, route]).unwrap();
        let cb = spatial_path_claim("cb", "edge:C-D", SpatialRole::Route, &[pt(0, 2), pt(8, 2)])
            .unwrap();
        let cr = spatial_path_claim("cr", "edge:C-D", SpatialRole::Route, &[pt(7, 0), pt(7, 4)])
            .unwrap();
        let p = SpatialCollisionPolicy::default();
        assert!(!idx.is_free(&cb, &p).unwrap());
        assert!(idx.is_free(&cr, &p).unwrap());
    }
    #[test]
    fn contacts() {
        let body =
            spatial_rect_claim("body", "node:A", SpatialRole::Body, &rect(2, 1, 4, 3)).unwrap();
        let cand = spatial_path_claim(
            "cand",
            "edge:B-A",
            SpatialRole::Route,
            &[pt(0, 2), pt(2, 2)],
        )
        .unwrap();
        let idx = SpatialIndex::empty().add(&[body]).unwrap();
        assert!(
            !idx.is_free(&cand, &SpatialCollisionPolicy::default())
                .unwrap()
        );
        let p = SpatialCollisionPolicy {
            contacts: vec![SpatialContact {
                owner: "node:A".into(),
                points: vec![pt(2, 2)],
            }],
            ..Default::default()
        };
        assert!(idx.is_free(&cand, &p).unwrap());
    }
    #[test]
    fn first_fit() {
        let body =
            spatial_rect_claim("body", "node:A", SpatialRole::Body, &rect(2, 1, 4, 3)).unwrap();
        let blocked =
            spatial_rect_claim("blocked", "label:B", SpatialRole::Label, &rect(3, 2, 2, 1))
                .unwrap();
        let clear =
            spatial_rect_claim("clear", "label:B", SpatialRole::Label, &rect(7, 2, 2, 1)).unwrap();
        let idx = SpatialIndex::empty().add(&[body]).unwrap();
        assert_eq!(
            spatial_first_fit(
                &idx,
                &[(blocked, "blocked"), (clear, "clear")],
                &SpatialCollisionPolicy::default()
            )
            .unwrap(),
            Some("clear")
        );
    }
    #[test]
    fn clearance() {
        let body =
            spatial_rect_claim("body", "node:A", SpatialRole::Body, &rect(2, 1, 4, 3)).unwrap();
        let r =
            spatial_rect_claim("right", "label:B", SpatialRole::Label, &rect(6, 1, 2, 1)).unwrap();
        let b =
            spatial_rect_claim("below", "label:C", SpatialRole::Label, &rect(2, 4, 2, 1)).unwrap();
        let idx = SpatialIndex::empty().add(&[body]).unwrap();
        assert!(idx.is_free(&r, &SpatialCollisionPolicy::default()).unwrap());
        let one = SpatialCollisionPolicy {
            clearance: SpatialClearancePolicy::uniform(1),
            ..Default::default()
        };
        assert!(!idx.is_free(&r, &one).unwrap());
        assert!(!idx.is_free(&b, &one).unwrap());
        let xonly = SpatialCollisionPolicy {
            clearance: SpatialClearancePolicy::Point(SpatialClearance { x: 1, y: 0 }),
            ..Default::default()
        };
        assert!(!idx.is_free(&r, &xonly).unwrap());
        assert!(idx.is_free(&b, &xonly).unwrap());
    }
    #[test]
    fn rejects() {
        assert!(spatial_rect_claim("z", "n", SpatialRole::Body, &rect(0, 0, 0, 1)).is_err());
        assert!(spatial_path_claim("d", "e", SpatialRole::Route, &[pt(0, 0), pt(1, 1)]).is_err());
        let body =
            spatial_rect_claim("body", "node:A", SpatialRole::Body, &rect(2, 1, 4, 3)).unwrap();
        let label =
            spatial_rect_claim("label", "edge:A-B", SpatialRole::Label, &rect(8, 1, 5, 1)).unwrap();
        let idx = SpatialIndex::empty().add(&[body]).unwrap();
        let p = SpatialCollisionPolicy {
            clearance: SpatialClearancePolicy::uniform(-1),
            ..Default::default()
        };
        assert!(idx.is_free(&label, &p).is_err());
    }
}

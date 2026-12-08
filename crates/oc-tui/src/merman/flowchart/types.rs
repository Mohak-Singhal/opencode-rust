//! Port of upstream `flowchart/types.ts`.
use crate::merman::core::geometry::{BoundsLike, DiagramBounds, DiagramPoint};

pub type FlowchartPoint = DiagramPoint;
pub type FlowchartBounds = DiagramBounds;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FlowchartDirection {
    Tb,
    Td,
    Bt,
    Lr,
    Rl,
}
impl FlowchartDirection {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Tb => "TB",
            Self::Td => "TD",
            Self::Bt => "BT",
            Self::Lr => "LR",
            Self::Rl => "RL",
        }
    }
    pub fn from_str_upper(v: &str) -> Option<Self> {
        match v.to_ascii_uppercase().as_str() {
            "TB" => Some(Self::Tb),
            "TD" => Some(Self::Td),
            "BT" => Some(Self::Bt),
            "LR" => Some(Self::Lr),
            "RL" => Some(Self::Rl),
            _ => None,
        }
    }
    pub fn is_horizontal(&self) -> bool {
        matches!(self, Self::Lr | Self::Rl)
    }
    pub fn is_vertical(&self) -> bool {
        !self.is_horizontal()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FlowchartNodeShape {
    Box,
    Rounded,
    Database,
    Decision,
    Subroutine,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlowchartEdgeStyle {
    Thick,
    Dashed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowchartNode {
    pub id: String,
    pub label: String,
    pub shape: FlowchartNodeShape,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowchartEdge {
    pub id: usize,
    pub from: String,
    pub to: String,
    pub label: String,
    pub style: Option<FlowchartEdgeStyle>,
    pub no_arrowhead: bool,
    pub source_arrowhead: bool,
    pub order_only: bool,
}
impl FlowchartEdge {
    pub fn new(id: usize, from: &str, to: &str, label: &str) -> Self {
        Self {
            id,
            from: from.into(),
            to: to.into(),
            label: label.into(),
            style: None,
            no_arrowhead: false,
            source_arrowhead: false,
            order_only: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowchartSubgraph {
    pub id: String,
    pub label: String,
    pub node_ids: Vec<String>,
    pub parent_id: Option<String>,
    pub direction: Option<FlowchartDirection>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowchartDiagram {
    pub direction: FlowchartDirection,
    pub nodes: Vec<FlowchartNode>,
    pub edges: Vec<FlowchartEdge>,
    pub subgraphs: Vec<FlowchartSubgraph>,
}
impl FlowchartDiagram {
    pub fn node_ids(&self) -> std::collections::HashSet<String> {
        self.nodes.iter().map(|n| n.id.clone()).collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowchartNodeSize {
    pub width: i32,
    pub height: i32,
    pub lines: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowchartNodeBounds {
    pub id: String,
    pub width: i32,
    pub height: i32,
    pub lines: Vec<String>,
    pub left: i32,
    pub top: i32,
    pub center_x: i32,
    pub center_y: i32,
}
impl FlowchartNodeBounds {
    pub fn rect(&self) -> DiagramBounds {
        DiagramBounds {
            left: self.left,
            top: self.top,
            width: self.width,
            height: self.height,
            center_x: self.center_x,
            center_y: self.center_y,
        }
    }
}
impl BoundsLike for FlowchartNodeBounds {
    fn bounds_rect(&self) -> DiagramBounds {
        self.rect()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LabelSide {
    Top,
    Bottom,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowchartSubgraphBounds {
    pub id: String,
    pub label: String,
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
    pub center_x: i32,
    pub center_y: i32,
    pub label_side: LabelSide,
}
impl FlowchartSubgraphBounds {
    pub fn rect(&self) -> DiagramBounds {
        DiagramBounds {
            left: self.left,
            top: self.top,
            width: self.width,
            height: self.height,
            center_x: self.center_x,
            center_y: self.center_y,
        }
    }
    pub fn translate(&mut self, dx: i32, dy: i32) {
        self.left += dx;
        self.top += dy;
        self.center_x += dx;
        self.center_y += dy;
    }
}
impl BoundsLike for FlowchartSubgraphBounds {
    fn bounds_rect(&self) -> DiagramBounds {
        self.rect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FlowchartEndpointBounds {
    Node(FlowchartNodeBounds),
    Subgraph(FlowchartSubgraphBounds),
}
impl FlowchartEndpointBounds {
    pub fn id(&self) -> &str {
        match self {
            Self::Node(b) => &b.id,
            Self::Subgraph(b) => &b.id,
        }
    }
    pub fn rect(&self) -> DiagramBounds {
        match self {
            Self::Node(b) => b.rect(),
            Self::Subgraph(b) => b.rect(),
        }
    }
    pub fn left(&self) -> i32 {
        self.rect().left
    }
    pub fn top(&self) -> i32 {
        self.rect().top
    }
    pub fn width(&self) -> i32 {
        self.rect().width
    }
    pub fn height(&self) -> i32 {
        self.rect().height
    }
    pub fn center_x(&self) -> i32 {
        self.rect().center_x
    }
    pub fn center_y(&self) -> i32 {
        self.rect().center_y
    }
    pub fn is_subgraph(&self) -> bool {
        matches!(self, Self::Subgraph(_))
    }
    pub fn subgraph(&self) -> Option<&FlowchartSubgraphBounds> {
        match self {
            Self::Subgraph(b) => Some(b),
            _ => None,
        }
    }
}
impl BoundsLike for FlowchartEndpointBounds {
    fn bounds_rect(&self) -> DiagramBounds {
        self.rect()
    }
}

pub type FlowchartEdgeDirection = crate::merman::core::geometry::Direction;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowchartEdgeRoute {
    pub edge: FlowchartEdge,
    pub points: Vec<FlowchartPoint>,
    pub label_axis: Option<crate::merman::core::geometry::Axis>,
    pub label_point: Option<FlowchartPoint>,
}
impl FlowchartEdgeRoute {
    pub fn new(edge: FlowchartEdge, points: Vec<FlowchartPoint>) -> Self {
        Self {
            edge,
            points,
            label_axis: None,
            label_point: None,
        }
    }
}

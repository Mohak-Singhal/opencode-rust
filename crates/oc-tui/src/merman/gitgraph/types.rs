//! Port of upstream `gitgraph/types.ts`.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GitGraphDirection {
    Lr,
    Tb,
    Bt,
}
impl GitGraphDirection {
    pub fn from_str_upper(v: &str) -> Option<Self> {
        match v.to_ascii_uppercase().as_str() {
            "LR" => Some(Self::Lr),
            "TB" => Some(Self::Tb),
            "BT" => Some(Self::Bt),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GitGraphCommitType {
    Normal,
    Reverse,
    Highlight,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitGraphBranch {
    pub name: String,
    pub order: Option<i64>,
    pub head: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitGraphCommit {
    pub id: String,
    pub message: Option<String>,
    pub tags: Vec<String>,
    pub commit_type: GitGraphCommitType,
    pub branch: String,
    pub parents: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitGraphDiagram {
    pub direction: GitGraphDirection,
    pub branches: Vec<GitGraphBranch>,
    pub commits: Vec<GitGraphCommit>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct GitGraphDiagramRenderOptions {
    pub direction: Option<GitGraphDirection>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GitGraphCellStyle {
    Branch(u8),
    Commit,
    Merge,
    Highlight,
    Reverse,
    Label,
}

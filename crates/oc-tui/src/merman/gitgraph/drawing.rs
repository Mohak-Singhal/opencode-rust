//! Port of upstream `gitgraph/drawing.ts`.
use super::render_grid::GitGraphGrid;
use super::types::{
    GitGraphCellStyle, GitGraphCommit, GitGraphCommitType, GitGraphDiagram,
    GitGraphDiagramRenderOptions,
};
use crate::merman::core::canvas::DiagramCanvas;
use crate::merman::core::text::diagram_text_width;
use std::collections::HashMap;

const LANE_WIDTH: i32 = 2;
const LABEL_GAP: i32 = 2;

#[derive(Clone, Copy, Debug, Default)]
struct Span {
    first: i32,
    last: i32,
}

#[derive(Clone, Debug, Default)]
struct Connections {
    up: bool,
    down: bool,
    left: bool,
    right: bool,
    style: Option<GitGraphCellStyle>,
}

pub fn draw_gitgraph_diagram_grid(
    diagram: &GitGraphDiagram,
    _options: &GitGraphDiagramRenderOptions,
) -> Result<GitGraphGrid, crate::merman::core::canvas::DiagramCanvasSizeError> {
    if diagram.commits.is_empty() {
        return DiagramCanvas::new(0, 0);
    }
    let lane_of: HashMap<String, i32> = diagram
        .branches
        .iter()
        .enumerate()
        .map(|(i, b)| (b.name.clone(), i as i32))
        .collect();
    let by_id: HashMap<String, GitGraphCommit> = diagram
        .commits
        .iter()
        .map(|c| (c.id.clone(), c.clone()))
        .collect();
    let spans = branch_spans(diagram, &by_id);
    let heads = branch_heads(diagram);
    let graph_width = (diagram.branches.len() as i32 - 1) * LANE_WIDTH + 1;
    let mut label_width = 0;
    for c in &diagram.commits {
        label_width = label_width.max(diagram_text_width(&commit_label(c, &heads)));
    }
    let forks: Vec<bool> = diagram
        .commits
        .iter()
        .map(|c| is_fork(c, &lane_of, &by_id))
        .collect();
    let height = diagram.commits.len() as i32 + forks.iter().filter(|f| **f).count() as i32;
    let mut grid = DiagramCanvas::new(graph_width + LABEL_GAP + label_width, height)?;
    let mut row = 0;
    for (index, commit) in diagram.commits.iter().enumerate() {
        if forks[index] {
            draw_transition_row(
                &mut grid,
                &spans,
                &lane_of,
                &by_id,
                commit,
                index as i32,
                row,
            );
            row += 1;
        }
        draw_commit_row(
            &mut grid,
            diagram,
            &spans,
            &lane_of,
            &by_id,
            commit,
            index as i32,
            row,
        );
        grid.set_text_meta(
            graph_width + LABEL_GAP,
            row,
            &commit_label(commit, &heads),
            Some(GitGraphCellStyle::Label),
            (),
        );
        row += 1;
    }
    Ok(grid)
}

fn draw_transition_row(
    grid: &mut GitGraphGrid,
    spans: &HashMap<String, Span>,
    lane_of: &HashMap<String, i32>,
    by_id: &HashMap<String, GitGraphCommit>,
    commit: &GitGraphCommit,
    index: i32,
    y: i32,
) {
    let mut cells: HashMap<i32, Connections> = HashMap::new();
    for (branch, span) in spans {
        if span.first >= index || span.last < index {
            continue;
        }
        let lane = lane_of[branch];
        connect(
            &mut cells,
            lane * LANE_WIDTH,
            true,
            true,
            false,
            false,
            branch_style(lane),
        );
    }
    let lane = lane_of[&commit.branch];
    if let Some(pid) = commit.parents.first() {
        if let Some(parent) = by_id.get(pid)
            && parent.branch != commit.branch
        {
            let plane = lane_of[&parent.branch];
            connect_horizontal(
                &mut cells,
                plane,
                lane,
                (true, true, false, true),
                branch_style(lane),
            );
        }
    }
    paint(grid, &cells, y);
}

fn draw_commit_row(
    grid: &mut GitGraphGrid,
    diagram: &GitGraphDiagram,
    spans: &HashMap<String, Span>,
    lane_of: &HashMap<String, i32>,
    by_id: &HashMap<String, GitGraphCommit>,
    commit: &GitGraphCommit,
    index: i32,
    y: i32,
) {
    let mut cells: HashMap<i32, Connections> = HashMap::new();
    for branch in &diagram.branches {
        let Some(span) = spans.get(&branch.name) else {
            continue;
        };
        if span.first > index || (span.last <= index && branch.name != commit.branch) {
            continue;
        }
        let lane = lane_of[&branch.name];
        connect(
            &mut cells,
            lane * LANE_WIDTH,
            index > 0,
            span.last > index,
            false,
            false,
            branch_style(lane),
        );
    }
    let lane = lane_of[&commit.branch];
    if let Some(pid) = commit.parents.get(1) {
        if let Some(parent) = by_id.get(pid) {
            let plane = lane_of[&parent.branch];
            connect_horizontal(
                &mut cells,
                lane,
                plane,
                (true, false, true, false),
                branch_style(plane),
            );
        }
    }
    paint(grid, &cells, y);
    grid.set_cell(
        lane * LANE_WIDTH,
        y,
        commit_glyph(commit),
        Some(commit_style(commit)),
        (),
    );
}

fn connect_horizontal(
    cells: &mut HashMap<i32, Connections>,
    source_lane: i32,
    target_lane: i32,
    vertical: (bool, bool, bool, bool),
    style: GitGraphCellStyle,
) {
    // vertical = (sourceUp, sourceDown, targetUp, targetDown)
    if source_lane == target_lane {
        return;
    }
    let (source, target) = (source_lane * LANE_WIDTH, target_lane * LANE_WIDTH);
    let direction = (target - source).signum();
    let (su, sd, tu, td) = vertical;
    connect(cells, source, su, sd, direction < 0, direction > 0, style);
    let mut x = source + direction;
    while x != target {
        connect(cells, x, false, false, true, true, style);
        x += direction;
    }
    connect(cells, target, tu, td, direction > 0, direction < 0, style);
}

fn connect(
    cells: &mut HashMap<i32, Connections>,
    x: i32,
    up: bool,
    down: bool,
    left: bool,
    right: bool,
    style: GitGraphCellStyle,
) {
    let e = cells.entry(x).or_default();
    if up {
        e.up = true;
    }
    if down {
        e.down = true;
    }
    if left {
        e.left = true;
    }
    if right {
        e.right = true;
    }
    if e.style.is_none() {
        e.style = Some(style);
    }
}

fn paint(grid: &mut GitGraphGrid, cells: &HashMap<i32, Connections>, y: i32) {
    for (x, c) in cells {
        let glyph = connection_glyph(c);
        grid.set_cell(*x, y, glyph, c.style, ());
    }
}

fn connection_glyph(c: &Connections) -> &'static str {
    let mask = format!(
        "{}{}{}{}",
        if c.up { 1 } else { 0 },
        if c.down { 1 } else { 0 },
        if c.left { 1 } else { 0 },
        if c.right { 1 } else { 0 }
    );
    match mask.as_str() {
        "1100" => "│",
        "0011" => "─",
        "0101" => "╭",
        "0110" => "╮",
        "1001" => "╰",
        "1010" => "╯",
        "1101" => "├",
        "1110" => "┤",
        "0111" => "┬",
        "1011" => "┴",
        "1111" => "┼",
        "1000" | "0100" => "│",
        "0010" | "0001" => "─",
        _ => " ",
    }
}

fn branch_spans(
    diagram: &GitGraphDiagram,
    by_id: &HashMap<String, GitGraphCommit>,
) -> HashMap<String, Span> {
    let mut spans: HashMap<String, Span> = HashMap::new();
    for (index, commit) in diagram.commits.iter().enumerate() {
        let i = index as i32;
        match spans.get_mut(&commit.branch) {
            Some(s) => s.last = i,
            None => {
                spans.insert(commit.branch.clone(), Span { first: i, last: i });
            }
        }
        for pid in &commit.parents {
            if let Some(parent) = by_id.get(pid)
                && parent.branch != commit.branch
            {
                if let Some(s) = spans.get_mut(&parent.branch) {
                    if i > s.last {
                        s.last = i;
                    }
                }
            }
        }
    }
    spans
}

fn branch_heads(diagram: &GitGraphDiagram) -> HashMap<String, Vec<String>> {
    let mut heads: HashMap<String, Vec<String>> = HashMap::new();
    for b in &diagram.branches {
        if let Some(h) = &b.head {
            heads.entry(h.clone()).or_default().push(b.name.clone());
        }
    }
    heads
}

fn is_fork(
    commit: &GitGraphCommit,
    lane_of: &HashMap<String, i32>,
    by_id: &HashMap<String, GitGraphCommit>,
) -> bool {
    let Some(pid) = commit.parents.first() else {
        return false;
    };
    let Some(p) = by_id.get(pid) else {
        return false;
    };
    lane_of.get(&p.branch) != lane_of.get(&commit.branch)
}

fn commit_glyph(c: &GitGraphCommit) -> &'static str {
    match c.commit_type {
        GitGraphCommitType::Reverse => "⊗",
        GitGraphCommitType::Highlight => "◆",
        _ => {
            if c.parents.len() > 1 {
                "◎"
            } else {
                "●"
            }
        }
    }
}
fn commit_style(c: &GitGraphCommit) -> GitGraphCellStyle {
    match c.commit_type {
        GitGraphCommitType::Reverse => GitGraphCellStyle::Reverse,
        GitGraphCommitType::Highlight => GitGraphCellStyle::Highlight,
        _ => {
            if c.parents.len() > 1 {
                GitGraphCellStyle::Merge
            } else {
                GitGraphCellStyle::Commit
            }
        }
    }
}
fn commit_label(c: &GitGraphCommit, heads: &HashMap<String, Vec<String>>) -> String {
    let subject = c.message.clone().unwrap_or_else(|| c.id.clone());
    let mut decors: Vec<String> = heads.get(&c.id).cloned().unwrap_or_default();
    decors.extend(c.tags.iter().cloned());
    if decors.is_empty() {
        subject
    } else {
        format!(
            "{}  {}",
            subject,
            decors
                .iter()
                .map(|v| format!("[{v}]"))
                .collect::<Vec<_>>()
                .join(" ")
        )
    }
}
fn branch_style(lane: i32) -> GitGraphCellStyle {
    GitGraphCellStyle::Branch((lane.rem_euclid(8)) as u8)
}

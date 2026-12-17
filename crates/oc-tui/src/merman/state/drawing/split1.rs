use super::*;

pub(crate) fn create_with_direction(
    src: &StateDiagram,
    options: &StateDiagramRenderOptions,
    direction: StateDirection,
) -> Result<StateDrawing, String> {
    let mut diagram_src = src.clone();
    diagram_src.direction = direction;
    let diagram = prepare_visible_state_diagram(&diagram_src);
    let border_style = options.border_style.unwrap_or(DEFAULT_STATE_BORDER_STYLE);
    let arrow_style = options
        .arrow_head_style
        .unwrap_or(DEFAULT_STATE_ARROW_HEAD_STYLE);
    let min_gap = normalize_state_min_state_gap(options.min_state_gap);
    let mut budget = create_state_search_budget();
    // The source-diagram layout's result is discarded; only its error propagates.
    let _ = super::super::layout::create_state_diagram_layout(
        &diagram_src,
        &super::super::layout::StateDiagramLayoutOptions {
            min_state_gap: min_gap,
            search_budget: Some(budget),
        },
    )?;
    // Note: upstream lays out the *visible* diagram; our parse-level layout uses the source
    // diagram (same states minus hidden markers after collapse). Re-run on visible states:
    let visible_as_source = StateDiagram {
        direction: diagram.direction,
        states: diagram.states.clone(),
        transitions: diagram.transitions.clone(),
        composites: diagram.composites.clone(),
        notes: diagram.notes.clone(),
    };
    let mut layout = super::super::layout::create_state_diagram_layout(
        &visible_as_source,
        &super::super::layout::StateDiagramLayoutOptions {
            min_state_gap: min_gap,
            search_budget: Some(budget),
        },
    )?;
    let bounds = &layout.bounds;
    let mut all_bounds: Vec<BoxBounds> = bounds.values().cloned().collect();
    all_bounds.extend(layout.note_bounds.iter().map(|n| n.rect().to_bounds(&n.id)));
    let max_y0 = all_bounds
        .iter()
        .map(|b| b.top + b.height)
        .max()
        .unwrap_or(0)
        .max(0);
    let feedback_lane_y = max_y0 + 3;
    let feedback_top_y = all_bounds.iter().map(|b| b.top).min().unwrap_or(0).min(0) - 3;
    let mut composite_bounds = layout.composite_bounds.clone();
    expand_composite_bounds_for_feedback(
        &visible_as_source,
        bounds,
        &mut composite_bounds,
        feedback_lane_y,
    );
    layout.composite_bounds = composite_bounds;
    let separation_attempts = diagram.states.len() + diagram.composites.len() + 1;
    let mut transition_plans: Vec<RenderPlan> = Vec::new();
    for attempt in 0..separation_attempts {
        transition_plans = create_state_transition_render_plans(
            &diagram,
            &layout.bounds,
            feedback_lane_y,
            Some(feedback_top_y),
            &layout.note_bounds,
            true,
            &mut budget,
        )?;
        let mut cb = layout.composite_bounds.clone();
        expand_composite_bounds_for_internal_transitions(
            &visible_as_source,
            &mut cb,
            &transition_plans,
        );
        layout.composite_bounds = cb;
        if !separate_external_bounds_from_composites(&visible_as_source, &mut layout) {
            break;
        }
        if attempt == separation_attempts - 1 {
            return Err("State composite separation did not converge".to_string());
        }
    }
    // Content bounds / translation (upstream drawing.ts).
    let connector_points: Vec<DiagramPoint> = layout
        .note_bounds
        .iter()
        .flat_map(|b| {
            b.connector
                .as_ref()
                .map(|c| c.points.clone())
                .unwrap_or_default()
        })
        .collect();
    let mut content_left = 0i32.min(layout.bounds.values().map(|b| b.left).min().unwrap_or(0));
    let mut content_top = 0i32.min(layout.bounds.values().map(|b| b.top).min().unwrap_or(0));
    for nb in &layout.note_bounds {
        content_left = content_left.min(nb.left);
        content_top = content_top.min(nb.top);
    }
    for p in &connector_points {
        content_left = content_left.min(p.x);
        content_top = content_top.min(p.y);
    }
    for plan in &transition_plans {
        for c in &plan.cells {
            content_left = content_left.min(c.x());
            content_top = content_top.min(c.y());
        }
        if let Some(l) = &plan.label {
            content_left =
                content_left.min(l.x - crate::merman::core::text::DIAGRAM_LABEL_PADDING_X);
            content_top = content_top.min(l.y);
        }
    }
    if content_left < 0 || content_top < 0 {
        translate_state_diagram_layout(&mut layout, -content_left, -content_top);
        transition_plans = translate_plans(&transition_plans, -content_left, -content_top);
    }
    let translated_connector: Vec<DiagramPoint> = layout
        .note_bounds
        .iter()
        .flat_map(|b| {
            b.connector
                .as_ref()
                .map(|c| c.points.clone())
                .unwrap_or_default()
        })
        .collect();
    let mut max_x = layout
        .bounds
        .values()
        .map(|b| b.left + b.width)
        .max()
        .unwrap_or(0)
        .max(0);
    let mut max_y = layout
        .bounds
        .values()
        .map(|b| b.top + b.height)
        .max()
        .unwrap_or(0)
        .max(0);
    for nb in &layout.note_bounds {
        max_x = max_x.max(nb.left + nb.width);
        max_y = max_y.max(nb.top + nb.height);
    }
    for p in &translated_connector {
        max_x = max_x.max(p.x + 1);
        max_y = max_y.max(p.y + 1);
    }
    let label_sizes: Vec<(Vec<String>, i32, i32)> = diagram
        .transitions
        .iter()
        .map(|t| measure_state_transition_label(&t.label))
        .collect();
    let max_label_w = label_sizes.iter().map(|s| s.1).max().unwrap_or(0).max(0);
    let max_label_h = label_sizes.iter().map(|s| s.2).max().unwrap_or(0).max(0);
    let mut transition_right = max_x;
    let mut transition_bottom = max_y;
    for plan in &transition_plans {
        for c in &plan.cells {
            transition_right = transition_right.max(c.x() + 1);
            transition_bottom = transition_bottom.max(c.y() + 1);
        }
        if let Some(l) = &plan.label {
            let (_, w, _) = measure_state_transition_label(&plan.route.base.transition.label);
            transition_right =
                transition_right.max(l.x + w + crate::merman::core::text::DIAGRAM_LABEL_PADDING_X);
            transition_bottom = transition_bottom.max(l.y + l.lines.len() as i32);
        }
    }
    let grid_w = (max_x + (24).max(max_label_w + 4)).max(transition_right + 2);
    let grid_h = (max_y + 8 + max_label_h).max(transition_bottom + 2);
    let mut grid = make_grid(grid_w, grid_h).map_err(|e| e.to_string())?;
    for comp in &diagram.composites {
        if let Some(b) = layout.composite_bounds.get(&comp.id) {
            draw_container_frame_with(
                &mut grid,
                b,
                &comp.label,
                StateCellStyle::Composite,
                border_style.chars(),
            );
        }
    }
    for state in &diagram.states {
        let (Some(bound), Some(size)) = (layout.bounds.get(&state.id), layout.sizes.get(&state.id))
        else {
            continue;
        };
        draw_box(&mut grid, state, bound, &size.lines.clone(), border_style);
    }
    let states_by_id: HashMap<String, StateDiagramState> = diagram
        .states
        .iter()
        .map(|s| (s.id.clone(), s.clone()))
        .collect();
    for plan in &transition_plans {
        let ramp = states_by_id
            .get(&plan.route.base.transition.from)
            .is_some_and(|s| s.kind == StateKind::State);
        draw_transition_plan(&mut grid, plan, arrow_style, ramp);
    }
    draw_junction_plans(&mut grid, &diagram, &layout.bounds, &transition_plans);
    for comp in &diagram.composites {
        if let Some(b) = layout.composite_bounds.get(&comp.id) {
            draw_container_label(&mut grid, b, &comp.label, StateCellStyle::CompositeLabel);
        }
    }
    for nb in &layout.note_bounds {
        if let Some(target) = layout.bounds.get(&nb.note.target) {
            draw_note(&mut grid, nb, target);
        }
    }
    Ok(StateDrawing {
        grid,
        diagram,
        layout,
        transition_plans,
    })
}

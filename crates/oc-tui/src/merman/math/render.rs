//! Port of upstream `packages/latex/src/render.ts` + markdown fence entry.
use super::layout::layout_math;
use super::parser::parse_latex;
use super::types::*;

pub fn render_latex(
    source: &str,
    options: &RenderLatexOptions,
) -> Result<MathLayoutData, Box<dyn std::error::Error>> {
    let node = parse_latex(source, &options.parse)?;
    Ok(layout_math(&node, options))
}
pub fn render_latex_to_string(
    source: &str,
    options: &RenderLatexOptions,
) -> Result<String, Box<dyn std::error::Error>> {
    Ok(render_latex(source, options)?.to_string())
}
pub fn render_latex_display_strict(source: &str) -> Option<MathLayoutData> {
    let options = RenderLatexOptions {
        display_mode: Some(true),
        parse: ParseOptions {
            strict: true,
            ..Default::default()
        },
        ..Default::default()
    };
    render_latex(source, &options).ok()
}

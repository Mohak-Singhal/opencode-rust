//! Latex/math terminal rendering (port of upstream `packages/latex`),
//! registered as `math` in oc-tui's `src/` (near `merman/`).

pub mod inline;
pub mod layout;
pub mod limits;
pub mod parser;
pub mod render;
pub mod symbols;
pub mod types;

pub use inline::{inline_latex_text, linear_node, render_inline_latex};
pub use layout::{layout_math, script_text, simple_node_text};
pub use parser::{expand_latex_macros, parse_latex};
pub use render::{render_latex, render_latex_display_strict, render_latex_to_string};
pub use types::*;

#[cfg(test)]
mod tests {
    use super::*;

    fn strict() -> RenderLatexOptions {
        RenderLatexOptions {
            parse: ParseOptions {
                strict: true,
                ..Default::default()
            },
            ..Default::default()
        }
    }
    fn render_str(src: &str) -> String {
        render_latex_to_string(src, &strict()).unwrap()
    }

    #[test]
    fn math_fraction_rule() {
        assert_eq!(
            render_str(r"\frac{x+1}{y-1}"),
            [" x + 1", "───────", " y - 1"].join("\n")
        );
    }
    #[test]
    fn math_compact_scripts() {
        for (src, expected) in [
            (r"E = mc^2", "E = mc²"),
            (r"a_n", "aₙ"),
            (r"x_i^2", "x²ᵢ"),
            (r"x^{}", "x"),
            (r"x_{}", "x"),
            (r"x^{}_{}", "x"),
            (r"x^m_1", " m\nx\n 1"),
            (r"x^2_q", " 2\nx\n q"),
            (r"x^{\frac{1}{2}}_1", "  1\n ───\n  2\nx\n 1"),
        ] {
            assert_eq!(render_str(src), expected, "{src}");
        }
    }
    #[test]
    fn math_modes() {
        let o = RenderLatexOptions {
            compact_scripts: Some(false),
            ..strict()
        };
        assert_eq!(render_latex_to_string(r"x_i^2", &o).unwrap(), " 2\nx\n i");
        let o2 = RenderLatexOptions {
            display_mode: Some(false),
            ..strict()
        };
        assert_eq!(render_latex_to_string(r"\sum_1^n", &o2).unwrap(), "∑ⁿ₁");
        let o3 = RenderLatexOptions {
            compact_scripts: Some(false),
            ..strict()
        };
        assert_eq!(render_latex_to_string(r"\sum_1^n", &o3).unwrap(), "n\n∑\n1");
    }
    #[test]
    fn math_binomial_root_matrix_limits() {
        assert_eq!(
            render_str(r"P = \binom{n}{k}"),
            ["    ⎛ n ⎞", "P = ⎜   ⎟", "    ⎝ k ⎠"].join("\n")
        );
        assert_eq!(
            render_str(r"\sqrt{x^2+y^2}"),
            [" ╭───────", "╰╯x² + y²"].join("\n")
        );
        assert_eq!(
            render_str(r"\begin{pmatrix}a & b \\ c & d\end{pmatrix}"),
            ["⎛a b⎞", "⎜   ⎟", "⎝c d⎠"].join("\n")
        );
        assert_eq!(
            render_str(r"\sum_{i=1}^{n} i^2"),
            ["  n", "  ∑   i²", "i = 1"].join("\n")
        );
    }
    #[test]
    fn math_geometry_and_variants() {
        let layout = render_latex(r"\frac{1}{2}", &strict()).unwrap();
        assert_eq!((layout.width, layout.height, layout.baseline), (3, 3, 1));
        assert_eq!(
            render_str(r"\mathbb{R} \to \mathcal{C} \times \mathfrak{g}"),
            "ℝ → 𝒞 × 𝔤"
        );
        let layout =
            render_latex(r"\mathbf{\mathsf{\textcolor{red}{\mathit{x}}}}", &strict()).unwrap();
        let cell = layout.cells[0][0].as_ref().unwrap();
        assert_eq!(cell.ch, "x");
        let style = cell.style.as_ref().unwrap();
        assert!(style.bold && style.italic);
        assert_eq!(style.color.as_deref(), Some("red"));
    }
    #[test]
    fn math_nested_and_quadratic() {
        let result = render_str(r"\frac{1}{1+\frac{1}{x}}");
        assert_eq!(result.split('\n').count(), 5);
        assert!(result.matches('─').count() >= 10);
        let result = render_str(r"\left[\frac{-b \pm \sqrt{b^2-4ac}}{2a}\right]");
        for needle in ["±", "╰╯", "─", "⎡", "⎦"] {
            assert!(result.contains(needle), "{result}");
        }
        let result = render_str(r"\not\rightarrow");
        assert_eq!(result.chars().collect::<Vec<_>>(), vec!['→', '\u{338}']);
        assert_eq!(render_str(r"x\in[0,1]"), "x ∈ [0,1]");
        assert_eq!(render_str(r"[-1,1]"), "[-1,1]");
    }
    #[test]
    fn math_inline_linear() {
        for (src, expected) in [
            ("E=mc^2", "E = mc²"),
            (r"\frac{a}{b}", "a/b"),
            (r"\frac{1}{1+x}", "1/(1 + x)"),
            (r"\sqrt{x}", "√x"),
            (r"\sqrt[3]{x}", "∛x"),
            (r"\begin{pmatrix}a&b\\c&d\end{pmatrix}", "(a, b; c, d)"),
            (r"\hat{x}", "x\u{302}"),
            (r"\sum_{i=1}^{n} i^2", "∑ⁿᵢ₌₁ i²"),
            (r"x_{ij}^{ab}", "xᵃᵇᵢⱼ"),
            (r"x^{\frac{1}{2}}", "x^(1/2)"),
            (r"\mathbb{R}^n", "ℝⁿ"),
            (r"\alpha+\beta", "α + β"),
        ] {
            assert_eq!(inline_latex_text(src).as_deref(), Some(expected), "{src}");
        }
        for src in ["", " ", r"\frac{a}", r"\unknowncommand"] {
            assert_eq!(inline_latex_text(src), None, "{src}");
        }
        assert_eq!(render_latex(r"x^{ab}", &strict()).unwrap().height, 2);
    }
    #[test]
    fn math_layout_braces_matrices() {
        assert_eq!(
            render_str(r"\overbrace{abcd}^{n}"),
            [" n", "╭┴─╮", "abcd"].join("\n")
        );
        assert_eq!(
            render_str(r"\underbrace{abcd}_{n}"),
            ["abcd", "╰┬─╯", " n"].join("\n")
        );
        assert_eq!(
            render_str(r"\begin{pmatrix}a&b\\c&d\end{pmatrix}^2"),
            ["     2", "⎛a b⎞", "⎜   ⎟", "⎝c d⎠"].join("\n")
        );
        assert_eq!(
            render_str(r"\begin{cases}x & x>0\\x^2+1 & x\le0\end{cases}"),
            ["⎧x       x > 0", "⎨", "⎩x² + 1  x ≤ 0"].join("\n")
        );
        for src in [
            r"\sqrt{x}",
            r"\begin{pmatrix}a&b\\c&d\end{pmatrix}",
            r"\underbrace{abcd}",
            r"\overbrace{abcd}",
            r"\sum",
        ] {
            for scripts in ["^{}", "_{}", "^{}_{}"] {
                assert_eq!(
                    render_str(&format!("{src}{scripts}")),
                    render_str(src),
                    "{src}{scripts}"
                );
            }
        }
    }
    #[test]
    fn math_parser_render_regressions() {
        for (src, expected) in [
            (r"\|v\|", "║v║"),
            (r"\left\|v\right\|", "║v║"),
            (r"\left|v\right|", "│v│"),
            (r"\left(A\rightarrow B\right)", "(A → B)"),
            (r"\left\lbrace x\right\rbrace", "{x}"),
            (r"\operatorname{arg\,max} x", "arg max x"),
            (r"\textrm{if }x", "if x"),
            (r"\displaylines{x=1\\y=2}", "x = 1\n\ny = 2"),
        ] {
            assert_eq!(render_str(src), expected, "{src}");
        }
        let a = render_str(r"\begin{aligned}&=x\\&=y\end{aligned}");
        let b = render_str(r"\begin{aligned}{}&=x\\{}&=y\end{aligned}");
        assert_eq!(a, b);
        assert_eq!(render_str(r"\begin{aligned}&=x\\&=y\end{aligned}"), a);
    }
    #[test]
    fn math_parser_structures_and_errors() {
        let node = parse_latex(r"\frac{x^2+1}{y_0}", &ParseOptions::default()).unwrap();
        assert!(matches!(node, MathNode::Fraction { .. }));
        let node = parse_latex(
            r"\begin{pmatrix}a & b \\ c & d\end{pmatrix}",
            &ParseOptions::default(),
        )
        .unwrap();
        assert!(
            matches!(&node, MathNode::Matrix { rows, .. } if rows.len() == 2 && rows[0].len() == 2)
        );
        assert!(
            parse_latex(
                r"\begin{array}{cc}a & b \\ c & d\end{array}",
                &ParseOptions {
                    strict: true,
                    ..Default::default()
                }
            )
            .is_ok()
        );
        assert!(
            parse_latex(
                r"\begin{align*}a &= b \\ c &= d\end{align*}",
                &ParseOptions {
                    strict: true,
                    ..Default::default()
                }
            )
            .is_ok()
        );
        assert!(
            parse_latex(
                r"\left\|v\right\|",
                &ParseOptions {
                    strict: true,
                    ..Default::default()
                }
            )
            .is_ok()
        );
        assert!(
            parse_latex(
                r"\left(A\rightarrow B",
                &ParseOptions {
                    strict: true,
                    ..Default::default()
                }
            )
            .is_err()
        );
        assert!(
            parse_latex(
                r"\definitelyUnknown{x}",
                &ParseOptions {
                    strict: true,
                    ..Default::default()
                }
            )
            .is_err()
        );
        assert!(parse_latex(r"\text{left \{ only}", &ParseOptions::default()).is_ok());
        // limits / bounds
        assert!(
            parse_latex(
                "12345",
                &ParseOptions {
                    max_source_length: Some(4),
                    ..Default::default()
                }
            )
            .is_err()
        );
        assert!(
            parse_latex(
                "x",
                &ParseOptions {
                    max_source_length: Some(0),
                    ..Default::default()
                }
            )
            .is_err()
        );
        let deep = format!("{}{}", "{".repeat(80), "x");
        let deep = format!("{deep}{}", "}".repeat(80));
        assert!(
            parse_latex(
                &deep,
                &ParseOptions {
                    max_depth: Some(64),
                    ..Default::default()
                }
            )
            .is_err()
        );
    }
    #[test]
    fn math_displaylines_and_cfrac() {
        let node = parse_latex(
            r"\displaylines{x=1\\y=2}",
            &ParseOptions {
                strict: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            matches!(&node, MathNode::Matrix { environment: MatrixEnvironment::Gathered, rows, .. } if rows.len() == 2)
        );
        assert!(
            parse_latex(
                r"\displaylines[l]{x\\y}",
                &ParseOptions {
                    strict: true,
                    ..Default::default()
                }
            )
            .is_err()
        );
        let node = parse_latex(
            r"\cfrac[l]{1}{23}",
            &ParseOptions {
                strict: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(matches!(
            &node,
            MathNode::Fraction {
                numerator_align: Some(NumeratorAlign::Left),
                ..
            }
        ));
        assert!(
            parse_latex(
                r"\cfrac[c]{1}{2}",
                &ParseOptions {
                    strict: true,
                    ..Default::default()
                }
            )
            .is_err()
        );
    }
}

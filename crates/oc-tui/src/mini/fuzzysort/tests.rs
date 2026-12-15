use super::*;

/// Orders and `_score`s from fuzzysort 3.1.0.
#[test]
fn matches_fuzzysort() {
    type Case<'a> = (&'a str, Vec<Vec<&'a str>>, Vec<usize>, Vec<f64>);
    let cases: Vec<Case> = vec![
        (
            "e",
            vec![
                vec!["compact"],
                vec!["new"],
                vec!["editor"],
                vec!["exit"],
                vec!["settings"],
                vec!["quit"],
                vec!["q"],
                vec!["review"],
            ],
            vec![3, 2, 1, 7, 4],
            vec![-3.0, -5.0, -202.0, -205.0, -207.0],
        ),
        (
            "cmp",
            vec![vec!["compact"], vec!["new"], vec!["editor"]],
            vec![0],
            vec![-15004.0],
        ),
        (
            "se",
            vec![
                vec!["/settings", "settings", "configure Mini transcript output"],
                vec!["/session", "session", "x"],
                vec!["/exit", "exit", "close OpenCode"],
                vec!["/review", "review", "review changes"],
                vec!["/new", "new", "start a new session"],
            ],
            vec![1, 0, 4, 2],
            vec![-1.432, -1.692, -9.992, -367.2],
        ),
        (
            "re",
            vec![
                vec![
                    "review",
                    "/review",
                    "Review changes [commit|branch|pr], defaults to uncommitted",
                ],
                vec!["init", "/init", "create/update AGENTS.md"],
                vec![
                    "/compact",
                    "compact",
                    "compact older session context to free space",
                ],
            ],
            vec![0, 1, 2],
            vec![-1.172, -52.6, -46264.6],
        ),
        (
            "str berry",
            vec![
                vec!["strawberry"],
                vec!["straw berry"],
                vec!["berry str"],
                vec!["blueberry"],
            ],
            vec![2, 1, 0],
            vec![-2.5524792899408286, -3.5275443786982246, -99.21942307692308],
        ),
        (
            "ab",
            vec![
                vec!["a b"],
                vec!["ab"],
                vec!["xab"],
                vec!["a_b"],
                vec!["AxxB"],
                vec!["aaa bbb"],
            ],
            vec![1, 0, 3, 4, 5, 2],
            vec![0.0, -16.0, -16.0, -19.0, -24.0, -40.6],
        ),
        (
            "ts",
            vec![
                vec!["src/a.ts"],
                vec!["src/b.tsx"],
                vec!["tests/x"],
                vec!["TsConfig"],
                vec!["notes.md"],
            ],
            vec![3, 0, 1, 2, 4],
            vec![-3.12, -3.408, -3.928, -363.0, -17806.0],
        ),
        (
            "hello",
            vec![
                vec!["hello.txt"],
                vec!["notes.md"],
                vec!["Hello World"],
                vec!["he llo"],
            ],
            vec![0, 2, 3],
            vec![-2.002958579881657, -3.0044378698224854, -17.0],
        ),
    ];
    for (search, rows, order, scores) in cases {
        let got = go_scored(search, &rows, |r| {
            r.iter().map(|k| Some(k.to_string())).collect()
        });
        assert_eq!(
            got.iter().map(|g| g.0).collect::<Vec<_>>(),
            order,
            "{search}"
        );
        for (g, w) in got.iter().zip(&scores) {
            assert!((g.1 - w).abs() < 1e-6, "{search}: {} vs {w}", g.1);
        }
    }
}

use super::*;

fn assert_send<T: Send>(_: &T) {}

#[test]
fn service_futures_are_send() {
    let git = Git::new();
    let repo = Repository {
        worktree: "/x".into(),
        git_directory: "/y".into(),
        common_directory: "/y".into(),
    };
    let input = CaptureInput {
        repository: repo.clone(),
        scopes: vec![],
        ignores: None,
        maximum_untracked_file_bytes: None,
    };
    assert_send(&git.capture(&input));
    assert_send(&git.restore(&repo, &[]));
    assert_send(&git.pack(&repo));
    assert_send(&git.tree_diff(&repo, &DiffInput::default()));
    assert_send(&git.refresh(&repo, ".", None, None));
}

#[test]
fn batch_restore_rules() {
    let v = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert!(can_batch_restore(&v(&["a.txt", "dir/b.txt"])));
    assert!(!can_batch_restore(&v(&["dir", "dir/b.txt"])));
    assert!(!can_batch_restore(&v(&["A.txt", "a.txt"])));
    assert!(!can_batch_restore(&v(&["caf\u{e9}.txt"])));
    assert!(!can_batch_restore(&v(&["trailing."])));
    assert!(!can_batch_restore(&v(&["a:b"])));
}

#[test]
fn groups_sorted_and_budgeted() {
    let paths: Vec<String> = vec!["b".into(), "a".into(), "c".into()];
    assert_eq!(
        path_groups(&paths),
        vec![vec!["a".to_string(), "b".into(), "c".into()]]
    );
    let many: Vec<String> = (0..30_000)
        .map(|i| format!("missing/{i:06}/{}.txt", "x".repeat(80)))
        .collect();
    let groups = path_groups(&many);
    assert!(groups.len() > 1);
    assert!(
        groups
            .iter()
            .all(|g| g.iter().map(|p| p.len() + 3).sum::<usize>() <= ARGUMENT_BUDGET)
    );
    assert_eq!(groups.iter().map(Vec::len).sum::<usize>(), 30_000);
}

#[test]
fn parses_v2_pack_index() {
    let count = 2u32;
    let mut bytes = Vec::new();
    bytes.extend(0xff74_4f63u32.to_be_bytes());
    bytes.extend(2u32.to_be_bytes());
    for i in 0..256u32 {
        bytes.extend((if i < 0x11 { 0 } else { count }).to_be_bytes());
    }
    bytes.extend([0x11u8; 20]);
    bytes.extend([0x22u8; 20]);
    bytes.extend(vec![0u8; 8 * count as usize]);
    bytes.extend([0u8; 40]);
    let ids = pack_index_object_ids(&bytes).unwrap();
    assert_eq!(ids, vec!["11".repeat(20), "22".repeat(20)]);
    assert!(pack_index_object_ids(&bytes[..bytes.len() - 1]).is_none());
}

#[test]
fn snapshot_config_is_byte_identical() {
    assert_eq!(
        SNAPSHOT_CONFIG,
        "[core]\n\tautocrlf = false\n\tlongpaths = true\n\tsymlinks = true\n\tfsmonitor = false\n\tuntrackedCache = true\n\t# A split index cannot name its shared file once manyFiles skips index checksums.\n\tsplitIndex = false\n[feature]\n\tmanyFiles = true\n[index]\n\tversion = 4\n\tthreads = true\n"
    );
}

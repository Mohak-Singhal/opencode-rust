use super::{PLUGIN_UPDATE_INTERVAL, mutable_plugin_target, periodic_update_loop};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

#[test]
fn auto_update_interval_matches_upstream_and_filters_mutable_targets() {
    assert_eq!(PLUGIN_UPDATE_INTERVAL, Duration::from_secs(24 * 60 * 60));
    assert!(mutable_plugin_target("some-plugin"));
    assert!(mutable_plugin_target("some-plugin@^1.2.0"));
    assert!(mutable_plugin_target("github:owner/repo#main"));
    assert!(!mutable_plugin_target("some-plugin@1.2.3"));
    assert!(!mutable_plugin_target(
        "github:owner/repo#0123456789abcdef0123456789abcdef01234567"
    ));
    assert!(!mutable_plugin_target("/tmp/plugin"));
}

#[tokio::test]
async fn periodic_update_loop_waits_then_repeats_until_stopped() {
    let ticks = Arc::new(AtomicUsize::new(0));
    let seen = ticks.clone();
    periodic_update_loop(Duration::from_millis(2), move || {
        let count = seen.fetch_add(1, Ordering::SeqCst) + 1;
        std::future::ready(count < 2)
    })
    .await;
    assert_eq!(ticks.load(Ordering::SeqCst), 2);
}

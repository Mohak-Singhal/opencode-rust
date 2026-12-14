//! Unit tests for `daemon`.

use super::*;

#[test]
fn daemon_replies_are_request_errors() {
    assert_eq!(error_kind("authentication failed"), ErrorKind::Registration);
    assert_eq!(error_kind("terminal 3 not found"), ErrorKind::Request);
}

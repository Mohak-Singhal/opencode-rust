use super::*;

#[tokio::test]
async fn retries_git_exits_twice_and_only_when_enabled() {
    let failing = |cause: Option<&str>| OperationError {
        operation: Operation::WriteTree,
        message: "fail".into(),
        directory: None,
        cause: cause.map(String::from),
    };
    for (retry, cause, attempts) in [(true, None, 3), (false, None, 1), (true, Some("spawn"), 1)] {
        let mut count = 0;
        let result: Result<(), _> = retry_concurrent_object_write(retry, || {
            count += 1;
            let error = failing(cause);
            async move { Err(error) }
        })
        .await;
        assert!(result.is_err());
        assert_eq!(count, attempts, "retry {retry}, cause {cause:?}");
    }
    let mut count = 0;
    let result = retry_concurrent_object_write(true, || {
        count += 1;
        let ok = count == 2;
        let error = failing(None);
        async move { if ok { Ok(7) } else { Err(error) } }
    })
    .await;
    assert_eq!(result.unwrap(), 7);
}

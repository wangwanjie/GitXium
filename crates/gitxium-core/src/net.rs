//! Drives asynchronous requests from the blocking API of this crate.

use std::{future::Future, thread, time::Duration};

use crate::{
    error::{ErrorCode, GitError, Result},
    runner::Cancel,
};

/// Runs a request on its own thread, so callers may or may not be inside a runtime. It ends with `timed_out` or
/// `cancelled` as soon as one of them applies.
pub(crate) fn block_on<T: Send>(
    timeout: Duration,
    cancel: &Cancel,
    timed_out: fn() -> GitError,
    cancelled: fn() -> GitError,
    request: impl Future<Output = Result<T>> + Send,
) -> Result<T> {
    thread::scope(|scope| {
        let worker = scope.spawn(|| {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            runtime.block_on(async {
                let watch = async {
                    while !cancel.is_cancelled() {
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                };
                tokio::select! {
                    result = tokio::time::timeout(timeout, request) => result.map_err(|_| timed_out())?,
                    () = watch => Err(cancelled()),
                }
            })
        });
        worker
            .join()
            .unwrap_or_else(|_| Err(GitError::new(ErrorCode::CommandFailed, "the request crashed")))
    })
}

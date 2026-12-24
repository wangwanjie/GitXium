//! State of one asynchronously loaded value.

use gitxium_core::{GitError, Result};

/// Keeps the previous value while refreshing, so lists never flash empty.
#[derive(Debug)]
pub struct Load<T> {
    pub value: Option<T>,
    pub error: Option<GitError>,
    generation: u64,
    loading: bool,
    /// Loading has lasted long enough to deserve a placeholder.
    slow: bool,
    /// Another load was requested while this one was running.
    again: bool,
}

impl<T> Default for Load<T> {
    fn default() -> Self {
        Self {
            value: None,
            error: None,
            generation: 0,
            loading: false,
            slow: false,
            again: false,
        }
    }
}

impl<T> Load<T> {
    /// Starts a load for a new target; results of earlier generations will be dropped.
    pub fn begin(&mut self) -> u64 {
        self.generation += 1;
        self.loading = true;
        self.slow = false;
        self.again = false;
        self.generation
    }

    /// Starts a refresh of the same target, or queues one when a load is already running.
    /// Queueing instead of restarting keeps a constantly changing repository from starving the UI.
    pub fn begin_or_queue(&mut self) -> Option<u64> {
        if self.loading {
            self.again = true;
            return None;
        }
        Some(self.begin())
    }

    /// Stores a result. Returns `false` when it is stale and was dropped.
    pub fn finish(&mut self, generation: u64, result: Result<T>) -> bool {
        if generation != self.generation {
            return false;
        }
        self.loading = false;
        self.slow = false;
        match result {
            Ok(value) => {
                self.value = Some(value);
                self.error = None;
            }
            Err(error) => self.error = Some(error),
        }
        true
    }

    /// Whether a queued refresh must run now; clears the request.
    pub fn take_again(&mut self) -> bool {
        std::mem::take(&mut self.again)
    }

    /// Marks the load as slow if it is still running.
    pub fn mark_slow(&mut self, generation: u64) -> bool {
        let slow = self.loading && self.generation == generation;
        self.slow |= slow;
        slow
    }

    /// Forgets the value and ignores running loads.
    pub fn clear(&mut self) {
        let generation = self.generation + 1;
        *self = Self {
            generation,
            ..Self::default()
        };
    }

    pub fn is_loading(&self) -> bool {
        self.loading
    }

    pub fn is_slow(&self) -> bool {
        self.slow
    }

    pub fn is_current(&self, generation: u64) -> bool {
        self.generation == generation
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_results_are_dropped_and_old_values_survive_errors() {
        let mut load = Load::default();
        let first = load.begin();
        let second = load.begin();
        assert!(!load.finish(first, Ok(1)));
        assert!(load.finish(second, Ok(2)));
        let third = load.begin();
        assert!(load.finish(third, Err(GitError::invalid("x"))));
        assert_eq!(load.value, Some(2));
        assert!(load.error.is_some());
    }

    #[test]
    fn refreshes_while_loading_run_once_afterwards() {
        let mut load = Load::default();
        let generation = load.begin_or_queue().expect("idle");
        assert!(load.begin_or_queue().is_none());
        assert!(load.begin_or_queue().is_none());
        assert!(load.finish(generation, Ok(())));
        assert!(load.take_again());
        assert!(!load.take_again());
    }
}

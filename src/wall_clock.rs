//! The wall clock behind persisted activity times.
//!
//! Activity times must survive a restart, so they are unix milliseconds rather
//! than `Instant`s. Code that records them reads the time here, and tests move
//! it forward with [`set_for_test`] instead of sleeping.

use std::time::{SystemTime, UNIX_EPOCH};

/// Milliseconds since the unix epoch.
pub(crate) type UnixMillis = i64;

pub(crate) const MILLIS_PER_DAY: UnixMillis = 24 * 60 * 60 * 1000;

#[cfg(not(test))]
pub(crate) fn now_unix_ms() -> UnixMillis {
    system_now_unix_ms()
}

#[cfg(test)]
pub(crate) fn now_unix_ms() -> UnixMillis {
    TEST_NOW
        .with(|now| now.get())
        .unwrap_or_else(system_now_unix_ms)
}

fn system_now_unix_ms() -> UnixMillis {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| UnixMillis::try_from(elapsed.as_millis()).unwrap_or(UnixMillis::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
thread_local! {
    static TEST_NOW: std::cell::Cell<Option<UnixMillis>> = const { std::cell::Cell::new(None) };
}

/// Freezes the clock of the current test thread at `now`.
#[cfg(test)]
pub(crate) fn set_for_test(now: UnixMillis) {
    TEST_NOW.with(|cell| cell.set(Some(now)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_clock_can_be_frozen_and_moved_in_tests() {
        set_for_test(1_000);
        assert_eq!(now_unix_ms(), 1_000);
        set_for_test(2_000);
        assert_eq!(now_unix_ms(), 2_000);
    }

    #[test]
    fn the_system_clock_is_after_2020() {
        assert!(system_now_unix_ms() > 1_577_836_800_000);
    }
}

use std::time::{SystemTime, UNIX_EPOCH};

fn since_epoch() -> Option<std::time::Duration> {
    SystemTime::now().duration_since(UNIX_EPOCH).ok()
}

#[must_use]
pub fn now_millis() -> u64 {
    since_epoch().map_or(0, |elapsed| {
        u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
    })
}

#[must_use]
pub fn now_micros() -> u64 {
    since_epoch().map_or(0, |elapsed| {
        u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX)
    })
}

#[must_use]
pub fn now_seconds() -> u64 {
    since_epoch().map_or(0, |elapsed| elapsed.as_secs())
}

#[must_use]
pub fn now_seconds_signed() -> i64 {
    i64::try_from(now_seconds()).unwrap_or(i64::MAX)
}

#[must_use]
pub fn now_seconds_f64() -> f64 {
    since_epoch().map_or(0.0, |elapsed| elapsed.as_secs_f64())
}

#[must_use]
pub fn now_nanos() -> u128 {
    since_epoch().map_or(0, |elapsed| elapsed.as_nanos())
}

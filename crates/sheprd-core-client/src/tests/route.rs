//! A route's wake slot against what its inbox holds.

use crate::{End, stream::Route};
use std::{
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

/// Leaves the wake slot full with nothing parked: the push signals, and the
/// read finds the bytes already there, so it takes them without the wake.
fn stale_wake() -> Route {
    let route = Route::new();
    route.push(b"a").unwrap();
    assert_eq!(route.take(Duration::ZERO).bytes, b"a");
    route
}

#[test]
fn a_wake_left_by_a_read_that_found_bytes_does_not_end_the_next_read_early() {
    let route = stale_wake();
    let timeout = Duration::from_millis(100);
    let started = Instant::now();
    let chunk = route.take(timeout);
    let waited = started.elapsed();
    assert_eq!(chunk, crate::Chunk::default());
    assert!(
        waited >= timeout,
        "a stale wake returned an empty read after {waited:?}"
    );
}

#[test]
fn bytes_after_a_stale_wake_reach_the_read_that_waits_for_them() {
    let route = Arc::new(stale_wake());
    let reader = {
        let route = Arc::clone(&route);
        thread::spawn(move || route.take(Duration::from_secs(10)))
    };
    route.push(b"b").unwrap();
    assert_eq!(reader.join().unwrap().bytes, b"b");
}

#[test]
fn an_end_after_a_stale_wake_reaches_the_read_once() {
    let route = stale_wake();
    route.end(End::Lost);
    assert_eq!(route.take(Duration::ZERO).end, Some(End::Lost));
    let started = Instant::now();
    let timeout = Duration::from_millis(50);
    assert_eq!(route.take(timeout), crate::Chunk::default());
    assert!(started.elapsed() >= timeout);
}

#[test]
fn a_waiting_read_still_wakes_for_the_first_push() {
    let route = Arc::new(Route::new());
    let reader = {
        let route = Arc::clone(&route);
        thread::spawn(move || {
            let started = Instant::now();
            (route.take(Duration::from_secs(10)), started.elapsed())
        })
    };
    route.push(b"x").unwrap();
    let (chunk, waited) = reader.join().unwrap();
    assert_eq!(chunk.bytes, b"x");
    assert!(waited < Duration::from_secs(10), "{waited:?}");
}

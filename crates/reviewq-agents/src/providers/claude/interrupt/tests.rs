//! Which heartbeats show a plugin that cannot report on a stop it was named.

use std::time::{Duration, Instant};

use reviewq_protocol::ids::{SessionKey, TurnId};

use super::HeldStops;

/// A plugin without the call, whose heartbeats never carry a report, has the stop sent again
/// once two heartbeats followed the one whose reply named it and 5 s passed, and at each one
/// after. Heartbeats already in flight when the reply came carry none and decide nothing. A
/// plugin that carried its report, or that it has none yet, once, never does, however late its
/// report. A new generation counts afresh.
#[test]
fn only_a_plugin_that_never_reports_has_the_stop_sent_again() {
    let stops = HeldStops::default();
    let (old, new): (SessionKey, SessionKey) =
        ("claude:old".parse().unwrap(), "claude:new".parse().unwrap());
    let turn: TurnId = "turn-1".parse().unwrap();
    let start = Instant::now();
    let at = |seconds| start + Duration::from_secs(seconds);
    let silent = |session, generation, sequence, reported, seconds| {
        stops.named(session, generation, &turn, sequence, reported, at(seconds))
    };
    let old_plugin = [(10, 0), (11, 0), (12, 1), (13, 5), (14, 10)];
    let old_plugin: Vec<bool> = old_plugin
        .into_iter()
        .map(|(sequence, seconds)| silent(&old, "a", sequence, false, seconds))
        .collect();
    assert_eq!(old_plugin, [false, false, false, true, true]);
    assert!(!silent(&old, "b", 1, false, 20));
    let new_plugin = [
        (10, false, 0),
        (11, false, 0),
        (12, true, 1),
        (13, false, 10),
    ];
    let new_plugin: Vec<bool> = new_plugin
        .into_iter()
        .map(|(sequence, reported, seconds)| silent(&new, "a", sequence, reported, seconds))
        .collect();
    assert_eq!(new_plugin, [false; 4]);
    stops.unnamed(&new);
    assert!(!silent(&new, "a", 20, false, 30));
}

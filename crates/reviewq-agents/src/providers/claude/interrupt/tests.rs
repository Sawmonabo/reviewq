//! Which heartbeats show a plugin that cannot report on a stop it was named.

use reviewq_protocol::ids::{SessionKey, TurnId};

use super::HeldStops;

/// A plugin without the call, whose heartbeats never carry a report, has the stop sent again
/// from the second heartbeat after the reply that named it, and at each one after. A plugin
/// that carried its report, or that it has none yet, once, never does, however late its report.
/// A new generation counts afresh.
#[test]
fn only_a_plugin_that_never_reports_has_the_stop_sent_again() {
    let stops = HeldStops::default();
    let (old, new): (SessionKey, SessionKey) =
        ("claude:old".parse().unwrap(), "claude:new".parse().unwrap());
    let turn: TurnId = "turn-1".parse().unwrap();
    let silent = |session, generation, sequence, reported| {
        stops.named(session, generation, &turn, sequence, reported)
    };
    let old_plugin: Vec<bool> = (10..14)
        .map(|sequence| silent(&old, "a", sequence, false))
        .collect();
    assert_eq!(old_plugin, [false, false, true, true]);
    assert!(!silent(&old, "b", 1, false));
    let new_plugin = [(10, false), (11, true), (12, false), (13, false)];
    let new_plugin: Vec<bool> = new_plugin
        .into_iter()
        .map(|(sequence, reported)| silent(&new, "a", sequence, reported))
        .collect();
    assert_eq!(new_plugin, [false; 4]);
    stops.unnamed(&new);
    assert!(!silent(&new, "a", 20, false));
}

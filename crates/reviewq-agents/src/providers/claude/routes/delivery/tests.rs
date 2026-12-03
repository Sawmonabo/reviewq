//! An earlier plugin still loaded in a session reports a delivery's outcome as `uncertain`,
//! which ReviewQ reads as no report.

use serde_json::json;

use super::{DeliveryHook, Hook, Outcome};

#[test]
fn an_earlier_plugins_uncertain_report_says_nothing() {
    let report = json!({
        "context": {
            "protocolVersion": 1,
            "sessionId": "00000000-0000-4000-8000-000000000001",
            "agentHome": "/home",
            "cwd": "/work",
            "transcript": null,
            "target": null,
        },
        "offer": {"deliveryId": "00000000-0000-4000-8000-000000000002", "fence": 1,
                  "generation": "0".repeat(32)},
        "outcome": {"kind": "uncertain"},
    });
    let hook: Hook = serde_json::from_value(report).unwrap();
    assert!(matches!(
        hook,
        Hook::Delivery(DeliveryHook {
            outcome: Outcome::Unreported,
            ..
        })
    ));
}

use reviewq_protocol::ids::ReviewId;
use reviewq_protocol::tools::managing::StartReview;

use super::LaunchCommand;

/// A launch's digest is over the request as it was sent, and a saved receipt is found again by
/// it: the dashboard's start and the `start_review` tool keep the digest of a fixed request.
#[test]
fn a_launch_request_keeps_its_stored_digest() {
    let hex = |digest: [u8; 32]| data_encoding::HEXLOWER.encode(&digest);
    let dashboard = LaunchCommand::from_dashboard(
        br#"{"reviewId":"r-1","provider":"codex","expectedSettingsRevision":"3","sourceSha":"0123456789abcdef0123456789abcdef01234567","submissionId":"5a0f6c1e-3b0f-4d61-8f4c-0d9a3f4d2b10","model":"m","effort":null,"invocation":{"kind":"custom","prompt":"Review it."},"context":null}"#,
    )
    .unwrap();
    let tool: StartReview = serde_json::from_str(
        r#"{"target":"!42","provider":"claude","submissionId":"6b1f7d2f-4c1f-4e72-9f5d-1eab4f5e3c21","expectedSha":null,"invocation":null,"context":"Look at the cache.","model":null,"effort":"high"}"#,
    )
    .unwrap();
    let tool = LaunchCommand::from_tool(tool, ReviewId::new("r-2").unwrap()).unwrap();
    assert_eq!(
        hex(dashboard.digest),
        "ed05765373d748ff7c6c96ca5170dc394d08656751d6847cafb9144b3146cbb7"
    );
    assert_eq!(
        hex(tool.digest),
        "16c675f161c2a011fb1e6a32f8a4a5c6304d9ffc1e6ed615b28d08084b7b2b8c"
    );
}

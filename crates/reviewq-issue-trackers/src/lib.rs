//! The issue tracker providers ReviewQ is built with.

use reviewq_core::providers::issue_trackers::registry::IssueTrackerRegistration;

mod jira;

/// Every issue tracker provider of this build, in the order they are offered.
pub const ISSUE_TRACKER_PROVIDERS: &[IssueTrackerRegistration] = &[jira::REGISTRATION];

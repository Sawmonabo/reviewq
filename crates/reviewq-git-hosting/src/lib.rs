//! The Git hosting providers ReviewQ is built with.

use reviewq_core::providers::git_hosting::registry::GitHostingRegistration;

mod gitlab;

/// Every Git hosting provider of this build, in the order they are offered.
pub const GIT_HOSTING_PROVIDERS: &[GitHostingRegistration] = &[gitlab::REGISTRATION];

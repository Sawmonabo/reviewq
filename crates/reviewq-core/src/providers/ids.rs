//! Request text read as provider IDs. The provider that owns a kind of ID is the only code that
//! reads one: core asks it, before any read or write, and refuses what it does not keep.

use std::str::FromStr;

use crate::providers::git_hosting::provider::{GitHostingIdKind, GitHostingProvider};
use crate::providers::issue_trackers::provider::{IssueTrackerIdKind, IssueTrackerProvider};
use crate::{Error, Result};

/// The built Git hosting and issue tracker providers, as the readers of their own IDs.
#[derive(Clone, Copy)]
pub struct ProviderIds<'a> {
    hosting: &'a dyn GitHostingProvider,
    tracker: &'a dyn IssueTrackerProvider,
}

impl<'a> ProviderIds<'a> {
    pub fn new(hosting: &'a dyn GitHostingProvider, tracker: &'a dyn IssueTrackerProvider) -> Self {
        Self { hosting, tracker }
    }

    /// `text` as the ID of `kind` the Git hosting provider writes for it, which may spell it
    /// differently; `InvalidRequest` when it is not one.
    pub fn hosting<T: FromStr>(self, kind: GitHostingIdKind, text: &str) -> Result<T> {
        read(self.hosting.canonical_id(kind, text))
    }

    /// `InvalidRequest` unless `text` is an ID of `kind` exactly as the Git hosting provider
    /// writes it.
    pub fn exact_hosting(self, kind: GitHostingIdKind, text: &str) -> Result<()> {
        exact(self.hosting.canonical_id(kind, text), text)
    }

    /// `text` as the ID of `kind` the issue tracker provider writes for it, which may spell it
    /// differently; `InvalidRequest` when it is not one.
    pub fn tracker<T: FromStr>(self, kind: IssueTrackerIdKind, text: &str) -> Result<T> {
        read(self.tracker.canonical_id(kind, text))
    }

    /// `InvalidRequest` unless `text` is an ID of `kind` exactly as the issue tracker provider
    /// writes it.
    pub fn exact_tracker(self, kind: IssueTrackerIdKind, text: &str) -> Result<()> {
        exact(self.tracker.canonical_id(kind, text), text)
    }
}

fn read<T: FromStr>(canonical: Option<String>) -> Result<T> {
    canonical
        .ok_or(Error::InvalidRequest)?
        .parse()
        .map_err(|_| Error::InvalidRequest)
}

fn exact(canonical: Option<String>, text: &str) -> Result<()> {
    if canonical.as_deref() != Some(text) {
        return Err(Error::InvalidRequest);
    }
    Ok(())
}

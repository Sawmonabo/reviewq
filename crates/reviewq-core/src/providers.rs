//! What core holds of each provider.

use std::borrow::Cow;
use std::time::Duration;

use crate::error::{ProblemKind, ProviderProblem};

/// A provider's error sentences: one function that writes the sentence for each kind of
/// problem, with the wait when the provider named one. A kind the provider never raises gives
/// core's "ReviewQ could not complete this request."
#[derive(Clone, Copy, Debug)]
pub struct ProviderTexts {
    /// The provider's stored name, such as `gitlab`.
    pub provider: &'static str,
    pub sentence: fn(ProblemKind, Option<Duration>) -> Cow<'static, str>,
}

impl ProviderTexts {
    /// The problem of `kind` in this provider's words. Only a [`ProblemKind::RateLimited`]
    /// problem keeps `retry_after`.
    pub fn problem(&self, kind: ProblemKind, retry_after: Option<Duration>) -> ProviderProblem {
        ProviderProblem {
            provider: self.provider,
            kind,
            message: (self.sentence)(kind, retry_after),
            retry_after: retry_after.filter(|_| kind == ProblemKind::RateLimited),
        }
    }
}

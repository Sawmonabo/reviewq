use std::time::Duration;

use super::Entry;

impl Entry {
    /// The longer wait GitLab or Jira still asks of ReviewQ, or `None` when neither does.
    pub(super) async fn source_pause(&self) -> Option<Duration> {
        let source = self.core.settings().connections().await.ok()?;
        let gitlab = source
            .reader
            .as_ref()
            .map(|connection| connection.reviews.rate_pause());
        let jira = source.tickets.as_ref().map(|tickets| tickets.rate_pause());
        gitlab
            .into_iter()
            .chain(jira)
            .max()
            .filter(|wait| !wait.is_zero())
    }
}

//! The callbacks an agent's code makes into sessions: the lead of a session, a reported
//! subagent, and the launch a new session belongs to.

use futures_util::future::BoxFuture;

use crate::providers::agents::identity::LeadTarget;
use crate::providers::agents::services::SessionCallbacks;
use crate::sessions::subagents::record_reported_subagent;
use crate::{Core, Error};

impl SessionCallbacks for Core {
    fn pending_launch(
        &self,
        context: crate::sessions::HookContext,
    ) -> BoxFuture<'_, Result<bool, Error>> {
        Box::pin(async move {
            self.store()
                .read(move |db| crate::launch::pending_launches(db, &context))
                .await
        })
    }

    fn record_subagent(
        &self,
        lead: LeadTarget,
        child: crate::sessions::ProvenSubagent,
    ) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| record_reported_subagent(tx, lead, child))
                .await
        })
    }
}

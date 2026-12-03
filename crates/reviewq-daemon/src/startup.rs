//! Start-up after the listeners serve: the installer's approvals, the recovery of unfinished
//! work, and the moves of the service's `StartupState`, each forward only.

use reviewq_core::Core;
use reviewq_core::actor::Actor;
use tokio::sync::watch;

use crate::Error;
use crate::installation::{Installation, StartupPermission};

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum StartupState {
    Verifying,
    Recovered,
    Operational,
}

/// Recovers the refresh, the delivery claims, the launches and, when desktop notifications are
/// on, the desktop claims once the installer allows it, moves `state` to `Recovered`, then
/// waits until the installer allows the jobs to start. `false` when the service is to stop
/// instead.
pub(crate) async fn recover(
    core: &Core,
    installation: &dyn Installation,
    store_id: &str,
    desktop: bool,
    state: &watch::Sender<StartupState>,
    shutdown: &watch::Receiver<bool>,
) -> Result<bool, Error> {
    if !installation
        .wait(store_id, StartupPermission::Recover, shutdown.clone())
        .await?
    {
        return Ok(false);
    }
    core.queue()
        .recover_refresh(Actor::local_operator())
        .await?;
    core.recover_on_start().await?;
    core.launch().recover_on_start().await?;
    if desktop {
        core.notifications().recover_desktop().await?;
    }
    recovered(state);
    if !installation
        .wait(store_id, StartupPermission::Dispatch, shutdown.clone())
        .await?
    {
        return Ok(false);
    }
    Ok(!*shutdown.borrow())
}

/// `Recovered` to `Operational`: the jobs run and every request is served.
pub(crate) fn operational(state: &watch::Sender<StartupState>) {
    advance(state, StartupState::Recovered, StartupState::Operational);
}

/// Resolves once the service's shutdown has been tripped.
pub(crate) async fn wait_for_stop(mut watch: watch::Receiver<bool>) {
    let _ = watch.wait_for(|value| *value).await;
}

/// `Verifying` to `Recovered`: unfinished work is recovered.
fn recovered(state: &watch::Sender<StartupState>) {
    advance(state, StartupState::Verifying, StartupState::Recovered);
}

/// Moves `state` from `from` to `to`, and only from `from`, so a move never goes back.
fn advance(state: &watch::Sender<StartupState>, from: StartupState, to: StartupState) {
    state.send_if_modified(|current| {
        let moves = *current == from;
        if moves {
            *current = to;
        }
        moves
    });
}

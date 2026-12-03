//! Step 2 of a read that kept tool results aside: each held parent is looked up in the stored
//! positions with no read slot held, the found rows are tested in one read slot as today's
//! walk tests them, the results they prove are put back, and a build is asked for the parents
//! not stored yet.

use std::collections::{BTreeMap, HashSet};

use reviewq_protocol::ids::InputId;
use tokio::time::Instant;

use super::Lookup;
use crate::transcripts::Transcripts;
use crate::transcripts::file::positions::{Ask, Held, HeldPart, Mark, Targets, Tested};
use crate::transcripts::file::records::ProvenCall;
use crate::transcripts::page::VisiblePart;
use crate::transcripts::session::TranscriptSession;

/// What step 2 leaves for the encoder: the entries, by the start of their row, whose held
/// results wait for a build, and the call each shown tool result answers.
#[derive(Default)]
pub(crate) struct Lookback {
    pub(crate) pending: HashSet<u64>,
    pub(crate) proven: Vec<ProvenCall>,
}

/// The held results of one parent row and where step 2 is in its lookup.
struct Parent {
    calls: Vec<InputId>,
    parts: Vec<HeldPart>,
    /// The byte the next lookup asks before.
    before: u64,
}

/// How the lookup of one parent ended.
enum Outcome {
    /// The call each held result shows under, or `None` for one that stays hidden.
    Shown(Vec<Option<ProvenCall>>),
    Hidden,
    NotKnown {
        from: u64,
    },
}

impl Transcripts<'_> {
    /// Step 2 for the results a read of the session's file of `generation` kept aside: returns
    /// the parts to put back, each with the start of its entry's row, and what the encoder
    /// needs. Any failure counts as not known, so the read is never worse than today's.
    pub(in crate::transcripts) async fn restore(
        &self,
        session: &TranscriptSession,
        generation: &str,
        held: Held,
        deadline: Instant,
    ) -> (Vec<(u64, VisiblePart)>, Lookback) {
        let mut lookback = Lookback {
            pending: HashSet::new(),
            proven: held.proven,
        };
        let mut parents: BTreeMap<InputId, Parent> = BTreeMap::new();
        for part in held.parts {
            let parent = parents.entry(part.parent.clone()).or_insert(Parent {
                calls: Vec::new(),
                parts: Vec::new(),
                before: part.at,
            });
            parent.before = parent.before.min(part.at);
            parent.calls.push(part.call.clone());
            parent.parts.push(part);
        }
        if parents.is_empty() {
            return (Vec::new(), lookback);
        }
        let asked: Vec<(InputId, u64, Vec<InputId>)> = parents
            .iter()
            .map(|(id, parent)| (id.clone(), parent.before, parent.calls.clone()))
            .collect();
        let outcomes = self
            .prove_parents(session, generation, asked, deadline)
            .await;
        let mut shown = Vec::new();
        let mut targets = Targets::default();
        let mut from = 0;
        for ((id, parent), outcome) in parents.into_iter().zip(outcomes) {
            match outcome {
                Outcome::Shown(calls) => {
                    for (part, proven) in parent.parts.into_iter().zip(calls) {
                        if let Some(proven) = proven {
                            lookback.proven.push(proven);
                            shown.push((part.entry, part.part));
                        }
                    }
                }
                Outcome::Hidden => {}
                Outcome::NotKnown { from: start } => {
                    lookback
                        .pending
                        .extend(parent.parts.iter().map(|part| part.entry));
                    targets.parents.insert(id.to_string());
                    from = from.max(start);
                }
            }
        }
        if !targets.passed() {
            self.request_positions(session.clone(), generation.to_owned(), from, targets);
        }
        (shown, lookback)
    }

    /// Step 2 for the one held result a full-output read names: the call it shows under, or
    /// `None` when it stays out, as today.
    pub(in crate::transcripts) async fn restore_call(
        &self,
        session: &TranscriptSession,
        generation: &str,
        (parent, call, at): (InputId, InputId, u64),
        deadline: Instant,
    ) -> Option<ProvenCall> {
        let asked = vec![(parent, at, vec![call])];
        match self
            .prove_parents(session, generation, asked, deadline)
            .await
            .pop()
        {
            Some(Outcome::Shown(mut calls)) => calls.pop().flatten(),
            _ => None,
        }
    }

    /// Looks each parent up before its byte and tests the found rows, asking again before the
    /// last refused row until each parent is found, absent or not stored.
    async fn prove_parents(
        &self,
        session: &TranscriptSession,
        generation: &str,
        mut asked: Vec<(InputId, u64, Vec<InputId>)>,
        deadline: Instant,
    ) -> Vec<Outcome> {
        let mut outcomes: Vec<Option<Outcome>> = asked.iter().map(|_| None).collect();
        while outcomes.iter().any(Option::is_none) {
            let mut asks = Vec::new();
            let mut slots = Vec::new();
            for (slot, (parent, before, calls)) in asked.iter().enumerate() {
                if outcomes[slot].is_some() {
                    continue;
                }
                let lookup = self
                    .positions(
                        session,
                        generation,
                        (Mark::CallHolder, parent.as_str()),
                        *before,
                    )
                    .await;
                outcomes[slot] = match lookup {
                    Ok(Lookup::Rows { range, offsets }) => {
                        asks.push(Ask {
                            range,
                            offsets,
                            parent: parent.clone(),
                            calls: calls.clone(),
                        });
                        slots.push(slot);
                        continue;
                    }
                    Ok(Lookup::None) => Some(Outcome::Hidden),
                    Ok(Lookup::NotKnown { from }) => Some(Outcome::NotKnown { from }),
                    Err(_) => Some(Outcome::NotKnown { from: *before }),
                };
            }
            if asks.is_empty() {
                break;
            }
            let lowest: Vec<u64> = asks
                .iter()
                .map(|ask| ask.offsets.last().copied().unwrap_or(ask.range.start))
                .collect();
            let tested = self
                .files()
                .prove(session.clone(), generation.to_owned(), asks, deadline)
                .await;
            let tested = match tested {
                Ok(Some(tested)) if tested.len() == slots.len() => tested,
                _ => slots.iter().map(|_| Tested::Changed).collect(),
            };
            for ((slot, lowest), tested) in slots.into_iter().zip(lowest).zip(tested) {
                match tested {
                    Tested::Found(calls) => outcomes[slot] = Some(Outcome::Shown(calls)),
                    Tested::Refused => asked[slot].1 = lowest,
                    Tested::Changed => {
                        outcomes[slot] = Some(Outcome::NotKnown {
                            from: asked[slot].1,
                        })
                    }
                }
            }
        }
        outcomes
            .into_iter()
            .zip(asked)
            .map(|(outcome, (_, before, _))| outcome.unwrap_or(Outcome::NotKnown { from: before }))
            .collect()
    }
}

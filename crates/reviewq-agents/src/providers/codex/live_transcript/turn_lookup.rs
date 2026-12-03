use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use reviewq_core::Error;
use reviewq_protocol::ids::TurnId;

use crate::providers::codex::Codex;
use crate::providers::codex::session::Thread;
use crate::providers::codex::session::Turn;

const MAX_LOOKUPS: usize = 64;
const KEEP_PROGRESS: Duration = Duration::from_secs(10 * 60);

type Key = (String, TurnId);

#[derive(Default)]
pub(in crate::providers::codex) struct TurnLookups(Mutex<HashMap<Key, Position>>);

struct Position {
    generation: String,
    cursor: String,
    at: Instant,
}

impl Codex {
    pub(in crate::providers::codex) async fn original_turn(
        &self,
        thread: &Thread,
        id: &TurnId,
    ) -> Result<Option<Turn>, Error> {
        let generation = self.history_generation(thread).await?;
        let key = (thread.id.clone(), id.clone());
        let cursor = self.turn_lookups.cursor(&key, &generation)?;
        let page = match self
            .turns(&thread.id, cursor.as_deref(), false, 64, false)
            .await
        {
            Ok(page) => page,
            Err(Error::NotFound | Error::CursorExpired) if cursor.is_some() => {
                self.turn_lookups.remember(key, generation, None)?;
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        let found = page.data.into_iter().find(|turn| turn.id == id.as_str());
        let next = if found.is_none() {
            page.next_cursor
                .filter(|next| Some(next) != cursor.as_ref())
        } else {
            None
        };
        self.turn_lookups.remember(key, generation, next)?;
        Ok(found)
    }
}

impl TurnLookups {
    fn cursor(&self, key: &Key, generation: &str) -> Result<Option<String>, Error> {
        let mut entries = self.0.lock().map_err(|_| Error::Internal)?;
        entries.retain(|_, value| value.at.elapsed() <= KEEP_PROGRESS);
        Ok(entries
            .get(key)
            .filter(|value| value.generation == generation)
            .map(|value| value.cursor.clone()))
    }

    fn remember(&self, key: Key, generation: String, cursor: Option<String>) -> Result<(), Error> {
        let mut entries = self.0.lock().map_err(|_| Error::Internal)?;
        if let Some(cursor) = cursor {
            if entries.len() >= MAX_LOOKUPS
                && !entries.contains_key(&key)
                && let Some(oldest) = entries
                    .iter()
                    .min_by_key(|(_, value)| value.at)
                    .map(|(key, _)| key.clone())
            {
                entries.remove(&oldest);
            }
            entries.insert(
                key,
                Position {
                    generation,
                    cursor,
                    at: Instant::now(),
                },
            );
        } else {
            entries.remove(&key);
        }
        Ok(())
    }
}

//! Jira's sprints: their states, the sprint catalog and a board's sprint pages.

use reviewq_core::Error;
use reviewq_core::providers::connections::CatalogPage;
use reviewq_core::providers::issue_trackers::provider::{ScopedSprint, SprintPage};
use reviewq_protocol::api::settings::BoardType;

use super::boards::{BOARDS_PATH, PAGE_LIMIT};
use super::client::Jira;

/// A sprint's `state` as Jira sends it.
#[derive(Clone, Copy, Eq, PartialEq)]
enum SprintState {
    Active,
    Future,
    Closed,
}

impl SprintState {
    fn parse(text: &str) -> Option<Self> {
        match text {
            "active" => Some(Self::Active),
            "future" => Some(Self::Future),
            "closed" => Some(Self::Closed),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Future => "future",
            Self::Closed => "closed",
        }
    }
}

impl Jira {
    /// One page of a scrum board's sprints for the settings catalog, in the `states` asked,
    /// after the page parameters `params`. Searching sprints by name is refused.
    pub(super) async fn sprint_catalog(
        &self,
        board: u64,
        states: &[String],
        searched: bool,
        mut params: Vec<(&str, String)>,
        offset: u32,
    ) -> Result<CatalogPage, Error> {
        let (_, kind) = self.board_kind(board).await?;
        if kind != BoardType::Scrum {
            return Err(Error::InvalidRequest);
        }
        let states = states
            .iter()
            .map(|state| SprintState::parse(state).ok_or(Error::InvalidRequest))
            .collect::<Result<Vec<_>, _>>()?;
        if searched {
            return Err(Error::InvalidRequest);
        }
        if !states.is_empty() {
            let states = states
                .into_iter()
                .map(SprintState::as_str)
                .collect::<Vec<_>>();
            params.push(("state", states.join(",")));
        }
        self.catalog_page(
            &format!("{BOARDS_PATH}/{board}/sprint"),
            "values",
            &params,
            offset,
            Some(board),
        )
        .await
    }

    /// One page of `board`'s open sprints, and its closed ones with `include_closed`.
    pub(super) async fn sprint_page(
        &self,
        board: u64,
        offset: u32,
        include_closed: bool,
    ) -> Result<SprintPage, Error> {
        let mut parameters = vec![
            ("startAt", offset.to_string()),
            ("maxResults", PAGE_LIMIT.to_string()),
        ];
        if !include_closed {
            let open = [SprintState::Active, SprintState::Future].map(SprintState::as_str);
            parameters.push(("state", open.join(",")));
        }
        let page = self
            .catalog_page(
                &format!("{BOARDS_PATH}/{board}/sprint"),
                "values",
                &parameters,
                offset,
                Some(board),
            )
            .await?;
        let mut items = Vec::with_capacity(page.items.len());
        for item in page.items {
            let state = match item.state.as_deref().and_then(SprintState::parse) {
                Some(state @ (SprintState::Active | SprintState::Future)) => state,
                Some(SprintState::Closed) if include_closed => SprintState::Closed,
                _ => return Err(Error::Conflict),
            };
            items.push(ScopedSprint {
                board: item.board_id.ok_or(Error::Internal)?,
                id: item.id.parse().map_err(|_| Error::Unavailable)?,
                label: item.label,
                active: state == SprintState::Active,
            });
        }
        Ok(SprintPage {
            items,
            next: page.next,
        })
    }
}

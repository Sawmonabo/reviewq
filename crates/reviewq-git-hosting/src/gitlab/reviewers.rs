//! Authenticated GitLab people search and saved reviewer identity reads.

use std::collections::HashSet;

use futures_util::{StreamExt, TryStreamExt, stream};
use reviewq_core::Error;
use reviewq_core::providers::connections::{
    CatalogItem, CatalogPage, CatalogQuery, CatalogReviewer,
};
use reviewq_core::providers::paging::Position;
use reviewq_core::providers::{safe_label, shown_label};
use serde::{Deserialize, Serialize};
use url::Url;

use super::client::{GitLab, METADATA_LIMIT, NextPiece, User, number, refused, valid_id};

const PAGE_SIZE: usize = 20;

/// Where the reviewer catalog goes on.
#[derive(Deserialize, Serialize)]
enum ReviewerPlace {
    /// The saved reviewers from `offset`.
    Saved { offset: usize },
    /// GitLab's keyset pages in ID order: its next link's query, the last ID read, and how
    /// many rows GitLab sent so far.
    Keyset {
        query: Option<String>,
        last: Option<u64>,
        #[serde(default)]
        read: u32,
    },
    /// GitLab's offset page `page` in ID order, when it refused keyset pages for the search.
    Offset { page: u32, last: Option<u64> },
}

impl GitLab {
    /// One page of people for the reviewer search: the saved reviewers, one person by
    /// `#number`, or GitLab's user search. A search reads on until the page holds 20 matches
    /// or the search ends, so no page is shown empty.
    pub(super) async fn reviewer_catalog(&self, query: CatalogQuery) -> Result<CatalogPage, Error> {
        if !query.states.is_empty() {
            return Err(Error::InvalidRequest);
        }
        let place = query
            .position
            .as_ref()
            .map(Position::read::<ReviewerPlace>)
            .transpose()?;
        let Some(term) = query.text.as_deref().map(str::trim) else {
            let start = match place {
                None => 0,
                Some(ReviewerPlace::Saved { offset }) => offset,
                Some(_) => return Err(Error::CursorExpired),
            };
            let count = query.saved_reviewer_ids.len();
            let ids = query
                .saved_reviewer_ids
                .iter()
                .skip(start)
                .take(PAGE_SIZE)
                .map(|id| number(id.as_str()).map_err(|_| Error::Unavailable))
                .collect::<Result<Vec<_>, _>>()?;
            let items = stream::iter(ids.into_iter().map(|id| self.reviewer(id)))
                .buffered(4)
                .try_filter_map(|item| async move { Ok(item) })
                .try_collect::<Vec<_>>()
                .await?;
            let next = (start + PAGE_SIZE < count)
                .then(|| {
                    Position::new(&ReviewerPlace::Saved {
                        offset: start + PAGE_SIZE,
                    })
                })
                .transpose()?;
            return Ok(CatalogPage { items, next });
        };

        let number = term.strip_prefix('#').unwrap_or(term);
        if !number.is_empty() && number.bytes().all(|ch| ch.is_ascii_digit()) {
            if place.is_some() {
                return Err(Error::InvalidRequest);
            }
            let id = number.parse::<u64>().ok().filter(|id| valid_id(*id));
            return Ok(CatalogPage {
                items: match id {
                    Some(id) => self.reviewer(id).await?.into_iter().collect(),
                    None => Vec::new(),
                },
                next: None,
            });
        }

        let handle = term.strip_prefix('@');
        let text = handle.unwrap_or(term);
        let public_email = handle.is_none() && text.contains('@');
        if text.chars().count() < 2
            || (public_email
                && !text.split_once('@').is_some_and(|(local, host)| {
                    !local.is_empty()
                        && !host.is_empty()
                        && !host.contains('@')
                        && !text.chars().any(char::is_whitespace)
                }))
        {
            return Ok(CatalogPage {
                items: Vec::new(),
                next: None,
            });
        }

        let mut base = self.url("api/v4/users")?;
        base.query_pairs_mut()
            .append_pair(
                if public_email {
                    "public_email"
                } else {
                    "search"
                },
                text,
            )
            .append_pair("order_by", "id")
            .append_pair("sort", "desc")
            .append_pair("per_page", &PAGE_SIZE.to_string());
        let handle = handle.map(str::to_lowercase);
        let mut place = place.unwrap_or(ReviewerPlace::Keyset {
            query: None,
            last: None,
            read: 0,
        });
        let mut items = Vec::new();
        loop {
            let (people, next) = self.user_page(&base, place).await?;
            if public_email {
                let found = stream::iter(people.into_iter().map(|user| self.reviewer(user.id)))
                    .buffered(4)
                    .try_filter_map(|item| async move {
                        Ok(item.filter(|item| {
                            item.reviewer
                                .as_ref()
                                .and_then(|reviewer| reviewer.public_email.as_deref())
                                .is_some_and(|email| email.eq_ignore_ascii_case(text))
                        }))
                    })
                    .try_collect::<Vec<_>>()
                    .await?;
                items.extend(found);
            } else {
                items.extend(
                    people
                        .into_iter()
                        .filter(|user| {
                            handle.as_ref().is_none_or(|handle| {
                                user.username
                                    .as_deref()
                                    .is_some_and(|name| name.to_lowercase().contains(handle))
                            })
                        })
                        .filter_map(reviewer_item),
                );
            }
            match next {
                Some(next) if items.len() < PAGE_SIZE => place = next,
                next => {
                    return Ok(CatalogPage {
                        items,
                        next: next.as_ref().map(Position::new).transpose()?,
                    });
                }
            }
        }
    }

    /// One page of GitLab's user search at `place`, each person below the last ID read once,
    /// and the place after it. A search GitLab will not page by keyset, or a next link that
    /// names the same request, goes on by offset pages from one page before the rows read.
    async fn user_page(
        &self,
        base: &Url,
        place: ReviewerPlace,
    ) -> Result<(Vec<User>, Option<ReviewerPlace>), Error> {
        let (rows, last, next) = match place {
            ReviewerPlace::Keyset { query, last, read } => {
                let mut url = base.clone();
                match &query {
                    Some(query) => url.set_query(Some(query)),
                    None => {
                        url.query_pairs_mut().append_pair("pagination", "keyset");
                    }
                }
                let (headers, rows) = match self.get_page::<Vec<User>>(url.clone()).await {
                    Err(error) if query.is_none() && refused(&error) => {
                        return Box::pin(
                            self.user_page(base, ReviewerPlace::Offset { page: 1, last }),
                        )
                        .await;
                    }
                    result => result?,
                };
                let read = read.saturating_add(u32::try_from(rows.len()).unwrap_or(u32::MAX));
                let next = match self.next_piece(&url, &headers) {
                    None => None,
                    Some(NextPiece {
                        link: Some(next), ..
                    }) => Some(ReviewerPlace::Keyset {
                        query: next.query().map(str::to_owned),
                        last,
                        read,
                    }),
                    Some(_) => Some(ReviewerPlace::Offset {
                        page: (read / u32::try_from(PAGE_SIZE).unwrap_or(u32::MAX)).max(1),
                        last,
                    }),
                };
                (rows, last, next)
            }
            ReviewerPlace::Offset { page, last } => {
                let mut url = base.clone();
                url.query_pairs_mut().append_pair("page", &page.to_string());
                let (headers, rows) = self.get_page::<Vec<User>>(url.clone()).await?;
                let next = self
                    .next_piece(&url, &headers)
                    .map(|next| ReviewerPlace::Offset {
                        page: next.page,
                        last,
                    });
                (rows, last, next)
            }
            ReviewerPlace::Saved { .. } => return Err(Error::CursorExpired),
        };
        let mut ids = HashSet::with_capacity(rows.len());
        let rows = rows
            .into_iter()
            .filter(|user| last.is_none_or(|last| user.id < last) && ids.insert(user.id))
            .collect::<Vec<_>>();
        let lowest = rows.iter().map(|user| user.id).min().or(last);
        let next = next.map(|next| match next {
            ReviewerPlace::Keyset { query, read, .. } => ReviewerPlace::Keyset {
                query,
                last: lowest,
                read,
            },
            ReviewerPlace::Offset { page, .. } => ReviewerPlace::Offset { page, last: lowest },
            saved @ ReviewerPlace::Saved { .. } => saved,
        });
        Ok((rows, next))
    }

    async fn reviewer(&self, id: u64) -> Result<Option<CatalogItem>, Error> {
        if !valid_id(id) {
            return Err(Error::Unavailable);
        }
        let person: User = match self
            .get_json(self.url(&format!("api/v4/users/{id}"))?, METADATA_LIMIT)
            .await
        {
            Ok(person) => person,
            Err(Error::NotFound) => return Ok(None),
            Err(error) => return Err(error),
        };
        if person.id != id {
            return Err(Error::Conflict);
        }
        Ok(reviewer_item(person))
    }
}

/// A person as a reviewer row; `None` without a username to show, which a reviewer is known
/// by. A blank or missing name shows the username.
fn reviewer_item(user: User) -> Option<CatalogItem> {
    let username = user
        .username
        .as_deref()
        .map(|name| shown_label(name, 256, ""))
        .filter(|name| !name.is_empty())?;
    if !valid_id(user.id) {
        return None;
    }
    Some(CatalogItem {
        id: user.id.to_string(),
        label: shown_label(user.name.as_deref().unwrap_or_default(), 512, &username),
        path: None,
        board_id: None,
        state: None,
        board_type: None,
        status_ids: Vec::new(),
        estimate_field: None,
        reviewer: Some(CatalogReviewer {
            username,
            public_email: user
                .public_email
                .and_then(|email| safe_label(&email, 320).ok()),
        }),
        outside_view: None,
    })
}

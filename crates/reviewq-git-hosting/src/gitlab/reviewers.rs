//! Authenticated GitLab people search and saved reviewer identity reads.

use futures_util::{StreamExt, TryStreamExt, stream};
use reviewq_core::Error;
use reviewq_core::providers::connections::{
    CatalogItem, CatalogPage, CatalogQuery, CatalogReviewer,
};
use reviewq_core::providers::safe_label;

use super::client::{GitLab, METADATA_LIMIT, User, next_page, number, valid_id};

const PAGE_SIZE: usize = 20;
const MAX_PAGES: u32 = 100;

impl GitLab {
    pub(super) async fn reviewer_catalog(&self, query: CatalogQuery) -> Result<CatalogPage, Error> {
        if !query.states.is_empty() || query.offset >= MAX_PAGES {
            return Err(Error::InvalidRequest);
        }
        let Some(term) = query.text.as_deref().map(str::trim) else {
            let start = query.offset as usize * PAGE_SIZE;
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
            let next = (start + PAGE_SIZE < count).then_some(query.offset + 1);
            return Ok(CatalogPage { items, next });
        };

        let number = term.strip_prefix('#').unwrap_or(term);
        if !number.is_empty() && number.bytes().all(|ch| ch.is_ascii_digit()) {
            if query.offset != 0 {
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

        let page = query.offset + 1;
        let mut url = self.url("api/v4/users")?;
        url.query_pairs_mut()
            .append_pair(
                if public_email {
                    "public_email"
                } else {
                    "search"
                },
                text,
            )
            .append_pair("page", &page.to_string())
            .append_pair("per_page", &PAGE_SIZE.to_string());
        let (headers, body) = self.get(url, METADATA_LIMIT).await?;
        let people: Vec<User> = serde_json::from_slice(&body).map_err(|_| Error::Unavailable)?;
        if !people.iter().all(named) {
            return Err(Error::Unavailable);
        }
        if people.len() > PAGE_SIZE {
            return Err(Error::PayloadTooLarge);
        }
        let next = next_page(&headers, page)?
            .filter(|_| !people.is_empty() && page < MAX_PAGES)
            .map(|_| page);
        let items = if public_email {
            stream::iter(people.into_iter().map(|user| self.reviewer(user.id)))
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
                .await?
        } else {
            let handle = handle.map(str::to_lowercase);
            people
                .into_iter()
                .filter(|user| {
                    handle.as_ref().is_none_or(|handle| {
                        user.username
                            .as_deref()
                            .is_some_and(|name| name.to_lowercase().contains(handle))
                    })
                })
                .map(reviewer_item)
                .collect::<Result<Vec<_>, _>>()?
        };
        Ok(CatalogPage { items, next })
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
        if !named(&person) {
            return Err(Error::Unavailable);
        }
        if person.id != id {
            return Err(Error::Conflict);
        }
        reviewer_item(person).map(Some)
    }
}

/// Whether GitLab sent the person's username and name, which a reviewer is shown with.
fn named(user: &User) -> bool {
    user.username.is_some() && user.name.is_some()
}

fn reviewer_item(user: User) -> Result<CatalogItem, Error> {
    if !valid_id(user.id) {
        return Err(Error::Unavailable);
    }
    Ok(CatalogItem {
        id: user.id.to_string(),
        label: safe_label(user.name.as_deref().ok_or(Error::Unavailable)?, 512)?,
        path: None,
        board_id: None,
        state: None,
        board_type: None,
        status_ids: Vec::new(),
        estimate_field: None,
        reviewer: Some(CatalogReviewer {
            username: safe_label(user.username.as_deref().ok_or(Error::Unavailable)?, 256)?,
            public_email: user
                .public_email
                .and_then(|email| safe_label(&email, 320).ok()),
        }),
        outside_view: None,
    })
}

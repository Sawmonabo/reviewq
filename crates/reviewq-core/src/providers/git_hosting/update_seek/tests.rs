use std::cmp::Reverse;
use std::collections::BTreeSet;

use reviewq_protocol::ids::provider::MergeRequestIid;

use super::UpdateSeek;

/// Three rows a page, so a short list spans several.
const PAGE: usize = 3;

/// The rows the Git host lists of `(iid, updated at)`, oldest update first and newest ID first within
/// one moment, from `since` inclusive.
fn listed(list: &[(u64, i64)], since: Option<i64>) -> Vec<(u64, i64)> {
    let mut rows: Vec<_> = list
        .iter()
        .copied()
        .filter(|(_, at)| since.is_none_or(|since| *at >= since))
        .collect();
    rows.sort_by_key(|(iid, at)| (*at, Reverse(*iid)));
    rows
}

/// One read as the Git host's reader makes it: the page after `skip` rows, whether more follow, and
/// then the row before the page when `seek` counts.
fn read(list: &[(u64, i64)], seek: UpdateSeek) -> (Vec<(u64, i64)>, bool, UpdateSeek) {
    let rows = listed(list, seek.since());
    let start = (seek.skip() as usize).min(rows.len());
    let end = (start + PAGE).min(rows.len());
    let page = rows[start..end].to_vec();
    let at_boundary = seek
        .boundary()
        .and_then(|(offset, _)| rows.get(offset as usize).map(|(iid, _)| number(*iid)));
    let moved = seek.moved(at_boundary.as_ref());
    let next = seek
        .next(
            page.iter().map(|(_, at)| *at),
            page.last().map(|(iid, _)| number(*iid)),
            at_boundary,
            None,
        )
        .unwrap();
    (page, end < rows.len() || moved, next)
}

/// !2 is updated after the first page is read, so it leaves its place and every later row
/// moves up one: read by page number, !4 would slide onto the page already read. Four rows
/// share one moment, more than a page holds, so the read moves on by count there; !8 is updated
/// after the first page of them, so the rows after it move up and counting on would pass over
/// !5, and the read starts the moment again.
#[test]
fn a_scan_reads_every_row_while_the_list_moves() {
    let mut list = vec![(1, 10), (2, 20), (3, 30), (4, 40), (9, 60)];
    list.extend((5..=8).map(|iid| (iid, 50)));
    let mut seek = UpdateSeek::new(None);
    let mut seen = BTreeSet::new();
    let mut reads = 0;
    let mut again = false;
    loop {
        let counting = seek.skip() > 0;
        let (rows, more, next) = read(&list, seek.clone());
        again |= counting && next.skip() == 0 && next.since() == seek.since();
        seek = next;
        seen.extend(rows.iter().map(|(iid, _)| *iid));
        reads += 1;
        let moved = match reads {
            1 => Some((2, 100)),
            3 => Some((8, 70)),
            _ => None,
        };
        if let Some((iid, at)) = moved {
            list.retain(|(kept, _)| *kept != iid);
            list.push((iid, at));
        }
        if !more {
            break;
        }
    }
    assert_eq!(seen, (1..=9).collect());
    assert!(again, "the moment was read again from its start");
}

fn number(iid: u64) -> MergeRequestIid {
    MergeRequestIid::new(&iid.to_string()).unwrap()
}

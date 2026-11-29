use std::cmp::Reverse;
use std::collections::BTreeSet;

use super::UpdateSeek;

/// Three rows a page, so a short list spans several.
const PAGE: usize = 3;

/// The page GitLab answers for a list of `(iid, updated at)` rows read oldest update first,
/// newest ID first within one moment, from `since` inclusive after `skip` rows, and whether
/// more pages follow.
fn read(list: &[(u64, i64)], seek: UpdateSeek) -> (Vec<(u64, i64)>, bool) {
    let mut rows: Vec<_> = list
        .iter()
        .copied()
        .filter(|(_, at)| seek.since().is_none_or(|since| *at >= since))
        .collect();
    rows.sort_by_key(|(iid, at)| (*at, Reverse(*iid)));
    let start = (seek.skip() as usize).min(rows.len());
    let end = (start + PAGE).min(rows.len());
    (rows[start..end].to_vec(), end < rows.len())
}

/// !2 is updated after the first page is read, so it leaves its place and every later row
/// moves up one: read by page number, !4 would slide onto the page already read. Four rows
/// share one moment, more than a page holds, so the read also has to move on by count.
#[test]
fn a_scan_reads_every_row_while_the_list_moves() {
    let mut list = vec![(1, 10), (2, 20), (3, 30), (4, 40), (9, 60)];
    list.extend((5..=8).map(|iid| (iid, 50)));
    let mut seek = UpdateSeek::new(None);
    let mut seen = BTreeSet::new();
    let mut reads = 0;
    let mut counted = false;
    loop {
        let (rows, more) = read(&list, seek);
        counted |= seek.skip() > 0;
        seek.advance(rows.iter().map(|(_, at)| *at)).unwrap();
        seen.extend(rows.iter().map(|(iid, _)| *iid));
        reads += 1;
        if reads == 1 {
            list.retain(|(iid, _)| *iid != 2);
            list.push((2, 100));
        }
        if !more {
            break;
        }
    }
    assert_eq!(seen, (1..=9).collect());
    assert!(counted, "the same-moment rows moved on by count");
}

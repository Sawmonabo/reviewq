use super::OffsetPlace;

/// The IDs of the rows of `list` from offset `start`, at most `count` of them.
fn window(list: &[u32], start: u32, count: u32) -> Vec<String> {
    list.iter()
        .skip(start as usize)
        .take(count as usize)
        .map(u32::to_string)
        .collect()
}

/// One page of 100 read as the rule asks, asking again where it says to back up: the rows not
/// shown before, and whether the provider's answer was its last.
fn page(place: &mut OffsetPlace, list: &[u32]) -> (Vec<u32>, bool) {
    loop {
        let (start, count) = place.request(100);
        let rows = window(list, start, count);
        if let Some(first) = place.take(start, None, rows.iter().map(String::as_str)) {
            let ended = rows.len() < count as usize;
            let shown = rows[first..].iter().map(|id| id.parse().unwrap()).collect();
            return (shown, ended);
        }
    }
}

/// Rows that go away or come first between two pages move the rows not yet read. The overlap,
/// and backing up when more rows went than it covers, still show every row once, up to the end
/// of the list.
#[test]
fn an_offset_list_that_moves_between_pages_shows_each_row_once_to_its_end() {
    let mut list: Vec<u32> = (0..250).collect();
    let mut place = OffsetPlace::default();
    let (mut shown, ended) = page(&mut place, &list);
    assert!(!ended);
    list.drain(..30);
    let (rows, ended) = page(&mut place, &list);
    shown.extend(rows);
    assert!(!ended);
    list.splice(0..0, [1000, 1001, 1002]);
    let (rows, ended) = page(&mut place, &list);
    shown.extend(rows);
    assert!(ended);
    assert_eq!(shown, (0..250).collect::<Vec<_>>());
}

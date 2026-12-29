//! Group by, as File Explorer's: the list split under headings by name, date modified, type or size.
//! The rows keep the order the sort gave them inside each group; a folder open in the list keeps what's in it. What's
//! here is the splitting and where rows land with headings between them; app/explorer_groups.rs draws and picks.

use std::borrow::Cow;
use std::collections::HashMap;

use crate::explorer::{self, Group, Kind, Row};
use crate::rowfilter;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GroupBy {
    Name,
    Modified,
    Type,
    Size,
}

/// What a view is grouped by, and whether the groups run backwards. None: no groups.
pub type By = Option<(GroupBy, bool)>;

impl GroupBy {
    pub const ALL: [GroupBy; 4] = [GroupBy::Name, GroupBy::Modified, GroupBy::Type, GroupBy::Size];

    pub fn label(self) -> &'static str {
        match self {
            GroupBy::Name => "Name",
            GroupBy::Modified => "Date modified",
            GroupBy::Type => "Type",
            GroupBy::Size => "Size",
        }
    }

    fn key(self) -> &'static str {
        match self {
            GroupBy::Name => "name",
            GroupBy::Modified => "modified",
            GroupBy::Type => "type",
            GroupBy::Size => "size",
        }
    }

    /// The way round it starts, as Explorer's: the newest and the largest first.
    pub fn starts_descending(self) -> bool {
        matches!(self, GroupBy::Modified | GroupBy::Size)
    }
}

/// For the settings file: "type asc", or "-" for no groups.
pub fn format(by: By) -> String {
    by.map_or("-".into(), |(b, desc)| format!("{} {}", b.key(), if desc { "desc" } else { "asc" }))
}

pub fn parse(s: &str) -> By {
    let (b, d) = s.split_once(' ')?;
    Some((GroupBy::ALL.into_iter().find(|x| x.key() == b)?, d == "desc"))
}

/// A group in the list: the first of its rows (an index in the view), how many items it has (not counting what's in open
/// folders) and its heading. Collapsed (`shut`), its rows (`tucked`, indexes of `rows`) aren't in the view, and `start` is
/// where they would be.
#[derive(Clone, PartialEq, Debug)]
pub struct Section {
    pub start: usize,
    pub count: usize,
    pub label: String,
    pub shut: bool,
    pub tucked: Vec<usize>,
}

/// Which group a row goes in: where that stands whichever way round the groups run (folders apart from files by type and
/// size), its place among the rest, and its heading.
type Key = (u8, i64, Cow<'static, str>);

fn key(r: &Row, by: GroupBy, folders: Group, today: (i32, u32, u32)) -> Key {
    let folder_pos = if folders == Group::FilesFirst { 2 } else { 0 };
    match by {
        GroupBy::Name => {
            let (rank, label) = match r.name.chars().next().map(|c| c.to_ascii_uppercase()) {
                Some('0'..='9') => (0, "0 \u{2013} 9"),
                Some('A'..='H') => (1, "A \u{2013} H"),
                Some('I'..='P') => (2, "I \u{2013} P"),
                Some('Q'..='Z') => (3, "Q \u{2013} Z"),
                _ => (4, "Other"),
            };
            (1, rank, label.into())
        }
        GroupBy::Modified => match rowfilter::local_days(r.stamp) {
            Some(d) => {
                let (rank, label) = date_group(d, today);
                (1, rank, label.into())
            }
            None => (3, 0, "No date".into()),
        },
        GroupBy::Type if r.is_folder() => (folder_pos, 0, if r.kind == Kind::Drive { "Drives" } else { "Folders" }.into()),
        GroupBy::Type => (1, 0, r.type_name().into()),
        GroupBy::Size if r.is_folder() => (folder_pos, 0, if r.kind == Kind::Drive { "Drives" } else { "Folders" }.into()),
        GroupBy::Size => {
            let i = rowfilter::SIZES.iter().position(|&(_, _, lo, hi)| r.size >= lo && r.size < hi).unwrap_or(rowfilter::SIZES.len() - 1);
            (1, i as i64, rowfilter::SIZES[i].1.into())
        }
    }
}

/// The heading a local day goes under, and its place, the oldest lowest. Weeks start on Monday, as the date filter's.
fn date_group(d: i64, (y, m, day): (i32, u32, u32)) -> (i64, &'static str) {
    let first = rowfilter::days_from_civil;
    let today = first(y, m, day);
    let monday = today - (today + 3).rem_euclid(7);
    let last_month = if m == 1 { first(y - 1, 12, 1) } else { first(y, m - 1, 1) };
    let from = [
        (today + 1, "In the future"),
        (today, "Today"),
        (today - 1, "Yesterday"),
        (monday, "Earlier this week"),
        (monday - 7, "Last week"),
        (first(y, m, 1), "Earlier this month"),
        (last_month, "Last month"),
        (first(y, 1, 1), "Earlier this year"),
        (first(y - 1, 1, 1), "Last year"),
    ];
    match from.iter().position(|&(at, _)| d >= at) {
        Some(i) => ((from.len() - i) as i64, from[i].1),
        None => (0, "Older"),
    }
}

/// `view` (indexes of `rows`, in the sort's order, with each one's step in: `depths`, empty when none has any) split into
/// groups: the view and the steps in their new order, and the groups. Those `shut` says so of (by heading) are collapsed.
pub fn arrange(rows: &[Row], view: &[usize], depths: &[u8], by: GroupBy, desc: bool, folders: Group, shut: impl Fn(&str) -> bool) -> (Vec<usize>, Vec<u8>, Vec<Section>) {
    let today = rowfilter::today();
    // Each group's runs of the view: an item and whatever is under it.
    let mut at: HashMap<Key, usize> = HashMap::new();
    let mut groups: Vec<(Key, Vec<std::ops::Range<usize>>)> = Vec::new();
    let mut i = 0;
    while i < view.len() {
        let start = i;
        i += 1;
        while depths.get(i).is_some_and(|&d| d > 0) {
            i += 1;
        }
        let k = key(&rows[view[start]], by, folders, today);
        let g = *at.entry(k).or_insert_with_key(|k| {
            groups.push((k.clone(), Vec::new()));
            groups.len() - 1
        });
        groups[g].1.push(start..i);
    }
    crate::order::sort_by(&mut groups, |((pa, ra, la), _), ((pb, rb, lb), _)| {
        let inner = ra.cmp(rb).then_with(|| explorer::natural(la, lb));
        pa.cmp(pb).then(if desc { inner.reverse() } else { inner })
    });
    let mut out = Vec::with_capacity(view.len());
    let mut steps = Vec::with_capacity(depths.len());
    let mut sections = Vec::with_capacity(groups.len());
    for ((_, _, label), runs) in groups {
        let shut = shut(&label);
        let tucked = if shut { runs.iter().flat_map(|r| view[r.clone()].iter().copied()).collect() } else { Vec::new() };
        sections.push(Section { start: out.len(), count: runs.len(), label: label.into_owned(), shut, tucked });
        for r in runs.into_iter().filter(|_| !shut) {
            out.extend_from_slice(&view[r.clone()]);
            if !depths.is_empty() {
                steps.extend_from_slice(&depths[r]);
            }
        }
    }
    (out, steps, sections)
}

/// Where Details' rows are, down the list's content: each `rh` tall, with a heading `head` tall over the first of each
/// group (`starts`, in order; none without groups; a collapsed group's is the next one's too).
#[derive(Clone, Debug)]
pub struct Spots {
    pub starts: Vec<usize>,
    pub rh: f32,
    pub head: f32,
}

impl Spots {
    /// Row `i`'s top.
    pub fn y(&self, i: usize) -> f32 {
        i as f32 * self.rh + self.starts.partition_point(|&s| s <= i) as f32 * self.head
    }

    /// Heading `k`'s top (the first row's place when there's no such heading any more).
    pub fn head_y(&self, k: usize) -> f32 {
        let Some(&start) = self.starts.get(k) else { return 0.0 };
        start as f32 * self.rh + k as f32 * self.head
    }

    /// Row `i`'s top, or its heading's when it's the first under one.
    pub fn y_with_head(&self, i: usize) -> f32 {
        self.y(i) - if self.starts.binary_search(&i).is_ok() { self.head } else { 0.0 }
    }

    /// All `n` rows and the headings.
    pub fn len(&self, n: usize) -> f32 {
        n as f32 * self.rh + self.starts.len() as f32 * self.head
    }

    /// The first row of row `i`'s group.
    pub fn start_of(&self, i: usize) -> usize {
        self.starts[..self.starts.partition_point(|&s| s <= i)].last().copied().unwrap_or(0)
    }

    /// How many headings start at `y` or above, and which row's place `y` is in, counting from the last of them (below 0
    /// in the heading itself).
    fn place(&self, y: f32) -> (usize, f32) {
        let (mut lo, mut hi) = (0, self.starts.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            if self.starts[mid] as f32 * self.rh + mid as f32 * self.head <= y { lo = mid + 1 } else { hi = mid }
        }
        (lo, (y - lo as f32 * self.head) / self.rh)
    }

    /// The row at `y`, or the first one under a heading there.
    pub fn at(&self, y: f32) -> usize {
        let (k, p) = self.place(y);
        let start = if k > 0 { self.starts[k - 1] } else { 0 };
        (p.floor().max(0.0) as usize).max(start)
    }

    /// The rows from `top` to `bottom`, of `n`: none when that's all heading.
    pub fn between(&self, top: f32, bottom: f32, n: usize) -> std::ops::Range<usize> {
        if n == 0 || bottom < 0.0 {
            return 0..0;
        }
        let (k, p) = self.place(bottom);
        let start = if k > 0 { self.starts[k - 1] } else { 0 };
        let end = if p < start as f32 { start } else { p.floor() as usize + 1 }.min(n);
        let first = self.at(top);
        first.min(end)..end
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_heading_that_went_is_no_crash() {
        assert_eq!(Spots { starts: Vec::new(), rh: 26.0, head: 32.0 }.head_y(2), 0.0);
    }

    fn rows() -> Vec<Row> {
        vec![
            Row::test("Holiday", Kind::Folder, 0, 0),
            Row::test("b.jpg", Kind::Image, 0, 500),
            Row::test("a.png", Kind::Image, 0, 2 << 20),
            Row::test("9.jpg", Kind::Image, 0, 0),
        ]
    }

    fn grouped(by: GroupBy, desc: bool, folders: Group) -> Vec<(String, usize, usize)> {
        let r = rows();
        let (view, depths, s) = arrange(&r, &[0, 1, 2, 3], &[], by, desc, folders, |_| false);
        assert_eq!((view.len(), depths.len()), (4, 0));
        s.into_iter().map(|s| (s.label, s.start, s.count)).collect()
    }

    #[test]
    fn splits_and_orders() {
        let s = |v: &[(&str, usize, usize)]| v.iter().map(|&(l, a, b)| (l.to_string(), a, b)).collect::<Vec<_>>();
        assert_eq!(grouped(GroupBy::Type, false, Group::FoldersFirst), s(&[("Folders", 0, 1), ("JPG file", 1, 2), ("PNG file", 3, 1)]));
        // The other way round, folders stay where the view puts them.
        assert_eq!(grouped(GroupBy::Type, true, Group::FoldersFirst), s(&[("Folders", 0, 1), ("PNG file", 1, 1), ("JPG file", 2, 2)]));
        assert_eq!(grouped(GroupBy::Size, true, Group::FilesFirst), s(&[("Medium (1 \u{2013} 128 MB)", 0, 1), ("Tiny (0 \u{2013} 16 KB)", 1, 1), ("Empty (0 KB)", 2, 1), ("Folders", 3, 1)]));
        assert_eq!(grouped(GroupBy::Name, false, Group::Mixed), s(&[("0 \u{2013} 9", 0, 1), ("A \u{2013} H", 1, 3)]));
        assert_eq!(grouped(GroupBy::Modified, true, Group::Mixed), s(&[("No date", 0, 4)]));
    }

    #[test]
    fn open_folders_keep_whats_in_them() {
        let mut r = rows();
        r.insert(1, Row::test("in it.png", Kind::Image, 0, 1));
        r[1].depth = 1;
        let (view, depths, s) = arrange(&r, &[0, 1, 2, 3, 4], &[0, 1, 0, 0, 0], GroupBy::Type, false, Group::FilesFirst, |_| false);
        assert_eq!(view, [2, 4, 3, 0, 1]);
        assert_eq!(depths, [0, 0, 0, 0, 1]);
        assert_eq!(s.iter().map(|s| (s.start, s.count)).collect::<Vec<_>>(), [(0, 2), (2, 1), (3, 1)]);
    }

    #[test]
    fn collapsed_groups_leave_the_view() {
        let mut r = rows();
        r.insert(1, Row::test("in it.png", Kind::Image, 0, 1));
        r[1].depth = 1;
        let (view, depths, s) = arrange(&r, &[0, 1, 2, 3, 4], &[0, 1, 0, 0, 0], GroupBy::Type, false, Group::FoldersFirst, |l| l != "JPG file");
        assert_eq!((view, depths), (vec![2, 4], vec![0, 0]));
        assert_eq!(s.iter().map(|s| (s.start, s.count, s.shut)).collect::<Vec<_>>(), [(0, 1, true), (0, 2, false), (2, 1, true)]);
        assert_eq!((&s[0].tucked[..], &s[1].tucked[..], &s[2].tucked[..]), (&[0, 1][..], &[][..], &[3][..]));
        // The headings with nothing under them, one after another.
        let p = Spots { starts: s.iter().map(|s| s.start).collect(), rh: 10.0, head: 20.0 };
        assert_eq!([p.head_y(0), p.head_y(1), p.y(0), p.y(1), p.head_y(2), p.len(2)], [0.0, 20.0, 40.0, 50.0, 60.0, 80.0]);
        assert_eq!((p.at(5.0), p.at(45.0), p.start_of(1)), (0, 0, 0));
        assert_eq!((p.between(0.0, 30.0, 2), p.between(0.0, 75.0, 2), p.between(65.0, 75.0, 2)), (0..0, 0..2, 2..2));
    }

    #[test]
    fn dates() {
        // Wednesday 2 December 2026.
        let today = (2026, 12, 2);
        let g = |y, m, d| date_group(rowfilter::days_from_civil(y, m, d), today).1;
        assert_eq!([g(2026, 12, 3), g(2026, 12, 2), g(2026, 12, 1), g(2026, 11, 30)], ["In the future", "Today", "Yesterday", "Earlier this week"]);
        assert_eq!([g(2026, 11, 23), g(2026, 11, 22), g(2026, 10, 31), g(2025, 12, 31), g(2024, 5, 1)], ["Last week", "Last month", "Earlier this year", "Last year", "Older"]);
        // Places fall with the date.
        let base = rowfilter::days_from_civil(2026, 12, 4);
        let ranks: Vec<i64> = (0..900).map(|i| date_group(base - i, today).0).collect();
        assert!(ranks.is_sorted_by(|a, b| a >= b));
    }

    #[test]
    fn rows_between_headings() {
        let s = Spots { starts: vec![0, 2, 5], rh: 10.0, head: 20.0 };
        assert_eq!([s.y(0), s.y(1), s.y(2), s.y(5)], [20.0, 30.0, 60.0, 110.0]);
        assert_eq!((s.y_with_head(2), s.y_with_head(3), s.len(6)), (40.0, 70.0, 120.0));
        for i in 0..6 {
            assert_eq!(s.at(s.y(i) + 5.0), i);
        }
        assert_eq!((s.at(5.0), s.at(45.0), s.start_of(4)), (0, 2, 2));
        assert_eq!(s.between(0.0, 15.0, 6), 0..0, "all heading");
        assert_eq!(s.between(35.0, 50.0, 6), 1..2);
        assert_eq!(s.between(35.0, 65.0, 6), 1..3);
        assert_eq!(s.between(45.0, 500.0, 6), 2..6);
        let plain = Spots { starts: vec![], rh: 10.0, head: 20.0 };
        assert_eq!((plain.y(3), plain.at(35.0), plain.between(12.0, 35.0, 9), plain.len(4)), (30.0, 3, 1..4, 40.0));
        assert_eq!(plain.between(95.0, 99.0, 9), 9..9);
    }

    #[test]
    fn saved() {
        for by in [None, Some((GroupBy::Type, false)), Some((GroupBy::Modified, true))] {
            assert_eq!(parse(&format(by)), by);
        }
        assert_eq!(parse("colour asc"), None);
    }
}

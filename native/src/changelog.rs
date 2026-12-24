//! Settings > What's New: every release's changes, newest first, read from `changelog.txt` (built into the exe).
//!
//! The file is blocks split by blank lines: a block's first line is the version and its date (`3.1.139.0
//! 2026-12-03`), each line after it a change starting with "- ". One block per PUBLIC release: builds
//! in between retitle the top block and merge their changes into it. A test checks it's the manifest's version.

use std::sync::OnceLock;

pub struct Release {
    /// As Settings > About shows versions: the revision left off (`3.1.139`).
    pub version: &'static str,
    /// "3 December 2026".
    pub date: String,
    pub changes: Vec<&'static str>,
}

const TEXT: &str = include_str!("changelog.txt");

/// Every release, newest first.
pub fn releases() -> &'static [Release] {
    static ALL: OnceLock<Vec<Release>> = OnceLock::new();
    ALL.get_or_init(|| parse(TEXT))
}

fn parse(text: &'static str) -> Vec<Release> {
    // By lines (`lines` drops a checkout's \r too); a line that isn't a change starts a block.
    let mut out: Vec<Release> = Vec::new();
    for l in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if let Some(c) = l.strip_prefix("- ") {
            if let Some(r) = out.last_mut() {
                r.changes.push(c.trim());
            }
        } else {
            let (version, date) = l.split_once(' ').unwrap_or((l, ""));
            out.push(Release { version: shown_version(version), date: long_date(date.trim()), changes: Vec::new() });
        }
    }
    out.retain(|r| !r.changes.is_empty());
    out
}

/// `3.1.139.0` as `3.1.139` (build.rs's `LOOKER_VERSION` drops the revision too).
fn shown_version(v: &'static str) -> &'static str {
    match v.match_indices('.').nth(2) {
        Some((i, _)) => &v[..i],
        None => v,
    }
}

/// `2026-12-03` as "3 December 2026"; anything else as it is.
fn long_date(d: &str) -> String {
    const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
    let mut parts = d.split('-');
    let (Some(y), Some(m), Some(day), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else { return d.to_string() };
    match (m.parse::<usize>(), day.parse::<u32>()) {
        (Ok(m @ 1..=12), Ok(day)) => format!("{day} {} {y}", MONTHS[m - 1]),
        _ => d.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts(v: &str) -> Vec<u32> {
        v.split('.').map(|p| p.parse().unwrap()).collect()
    }

    #[test]
    fn reads_blocks() {
        let r = parse("3.1.2.0 2026-12-03\n- One.\n- Two.\n\n3.1.1.0 2026-01-09\n- Three.\n\n3.1.0.0 2026-01-01\n");
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].version, "3.1.2");
        assert_eq!(r[0].date, "3 December 2026");
        assert_eq!(r[0].changes, ["One.", "Two."]);
        assert_eq!(r[1].date, "9 January 2026");
    }

    #[test]
    fn newest_first_and_current() {
        let all = releases();
        assert!(all.len() > 40);
        assert_eq!(all[0].version, env!("LOOKER_VERSION"), "changelog.txt's top block must be this version");
        for w in all.windows(2) {
            assert!(parts(w[0].version) > parts(w[1].version), "{} before {}", w[0].version, w[1].version);
        }
        for r in all {
            assert!(!r.date.contains('-'), "{}: date {}", r.version, r.date);
            for c in &r.changes {
                assert!(!c.is_empty() && !c.contains('`'), "{}: {c}", r.version);
            }
        }
    }
}

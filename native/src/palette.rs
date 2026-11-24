//! The command palette's matching (app/palette.rs is the card): what's typed against each command's name.
//!
//! Every typed letter must appear in the name in order (case and accents aside); the score rewards letters that
//! start words ("np" finds New tab... "Next photo" too, but "New pane" beats "Open"), runs of letters in a row,
//! and a match at the very start, and costs a little for each letter skipped, so the closest names come first.
//! Several words typed each match on their own, anywhere in the name ("tab close" finds Close tab).

/// A command's text folded for matching: lower case, accents off, as chars.
pub fn fold(s: &str) -> Vec<char> {
    s.chars().flat_map(char::to_lowercase).map(plain).collect()
}

/// A letter without its accent (the Latin ones a name here could hold).
fn plain(c: char) -> char {
    match c {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' => 'a',
        'è' | 'é' | 'ê' | 'ë' => 'e',
        'ì' | 'í' | 'î' | 'ï' => 'i',
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' => 'o',
        'ù' | 'ú' | 'û' | 'ü' => 'u',
        'ç' => 'c',
        'ñ' => 'n',
        '\u{2026}' => '.',
        c => c,
    }
}

fn word_start(text: &[char], i: usize) -> bool {
    i == 0 || !text[i - 1].is_alphanumeric() || (text[i].is_uppercase() && text[i - 1].is_lowercase())
}

/// How well `query` matches `text`, and which of `text`'s chars it used; None when it doesn't. Higher is better.
pub fn score(query: &str, text: &str) -> Option<(i32, Vec<usize>)> {
    let words: Vec<Vec<char>> = query.split_whitespace().map(fold).filter(|w| !w.is_empty()).collect();
    if words.is_empty() {
        return Some((0, Vec::new()));
    }
    let original: Vec<char> = text.chars().collect();
    let t = fold(text);
    // `fold` can change the length (a letter whose lower case is two): match on the folded text then, unmarked.
    let same_len = t.len() == original.len();
    let mut total = 0;
    let mut used = Vec::new();
    for w in &words {
        let (s, at) = best(w, &t, if same_len { &original } else { &t })?;
        total += s;
        used.extend(at);
    }
    // Shorter names first among equals: "Copy" before "Copy path" for "copy".
    total -= (t.len() as i32) / 8;
    used.sort_unstable();
    used.dedup();
    Some((total, if same_len { used } else { Vec::new() }))
}

/// The typed words folded, for `in_order`.
pub fn words(query: &str) -> Vec<Vec<char>> {
    query.split_whitespace().map(fold).filter(|w| !w.is_empty()).collect()
}

/// Whether every word's letters appear in `text` in order (folded as `score` folds), without allocating: the cheap
/// test that sorts out a folder's names before `score` places the letters of those left.
pub fn in_order(words: &[Vec<char>], text: &str) -> bool {
    words.iter().all(|w| {
        let mut want = w.iter().peekable();
        for c in text.chars().flat_map(char::to_lowercase).map(plain) {
            if want.peek() == Some(&&c) {
                want.next();
            }
            if want.peek().is_none() {
                return true;
            }
        }
        want.peek().is_none()
    })
}

/// The best placing of one word's letters in `t`: every start of its first letter is tried, each then taking the
/// next letters greedily (word starts first when one is near).
fn best(w: &[char], t: &[char], original: &[char]) -> Option<(i32, Vec<usize>)> {
    let mut found: Option<(i32, Vec<usize>)> = None;
    for start in (0..t.len()).filter(|&i| t[i] == w[0]) {
        let Some((s, at)) = place(w, t, original, start) else { continue };
        if found.as_ref().is_none_or(|(b, _)| s > *b) {
            found = Some((s, at));
        }
    }
    found
}

fn place(w: &[char], t: &[char], original: &[char], start: usize) -> Option<(i32, Vec<usize>)> {
    let mut at = vec![start];
    let mut s = if start == 0 { 30 } else if word_start(original, start) { 20 } else { 0 };
    let mut i = start;
    for (k, &c) in w.iter().enumerate().skip(1) {
        // The next letter: right after the last if it's there (a run), else the nearest word start with it that
        // leaves room for the letters after, else the nearest of it at all.
        let fits = |j: usize| fits_after(&w[k + 1..], t, j);
        let next = if t.get(i + 1) == Some(&c) {
            i + 1
        } else {
            let rest = (i + 1)..t.len();
            rest.clone().find(|&j| t[j] == c && word_start(original, j) && fits(j)).or_else(|| rest.clone().find(|&j| t[j] == c))?
        };
        if next == i + 1 {
            s += 15;
        } else if word_start(original, next) {
            s += 12;
            s -= ((next - i - 1) as i32).min(10) / 3;
        } else {
            s -= ((next - i - 1) as i32).min(10);
        }
        at.push(next);
        i = next;
    }
    Some((s, at))
}

/// Whether `rest` still appears in order in `t` after index `j`.
fn fits_after(rest: &[char], t: &[char], j: usize) -> bool {
    let mut it = t[j + 1..].iter();
    rest.iter().all(|c| it.any(|x| x == c))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rank<'a>(q: &str, names: &[&'a str]) -> Vec<&'a str> {
        let mut v: Vec<(i32, &str)> = names.iter().filter_map(|n| score(q, n).map(|(s, _)| (s, *n))).collect();
        v.sort_by(|a, b| b.0.cmp(&a.0));
        v.into_iter().map(|(_, n)| n).collect()
    }

    #[test]
    fn letters_in_order_or_nothing() {
        assert!(score("cpy", "Copy path").is_some());
        assert!(score("ycp", "Copy path").is_none());
        assert!(score("", "Anything").is_some());
        assert!(score("zzz", "Copy").is_none());
    }

    #[test]
    fn word_starts_and_runs_come_first() {
        let names = ["Open in new tab", "New tab", "Close other tabs", "Reveal in Explorer\u{2026}"];
        assert_eq!(rank("new tab", &names)[0], "New tab");
        assert_eq!(rank("nt", &names)[0], "New tab");
        assert_eq!(rank("close", &names)[0], "Close other tabs");
        assert_eq!(rank("rev", &names), vec!["Reveal in Explorer\u{2026}"]);
    }

    #[test]
    fn shorter_names_win_ties() {
        assert_eq!(rank("copy", &["Copy path", "Copy"])[0], "Copy");
    }

    #[test]
    fn words_match_anywhere() {
        assert!(score("tab close", "Close tab").is_some());
        assert!(score("sizes folder", "Folders and files: Folder sizes").is_some());
    }

    #[test]
    fn in_order_agrees_with_score() {
        for (q, t) in [("cpy", "Copy path"), ("ycp", "Copy path"), ("tab close", "Close tab"), ("CAFE", "Café"), ("dsc 12", "DSC_0012.JPG"), ("zz", "Copy")] {
            assert_eq!(in_order(&words(q), t), score(q, t).is_some(), "{q} in {t}");
        }
        assert!(in_order(&words(""), "anything"));
    }

    #[test]
    fn case_and_accents_fold() {
        assert!(score("CAFE", "Café").is_some());
        assert_eq!(score("cop", "Copy").unwrap().1, vec![0, 1, 2]);
    }
}

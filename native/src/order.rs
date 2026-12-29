//! Names in File Explorer's order ("img9" before "img10"), and a sort that no order can stop.
//!
//! Windows' own comparison (`StrCmpLogicalW`) goes round in a circle on names with a superscript, a circled digit or a
//! fraction (1 < 02 < ½ < 1), and Rust's sort ends the program when it notices one: a folder with "x².png" among
//! x1.png to x27.png closed Looker (2026-12-29). So those characters are compared as plain digits (`folded`), and names
//! are sorted here (`sort_by`), where a circle nobody has met yet would only cost the right order.

use std::cmp::Ordering;

use windows::Win32::Globalization::{FoldStringW, MAP_COMPOSITE, MAP_FOLDCZONE, MAP_FOLDDIGITS};
use windows::Win32::UI::Shell::StrCmpLogicalW;
use windows::core::HSTRING;

/// Characters with a number's value that aren't plain digits: superscripts, circled and Roman numbers, fractions, other
/// scripts' digits, the symbols made of them (㏠, dice), and two marks Windows takes for a zero.
fn odd(c: char) -> bool {
    c >= '\u{80}' && (c.is_numeric() || matches!(c, '\u{1BB}' | '\u{6DF}' | '\u{6E0}' | '\u{2680}'..='\u{2685}' | '\u{32C0}'..='\u{32CB}' | '\u{3358}'..='\u{3370}' | '\u{33E0}'..='\u{33FE}' | '\u{A830}'..='\u{A835}'))
}

/// `name` as it's compared: the odd number characters as plain digits (² as 2, ½ as 0.50).
pub fn folded(name: &str) -> HSTRING {
    if name.is_ascii() || !name.chars().any(odd) {
        return HSTRING::from(name);
    }
    let mut out = String::with_capacity(name.len() + 8);
    for c in name.chars() {
        if !odd(c) {
            out.push(c);
            continue;
        }
        let fraction = match c {
            // Two marks over Arabic letters, shaped like a zero: nothing on their own.
            '\u{6DF}' | '\u{6E0}' => continue,
            '¼' => 0.25,
            '½' => 0.5,
            '¾' => 0.75,
            '⅐' => 1.0 / 7.0,
            '⅑' => 1.0 / 9.0,
            '⅒' => 0.1,
            '⅓' => 1.0 / 3.0,
            '⅔' => 2.0 / 3.0,
            '⅕' => 0.2,
            '⅖' => 0.4,
            '⅗' => 0.6,
            '⅘' => 0.8,
            '⅙' => 1.0 / 6.0,
            '⅚' => 5.0 / 6.0,
            '⅛' => 0.125,
            '⅜' => 0.375,
            '⅝' => 0.625,
            '⅞' => 0.875,
            _ => {
                match plain(c) {
                    Some(s) => out.push_str(&s),
                    // No digits of its own: a letter that sorts after the numbers.
                    None => out.push('一'),
                }
                continue;
            }
        };
        // (1½ is 1.50, after 1 and before 2.)
        let s = format!("{fraction:.3}");
        out.push_str(if out.ends_with(|c: char| c.is_ascii_digit()) { &s[1..] } else { &s });
    }
    HSTRING::from(out)
}

/// The plain digits Windows makes of `c`, if that's all there is to it.
fn plain(c: char) -> Option<String> {
    let mut units = [0u16; 2];
    let src = c.encode_utf16(&mut units);
    [MAP_FOLDDIGITS, MAP_FOLDCZONE | MAP_FOLDDIGITS | MAP_COMPOSITE].into_iter().find_map(|how| {
        let mut buf = [0u16; 32];
        let n = unsafe { FoldStringW(how, src, Some(&mut buf)) };
        let s: String = String::from_utf16_lossy(&buf[..n.max(0) as usize]).chars().filter(|c| !matches!(c, '(' | ')' | '.')).collect();
        (!s.is_empty() && s.chars().all(|c| c.is_ascii_digit())).then_some(s)
    })
}

/// Two names already `folded`, case-insensitive.
pub fn compare(a: &HSTRING, b: &HSTRING) -> Ordering {
    unsafe { StrCmpLogicalW(a, b) }.cmp(&0)
}

pub fn natural(a: &str, b: &str) -> Ordering {
    compare(&folded(a), &folded(b))
}

/// `slice::sort_by` (equal items keep their order) that any `cmp` is safe with: merged here, since the standard one
/// panics on an order that isn't one.
pub fn sort_by<T>(items: &mut [T], mut cmp: impl FnMut(&T, &T) -> Ordering) {
    let n = items.len();
    let mut from: Vec<u32> = (0..n as u32).collect();
    let mut to = from.clone();
    let mut width = 1;
    while width < n {
        for start in (0..n).step_by(width * 2) {
            let (mid, end) = ((start + width).min(n), (start + width * 2).min(n));
            // Already in order (a list sorted again usually is).
            if mid == end || cmp(&items[from[mid - 1] as usize], &items[from[mid] as usize]) != Ordering::Greater {
                to[start..end].copy_from_slice(&from[start..end]);
                continue;
            }
            let (mut i, mut j) = (start, mid);
            for slot in &mut to[start..end] {
                let left = j == end || (i < mid && cmp(&items[from[i] as usize], &items[from[j] as usize]) != Ordering::Greater);
                let k = if left { &mut i } else { &mut j };
                *slot = from[*k];
                *k += 1;
            }
        }
        std::mem::swap(&mut from, &mut to);
        width *= 2;
    }
    // `to` turned into where each item goes, and the items put there.
    for (place, &item) in from.iter().enumerate() {
        to[item as usize] = place as u32;
    }
    for i in 0..n {
        while to[i] as usize != i {
            let j = to[i] as usize;
            items.swap(i, j);
            to.swap(i, j);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorts_as_the_standard_sort_does() {
        let mut seed = 7u64;
        for n in [0usize, 1, 2, 3, 20, 21, 64, 65, 1000, 4097] {
            let mut a: Vec<(u32, usize)> = (0..n)
                .map(|i| {
                    seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                    ((seed >> 40) as u32 % 200, i)
                })
                .collect();
            let mut b = a.clone();
            sort_by(&mut a, |x, y| x.0.cmp(&y.0));
            b.sort_by(|x, y| x.0.cmp(&y.0));
            assert_eq!(a, b, "{n}");
            sort_by(&mut a, |x, y| y.0.cmp(&x.0));
            b.sort_by(|x, y| y.0.cmp(&x.0));
            assert_eq!(a, b, "{n} descending");
        }
        // An order that isn't one: every item still there.
        let mut v: Vec<u32> = (0..500).collect();
        sort_by(&mut v, |_, _| Ordering::Greater);
        v.sort();
        assert!(v.iter().enumerate().all(|(i, &x)| i as u32 == x));
    }

    #[test]
    fn odd_numbers_go_where_the_plain_ones_do() {
        let sorted = |names: &[&str]| {
            let mut v: Vec<String> = names.iter().map(|s| s.to_string()).collect();
            sort_by(&mut v, |a, b| natural(a, b));
            v
        };
        assert_eq!(sorted(&["x10", "x²", "x3", "x1"]), ["x1", "x²", "x3", "x10"]);
        assert_eq!(sorted(&["3.jpg", "②.jpg", "10.jpg", "①.jpg"]), ["①.jpg", "②.jpg", "3.jpg", "10.jpg"]);
        assert_eq!(sorted(&["2 cups", "1½ cups", "½ cup", "1 cup", "¾ cup", "02 cups", "¼ cup"]), ["¼ cup", "½ cup", "¾ cup", "1 cup", "1½ cups", "02 cups", "2 cups"]);
        assert_eq!(sorted(&["img10", "IMG9", "img1"]), ["img1", "IMG9", "img10"]);
    }

    /// Every character, next to plain numbers in the places names have them: no circles.
    #[test]
    fn no_character_makes_a_circle() {
        let chars = (0x20u32..0x1_0000).chain(0x1D7CE..0x1D800).chain(0x1F100..0x1F110).filter_map(char::from_u32);
        let mut bad = Vec::new();
        for c in chars {
            for (pre, post) in [("", ""), ("x", ""), ("", " a"), ("a", "b"), ("1", "")] {
                let c = c.to_string();
                let h: Vec<HSTRING> = [c.as_str(), "1", "02", "2", "3", "10", "a", "z", "-", " ", ""].iter().map(|m| folded(&format!("{pre}{m}{post}"))).collect();
                let o: Vec<Vec<Ordering>> = h.iter().map(|a| h.iter().map(|b| compare(a, b)).collect()).collect();
                let all = 0..h.len();
                let circle = all.clone().any(|i| all.clone().any(|j| o[i][j] != o[j][i].reverse() || all.clone().any(|k| o[i][j].is_le() && o[j][k].is_le() && o[i][k].is_gt())));
                if circle && bad.last() != Some(&c) {
                    bad.push(c);
                }
            }
        }
        assert!(bad.is_empty(), "{bad:?}");
    }
}

//! Excel's number formats: a cell's stored value shown as Excel shows it ("1,234.50", "12%", "$1,200", "3/04/2026",
//! "9:05 AM"). Format codes are sections split by `;` (positive; negative; zero; text) made of digit placeholders
//! (`0 # ?`), separators, `%`, exponents, date and time parts, quoted literals, `[Red]`-style colours and `[$€-409]`
//! currency tags. Enough of it for what real workbooks use; anything stranger falls back to General.

/// What a format makes of a value: the text, and a colour the format asks for (`[Red]`).
#[derive(Debug, PartialEq)]
pub struct Shown {
    pub text: String,
    pub color: Option<u32>,
}

/// The built-in formats by id (ECMA-376 18.8.30); 14 and 22 are the locale's short date (and time), handled apart.
pub fn builtin(id: u32) -> Option<&'static str> {
    Some(match id {
        0 => "General",
        1 => "0",
        2 => "0.00",
        3 => "#,##0",
        4 => "#,##0.00",
        5 => "\"$\"#,##0_);(\"$\"#,##0)",
        6 => "\"$\"#,##0_);[Red](\"$\"#,##0)",
        7 => "\"$\"#,##0.00_);(\"$\"#,##0.00)",
        8 => "\"$\"#,##0.00_);[Red](\"$\"#,##0.00)",
        9 => "0%",
        10 => "0.00%",
        11 => "0.00E+00",
        12 => "# ?/?",
        13 => "# ??/??",
        15 => "d-mmm-yy",
        16 => "d-mmm",
        17 => "mmm-yy",
        18 => "h:mm AM/PM",
        19 => "h:mm:ss AM/PM",
        20 => "h:mm",
        21 => "h:mm:ss",
        37 => "#,##0 ;(#,##0)",
        38 => "#,##0 ;[Red](#,##0)",
        39 => "#,##0.00;(#,##0.00)",
        40 => "#,##0.00;[Red](#,##0.00)",
        41 => "_(* #,##0_);_(* \\(#,##0\\);_(* \"-\"_);_(@_)",
        42 => "_(\"$\"* #,##0_);_(\"$\"* \\(#,##0\\);_(\"$\"* \"-\"_);_(@_)",
        43 => "_(* #,##0.00_);_(* \\(#,##0.00\\);_(* \"-\"??_);_(@_)",
        44 => "_(\"$\"* #,##0.00_);_(\"$\"* \\(#,##0.00\\);_(\"$\"* \"-\"??_);_(@_)",
        45 => "mm:ss",
        46 => "[h]:mm:ss",
        47 => "mm:ss.0",
        48 => "##0.0E+0",
        49 => "@",
        _ => return None,
    })
}

/// The locale's short date pattern as a format code (14), e.g. "d/MM/yyyy" -> "d/mm/yyyy". Passed in by the
/// caller (Windows' own setting), so this module stays pure.
pub fn short_date_code(windows_pattern: &str) -> String {
    windows_pattern.replace('M', "m")
}

// --- Dates ----------------------------------------------------------------------------------------------------

/// A serial date as (year, month, day, hour, minute, second, fraction of a second). Excel's 1900 system counts the
/// non-existent 29 February 1900 (serial 60), as Lotus did.
pub fn serial_to_date(v: f64, date1904: bool) -> Option<(i64, u32, u32, u32, u32, u32, f64)> {
    if !v.is_finite() || v < 0.0 || v > 2_958_465.999_999 {
        return None;
    }
    let mut days = v.floor() as i64;
    let mut secs = ((v - v.floor()) * 86400.0 * 1000.0).round() / 1000.0;
    if secs >= 86400.0 {
        secs -= 86400.0;
        days += 1;
    }
    let (y, m, d) = if date1904 {
        civil(days + days_from_civil(1904, 1, 1))
    } else if days == 60 {
        (1900, 2, 29)
    } else if days == 0 {
        (1900, 1, 0)
    } else {
        // 1 = 1 Jan 1900; past 60 the phantom leap day is taken out.
        let d = if days > 60 { days - 1 } else { days };
        civil(d - 1 + days_from_civil(1900, 1, 1))
    };
    let whole = secs.floor() as u32;
    Some((y, m, d, whole / 3600, whole / 60 % 60, whole % 60, secs - secs.floor()))
}

/// Days since 1970-01-01 (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = m as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];

// --- Tokens ---------------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Lit(String),
    /// A digit placeholder: '0', '#' or '?'.
    Digit(char),
    Point,
    Comma,
    Percent,
    /// E+ / E- and whether the sign always shows.
    Exp(bool),
    Slash,
    Date(String),
    AmPm(bool),
    Elapsed(char),
    Text,
}

struct Section {
    toks: Vec<Tok>,
    color: Option<u32>,
    cond: Option<(String, f64)>,
}

fn color_name(s: &str) -> Option<u32> {
    Some(match s.to_ascii_lowercase().as_str() {
        "red" => 0xFF0000,
        "blue" => 0x0000FF,
        "green" => 0x00FF00,
        "yellow" => 0xFFFF00,
        "magenta" => 0xFF00FF,
        "cyan" => 0x00FFFF,
        "white" => 0xFFFFFF,
        "black" => 0x000000,
        _ => return None,
    })
}

fn split_sections(code: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let (mut quoted, mut chars) = (false, code.chars().peekable());
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                quoted = !quoted;
                out.last_mut().unwrap().push(c);
            }
            '\\' if !quoted => {
                out.last_mut().unwrap().push(c);
                if let Some(n) = chars.next() {
                    out.last_mut().unwrap().push(n);
                }
            }
            ';' if !quoted => out.push(String::new()),
            _ => out.last_mut().unwrap().push(c),
        }
    }
    out
}

fn tokenize(s: &str) -> Section {
    let mut toks = Vec::new();
    let (mut color, mut cond) = (None, None);
    let c: Vec<char> = s.chars().collect();
    let mut i = 0;
    let lit = |toks: &mut Vec<Tok>, s: &str| {
        if let Some(Tok::Lit(l)) = toks.last_mut() {
            l.push_str(s);
        } else {
            toks.push(Tok::Lit(s.to_string()));
        }
    };
    while i < c.len() {
        let ch = c[i];
        let lower = ch.to_ascii_lowercase();
        match ch {
            '"' => {
                let end = c[i + 1..].iter().position(|&x| x == '"').map_or(c.len(), |p| i + 1 + p);
                lit(&mut toks, &c[i + 1..end.min(c.len())].iter().collect::<String>());
                i = end + 1;
                continue;
            }
            '\\' => {
                if let Some(n) = c.get(i + 1) {
                    lit(&mut toks, &n.to_string());
                }
                i += 2;
                continue;
            }
            // `_x`: a space as wide as x; `*x`: x repeated to fill the cell (one is plenty here).
            '_' => {
                lit(&mut toks, " ");
                i += 2;
                continue;
            }
            '*' => {
                i += 2;
                continue;
            }
            '[' => {
                let end = c[i..].iter().position(|&x| x == ']').map_or(c.len(), |p| i + p);
                let inner: String = c[i + 1..end.min(c.len())].iter().collect();
                if let Some(cc) = color_name(&inner) {
                    color = Some(cc);
                } else if let Some(cur) = inner.strip_prefix('$') {
                    // [$€-409]: the currency symbol before the dash.
                    lit(&mut toks, cur.split('-').next().unwrap_or(""));
                } else if matches!(inner.to_ascii_lowercase().as_str(), "h" | "hh" | "m" | "mm" | "s" | "ss") {
                    toks.push(Tok::Elapsed(inner.chars().next().unwrap().to_ascii_lowercase()));
                } else if let Some(op) = ["<=", ">=", "<>", "<", ">", "="].iter().find(|op| inner.starts_with(**op)) {
                    if let Ok(v) = inner[op.len()..].trim().parse::<f64>() {
                        cond = Some((op.to_string(), v));
                    }
                }
                i = end + 1;
                continue;
            }
            '0' | '#' | '?' => toks.push(Tok::Digit(ch)),
            '.' => toks.push(Tok::Point),
            ',' => toks.push(Tok::Comma),
            '%' => toks.push(Tok::Percent),
            '/' => toks.push(Tok::Slash),
            '@' => toks.push(Tok::Text),
            'E' | 'e' if matches!(c.get(i + 1), Some('+') | Some('-')) => {
                toks.push(Tok::Exp(c[i + 1] == '+'));
                i += 2;
                continue;
            }
            _ if lower == 'a' && c[i..].iter().collect::<String>().to_ascii_lowercase().starts_with("am/pm") => {
                toks.push(Tok::AmPm(true));
                i += 5;
                continue;
            }
            _ if lower == 'a' && c[i..].iter().collect::<String>().to_ascii_lowercase().starts_with("a/p") => {
                toks.push(Tok::AmPm(false));
                i += 3;
                continue;
            }
            _ if matches!(lower, 'y' | 'm' | 'd' | 'h' | 's') => {
                let mut j = i;
                while j < c.len() && c[j].to_ascii_lowercase() == lower {
                    j += 1;
                }
                toks.push(Tok::Date(std::iter::repeat_n(lower, j - i).collect()));
                i = j;
                continue;
            }
            _ => lit(&mut toks, &ch.to_string()),
        }
        i += 1;
    }
    Section { toks, color, cond }
}

fn is_date(s: &Section) -> bool {
    s.toks.iter().any(|t| matches!(t, Tok::Date(_) | Tok::AmPm(_) | Tok::Elapsed(_)))
}

// --- Formatting -----------------------------------------------------------------------------------------------

/// Excel's General: up to 11 significant characters, scientific past that.
pub fn general(v: f64) -> String {
    if v == 0.0 {
        return "0".into();
    }
    if !v.is_finite() {
        return "#NUM!".into();
    }
    let a = v.abs();
    if (1e-9..1e11).contains(&a) {
        // As many decimals as fit in 11 characters (sign aside), trailing zeros dropped.
        let int_digits = if a >= 1.0 { (a.log10().floor() as i32 + 1).max(1) } else { 1 };
        let decimals = (10 - int_digits).clamp(0, 10) as usize;
        let s = format!("{:.*}", decimals, v);
        let s = if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s };
        if s != "0" && s != "-0" {
            return s;
        }
    }
    let s = format!("{:.5E}", v);
    // Rust writes 1.23450E10: Excel writes 1.2345E+10.
    let (m, e) = s.split_once('E').unwrap_or((&s, "0"));
    let m = if m.contains('.') { m.trim_end_matches('0').trim_end_matches('.') } else { m };
    let e: i32 = e.parse().unwrap_or(0);
    format!("{m}E{}{:02}", if e < 0 { '-' } else { '+' }, e.abs())
}

/// Rounded to `decimals` places as Excel does: halves away from zero, on the value as its 15 significant digits
/// say (so 2.675, stored as 2.67499..., still rounds to 2.68).
fn round_away(v: f64, decimals: usize) -> f64 {
    let v: f64 = format!("{v:.14e}").parse().unwrap_or(v);
    let k = 10f64.powi(decimals as i32);
    (v * k).round() / k
}

/// General with at most `decimals` places (trailing zeros dropped): Excel's General gives up decimals to fit a
/// narrow column before it gives up on the number.
pub fn general_places(v: f64, decimals: usize) -> String {
    let s = format!("{:.*}", decimals, round_away(v, decimals));
    let s = if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s };
    if s == "-0" { "0".into() } else { s }
}

fn group(int: &str) -> String {
    let mut out = String::new();
    for (i, ch) in int.chars().enumerate() {
        if i > 0 && (int.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn format_number(v: f64, s: &Section) -> String {
    let toks = &s.toks;
    // Each % multiplies by a hundred.
    let percents = toks.iter().filter(|t| **t == Tok::Percent).count() as i32;
    let v = v * 100f64.powi(percents);
    let point = toks.iter().position(|t| *t == Tok::Point);
    let exp = toks.iter().position(|t| matches!(t, Tok::Exp(_)));
    let digit_end = exp.unwrap_or(toks.len());
    let decimals = match point {
        Some(p) => toks[p + 1..digit_end].iter().filter(|t| matches!(t, Tok::Digit(_))).count(),
        None => 0,
    };
    let int_part_end = point.unwrap_or(digit_end);
    let first_digit = toks.iter().position(|t| matches!(t, Tok::Digit(_)));
    let last_digit = toks[..digit_end].iter().rposition(|t| matches!(t, Tok::Digit(_)));
    let thousands = toks[..int_part_end].iter().enumerate().any(|(i, t)| *t == Tok::Comma && first_digit.is_some_and(|f| i > f) && i < int_part_end);
    // Trailing commas after the last digit scale by a thousand each.
    let scale = last_digit.map_or(0, |l| toks[l + 1..].iter().take_while(|t| **t == Tok::Comma).count()) as i32;
    let v = v / 1000f64.powi(scale);
    let min_int = toks[..int_part_end].iter().filter(|t| **t == Tok::Digit('0')).count();

    let body = if let Some(e) = exp {
        let mant_digits = decimals;
        let exp_digits = toks[e + 1..].iter().filter(|t| matches!(t, Tok::Digit(_))).count().max(1);
        let always = matches!(toks[e], Tok::Exp(true));
        let int_slots = toks[..int_part_end].iter().filter(|t| matches!(t, Tok::Digit(_))).count().max(1);
        let a = v.abs();
        let mut ex = if a == 0.0 { 0 } else { a.log10().floor() as i32 };
        // "##0.0E+0": the exponent a multiple of the integer slots (engineering).
        if int_slots > 1 {
            ex = ex.div_euclid(int_slots as i32) * int_slots as i32;
        }
        let mant = if a == 0.0 { 0.0 } else { a / 10f64.powi(ex) };
        let m = format!("{:.*}", mant_digits, mant);
        let sign = if ex < 0 { "-" } else if always { "+" } else { "" };
        format!("{m}E{sign}{:0width$}", ex.abs(), width = exp_digits)
    } else {
        let rounded = format!("{:.*}", decimals, round_away(v.abs(), decimals));
        let (int, frac) = rounded.split_once('.').map_or((rounded.as_str(), ""), |(a, b)| (a, b));
        let mut int = if int == "0" && min_int == 0 { String::new() } else { int.to_string() };
        while int.len() < min_int {
            int.insert(0, '0');
        }
        // '?' holds a digit's place with a space.
        let spaced = min_int + toks[..int_part_end].iter().filter(|t| **t == Tok::Digit('?')).count();
        while int.chars().count() < spaced {
            int.insert(0, ' ');
        }
        let int = if thousands { group(&int) } else { int };
        // Optional decimals ('#') drop trailing zeros.
        let required = point.map_or(0, |p| toks[p + 1..digit_end].iter().filter(|t| **t == Tok::Digit('0')).count());
        let mut frac = frac.to_string();
        while frac.len() > required && frac.ends_with('0') {
            frac.pop();
        }
        if point.is_some() && (!frac.is_empty() || required > 0 || toks[point.unwrap() + 1..digit_end].iter().any(|t| matches!(t, Tok::Digit(_)))) {
            if frac.is_empty() && required == 0 {
                format!("{int}.")
            } else {
                format!("{int}.{frac}")
            }
        } else {
            int
        }
    };
    // The literals round the number keep their places: before the first digit, after the last.
    let mut out = String::new();
    let mut placed = false;
    for (i, t) in toks.iter().enumerate() {
        match t {
            Tok::Lit(l) => out.push_str(l),
            Tok::Percent => out.push('%'),
            Tok::Text => {}
            Tok::Digit(_) | Tok::Point | Tok::Comma | Tok::Exp(_) | Tok::Slash => {
                if !placed && first_digit.is_some_and(|f| i >= f) {
                    out.push_str(&body);
                    placed = true;
                }
            }
            _ => {}
        }
    }
    if !placed {
        out.push_str(&body);
    }
    out
}

fn format_date(v: f64, s: &Section, date1904: bool) -> Option<String> {
    let (y, mo, d, h, mi, sec, frac) = serial_to_date(v, date1904)?;
    let ampm = s.toks.iter().any(|t| matches!(t, Tok::AmPm(_)));
    let mut out = String::new();
    let toks = &s.toks;
    let mut i = 0;
    while i < toks.len() {
        let t = &toks[i];
        i += 1;
        match t {
            Tok::Lit(l) => out.push_str(l),
            Tok::Elapsed(c) => {
                let total = v * 86400.0;
                let n = match c {
                    'h' => (total / 3600.0).floor() as i64,
                    'm' => (total / 60.0).floor() as i64,
                    _ => total.floor() as i64,
                };
                out.push_str(&n.to_string());
            }
            Tok::Date(p) => {
                let n = p.len();
                match p.as_bytes()[0] {
                    b'y' => out.push_str(&if n <= 2 { format!("{:02}", y.rem_euclid(100)) } else { y.to_string() }),
                    b'd' => match n {
                        1 => out.push_str(&d.to_string()),
                        2 => out.push_str(&format!("{d:02}")),
                        3 => out.push_str(&DAYS[weekday(y, mo, d)][..3]),
                        _ => out.push_str(DAYS[weekday(y, mo, d)]),
                    },
                    b'h' => {
                        let hh = if ampm { (h + 11) % 12 + 1 } else { h };
                        out.push_str(&if n >= 2 { format!("{hh:02}") } else { hh.to_string() });
                    }
                    b's' => {
                        out.push_str(&if n >= 2 { format!("{sec:02}") } else { sec.to_string() });
                        // "ss.0": tenths (the next tokens are a point and zeros).
                        if toks.get(i) == Some(&Tok::Point) {
                            let places = toks[i + 1..].iter().take_while(|t| **t == Tok::Digit('0')).count();
                            if places > 0 {
                                let f = format!("{:.*}", places, frac);
                                out.push_str(&f[1..]);
                                i += 1 + places;
                            }
                        }
                    }
                    b'm' => {
                        // Minutes after an hour or before a second; otherwise the month.
                        let prev_h = toks[..i - 1].iter().rev().find(|t| matches!(t, Tok::Date(_) | Tok::Elapsed(_))).is_some_and(|t| matches!(t, Tok::Date(p) if p.starts_with('h')) || matches!(t, Tok::Elapsed('h')));
                        let next_s = toks[i..].iter().find(|t| matches!(t, Tok::Date(_))).is_some_and(|t| matches!(t, Tok::Date(p) if p.starts_with('s')));
                        if (prev_h || next_s) && n <= 2 {
                            out.push_str(&if n == 2 { format!("{mi:02}") } else { mi.to_string() });
                        } else {
                            match n {
                                1 => out.push_str(&mo.to_string()),
                                2 => out.push_str(&format!("{mo:02}")),
                                3 => out.push_str(&MONTHS[mo as usize - 1][..3]),
                                5 => out.push_str(&MONTHS[mo as usize - 1][..1]),
                                _ => out.push_str(MONTHS[mo as usize - 1]),
                            }
                        }
                    }
                    _ => {}
                }
            }
            Tok::AmPm(full) => out.push_str(match (h < 12, full) {
                (true, true) => "AM",
                (false, true) => "PM",
                (true, false) => "A",
                (false, false) => "P",
            }),
            Tok::Digit(c) => out.push(*c),
            Tok::Point => out.push('.'),
            Tok::Comma => out.push(','),
            Tok::Slash => out.push('/'),
            Tok::Percent => out.push('%'),
            _ => {}
        }
    }
    Some(out)
}

fn weekday(y: i64, m: u32, d: u32) -> usize {
    (days_from_civil(y, m, d) + 4).rem_euclid(7) as usize
}

/// A number in format `code` (`short_date`: the code to use for the locale's short date, id 14's).
pub fn format(v: f64, code: &str, date1904: bool) -> Shown {
    let plain = |text: String| Shown { text, color: None };
    if code.is_empty() || code.eq_ignore_ascii_case("general") {
        return plain(general(v));
    }
    let raw = split_sections(code);
    let secs: Vec<Section> = raw.iter().map(|s| tokenize(s)).collect();
    // Which section: by conditions if any are given, else positive / negative / zero.
    let (sec, negate) = if secs.iter().any(|s| s.cond.is_some()) {
        let hit = secs.iter().position(|s| match &s.cond {
            Some((op, c)) => match op.as_str() {
                "<" => v < *c,
                "<=" => v <= *c,
                ">" => v > *c,
                ">=" => v >= *c,
                "=" => v == *c,
                "<>" => v != *c,
                _ => false,
            },
            None => true,
        });
        (hit.unwrap_or(0), false)
    } else if v < 0.0 && secs.len() >= 2 && !secs[1].toks.is_empty() {
        (1, true)
    } else if v == 0.0 && secs.len() >= 3 {
        (2, false)
    } else {
        (0, false)
    };
    let s = &secs[sec.min(secs.len() - 1)];
    if s.toks.iter().any(|t| *t == Tok::Text) && !s.toks.iter().any(|t| matches!(t, Tok::Digit(_))) {
        return plain(general(v));
    }
    let text = if is_date(s) {
        match format_date(v, s, date1904) {
            Some(t) => t,
            None => "#".repeat(8),
        }
    } else if !s.toks.iter().any(|t| matches!(t, Tok::Digit(_))) {
        // Only literals ("-" for a zero, say).
        s.toks.iter().filter_map(|t| if let Tok::Lit(l) = t { Some(l.as_str()) } else { None }).collect()
    } else {
        let n = if negate { v.abs() } else { v };
        let body = format_number(n, s);
        if v < 0.0 && !negate && !s.toks.iter().any(|t| matches!(t, Tok::Exp(_))) {
            // One section for both: the minus goes in front.
            if body.trim_start().chars().all(|c| !c.is_ascii_digit() || c == '0') && body.chars().filter(|c| c.is_ascii_digit()).all(|c| c == '0') {
                body
            } else {
                format!("-{body}")
            }
        } else if v < 0.0 && s.toks.iter().any(|t| matches!(t, Tok::Exp(_))) {
            format!("-{body}")
        } else {
            body
        }
    };
    Shown { text, color: s.color }
}

/// Text in a format's text section (`@`), e.g. `_(@_)` pads it; without a text section it shows as it is.
pub fn format_text(t: &str, code: &str) -> String {
    let raw = split_sections(code);
    let Some(s) = raw.get(3).map(|s| tokenize(s)).filter(|s| s.toks.contains(&Tok::Text)).or_else(|| (raw.len() == 1).then(|| tokenize(&raw[0])).filter(|s| s.toks.contains(&Tok::Text))) else {
        return t.to_string();
    };
    s.toks
        .iter()
        .map(|tok| match tok {
            Tok::Text => t.to_string(),
            Tok::Lit(l) => l.clone(),
            _ => String::new(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(v: f64, code: &str) -> String {
        format(v, code, false).text
    }

    #[test]
    fn general_numbers() {
        assert_eq!(general(1.0), "1");
        assert_eq!(general(1234.5), "1234.5");
        assert_eq!(general(0.1 + 0.2), "0.3");
        assert_eq!(general(-12.25), "-12.25");
        assert_eq!(general(123456789012.0), "1.23457E+11");
        assert_eq!(general(0.000000000012), "1.2E-11");
        assert_eq!(general(2.0 / 3.0), "0.666666667");
    }

    #[test]
    fn number_formats() {
        assert_eq!(f(1234.5, "0.00"), "1234.50");
        assert_eq!(f(1234.5, "#,##0"), "1,235");
        assert_eq!(f(1234567.891, "#,##0.00"), "1,234,567.89");
        assert_eq!(f(2.675, "0.00"), "2.68");
        assert_eq!(f(-1234.5, "#,##0.00"), "-1,234.50");
        assert_eq!(f(0.256, "0%"), "26%");
        assert_eq!(f(0.256, "0.0%"), "25.6%");
        assert_eq!(f(12345.0, "0.00E+00"), "1.23E+04");
        assert_eq!(f(5.0, "000"), "005");
        assert_eq!(f(0.5, "#.##"), ".5");
        assert_eq!(f(3.0, "0.##"), "3.");
        assert_eq!(f(1200.0, "\"$\"#,##0"), "$1,200");
        assert_eq!(f(-1200.0, "\"$\"#,##0_);(\"$\"#,##0)"), "($1,200)");
        assert_eq!(f(1200.0, "[$€-407]#,##0.00"), "€1,200.00");
        assert_eq!(f(1500000.0, "#,##0,,\"M\""), "2M");
        assert_eq!(f(0.0, "_(* #,##0.00_);_(* \\(#,##0.00\\);_(* \"-\"??_);_(@_)"), " -   ");
        assert_eq!(f(1234.5, "_(* #,##0.00_);_(* \\(#,##0.00\\);_(* \"-\"??_);_(@_)"), " 1,234.50 ");
        assert_eq!(format(-5.0, "0;[Red]-0", false), Shown { text: "-5".into(), color: Some(0xFF0000) });
    }

    #[test]
    fn dates_and_times() {
        // 45000 = 15 March 2023.
        assert_eq!(f(45000.0, "d/mm/yyyy"), "15/03/2023");
        assert_eq!(f(45000.0, "yyyy-mm-dd"), "2023-03-15");
        assert_eq!(f(45000.0, "d-mmm-yy"), "15-Mar-23");
        assert_eq!(f(45000.0, "dddd, mmmm d"), "Wednesday, March 15");
        assert_eq!(f(45000.75, "h:mm AM/PM"), "6:00 PM");
        assert_eq!(f(45000.5 + 65.0 / 86400.0, "hh:mm:ss"), "12:01:05");
        assert_eq!(f(1.5, "[h]:mm:ss"), "36:00:00");
        assert_eq!(f(60.0, "d/mm/yyyy"), "29/02/1900");
        assert_eq!(f(61.0, "d/mm/yyyy"), "1/03/1900");
        assert_eq!(f(1.0, "d/mm/yyyy"), "1/01/1900");
        assert_eq!(format(0.0, "d/mm/yyyy", true).text, "1/01/1904");
        assert_eq!(f(45000.0 + 0.25, "mm:ss"), "00:00");
    }

    #[test]
    fn general_gives_up_decimals() {
        assert_eq!(general_places(4202.1105, 3), "4202.111");
        assert_eq!(general_places(4202.1105, 0), "4202");
        assert_eq!(general_places(-0.004, 2), "0");
        assert_eq!(general_places(2.5, 4), "2.5");
    }

    #[test]
    fn text_sections() {
        assert_eq!(format_text("abc", "_(* #,##0_);_(* \\(#,##0\\);_(* \"-\"_);_(@_)"), " abc ");
        assert_eq!(format_text("abc", "@"), "abc");
        assert_eq!(format_text("abc", "0.00"), "abc");
    }
}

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

/// A date as a serial day (`serial_to_date` backwards).
pub fn date_serial(y: i64, m: u32, d: u32, date1904: bool) -> Option<f64> {
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || !(1900..=9999).contains(&y) {
        return None;
    }
    let days = days_from_civil(y, m, d);
    Some(if date1904 {
        days - days_from_civil(1904, 1, 1)
    } else {
        let n = days - days_from_civil(1900, 1, 1) + 1;
        if n >= 60 { n + 1 } else { n }
    } as f64)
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
    /// `[h]`, `[mm]`: all the hours, minutes or seconds, and how many digits at least.
    Elapsed(char, usize),
    Text,
    /// The word General: the number as General shows it.
    General,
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
                    toks.push(Tok::Elapsed(inner.chars().next().unwrap().to_ascii_lowercase(), inner.len()));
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
            _ if lower == 'g' && c[i..].iter().take(7).collect::<String>().eq_ignore_ascii_case("general") => {
                toks.push(Tok::General);
                i += 7;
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
    s.toks.iter().any(|t| matches!(t, Tok::Date(_) | Tok::AmPm(_) | Tok::Elapsed(..)))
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
    let k = 10f64.powi(decimals.min(300) as i32);
    // (Too big to have that many decimals.)
    if !(v * k).is_finite() || (v * k).abs() >= 1e15 { v } else { (v * k).round() / k }
}

/// General with at most `decimals` places (trailing zeros dropped): Excel's General gives up decimals to fit a
/// narrow column before it gives up on the number.
pub fn general_places(v: f64, decimals: usize) -> String {
    let s = format!("{:.*}", decimals, round_away(v, decimals));
    let s = if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s };
    if s == "-0" { "0".into() } else { s }
}

/// A fraction's parts in a section ("# ?/?", "0 ??/100"): where its numerator starts, the slash, where its
/// denominator ends, and a denominator written out.
struct Fraction {
    num: usize,
    slash: usize,
    end: usize,
    /// How many of the denominator's last token's characters belong to it, when that's a literal ("8 in": 1).
    lit: usize,
    fixed: Option<u64>,
    width: usize,
}

fn fraction_of(toks: &[Tok]) -> Option<Fraction> {
    let digit = |t: &Tok| matches!(t, Tok::Digit(_));
    let slash = toks.iter().position(|t| *t == Tok::Slash)?;
    let num = slash - toks[..slash].iter().rev().take_while(|t| digit(t)).count();
    if num == slash {
        return None;
    }
    let (mut end, mut lit, mut written, mut fixed) = (slash + 1, 0, String::new(), false);
    while let Some(t) = toks.get(end) {
        match t {
            Tok::Digit(_) => written.push('0'),
            Tok::Lit(l) => {
                let n = l.bytes().take_while(u8::is_ascii_digit).count();
                if n == 0 {
                    break;
                }
                written.push_str(&l[..n]);
                fixed = true;
                if n < l.len() {
                    lit = n;
                    end += 1;
                    break;
                }
            }
            _ => break,
        }
        end += 1;
    }
    if written.is_empty() {
        return None;
    }
    let fixed = if fixed { Some(written.parse::<u64>().ok().filter(|&d| d > 0)?) } else { None };
    Some(Fraction { num, slash, end, lit, fixed, width: written.len() })
}

/// `x` (0 to 1, or more without a whole part) as a fraction whose denominator is at most `max`: the last of its
/// continued fraction's that fits, as Excel picks it (pi with two digits is 3 1/7).
fn nearest_fraction(x: f64, max: u64) -> (u64, u64) {
    let (mut p, mut q) = ((1u64, x.floor() as u64), (0u64, 1u64));
    let mut rest = x - x.floor();
    while rest > 1e-9 {
        let r = 1.0 / rest;
        let a = r.floor();
        let next = a * q.1 as f64 + q.0 as f64;
        if next > max as f64 {
            break;
        }
        p = (p.1, a as u64 * p.1 + p.0);
        q = (q.1, next as u64);
        rest = r - a;
        if (x - p.1 as f64 / q.1 as f64).abs() < 1e-12 {
            break;
        }
    }
    (p.1, q.1)
}

/// The whole digits `int` put into the integer placeholders at `slots`, last digit in the last one; the first takes
/// whatever is left. A placeholder without a digit is a zero (`0`), a space (`?`) or nothing (`#`).
fn fill_int(out: &mut [String], toks: &[Tok], slots: &[usize], int: &str, thousands: bool) {
    let mut digits = int.chars().rev();
    let mut n = 0;
    for (k, &at) in slots.iter().enumerate().rev() {
        let pad = match toks[at] {
            Tok::Digit('0') => Some('0'),
            Tok::Digit('?') => Some(' '),
            _ => None,
        };
        let mut put = Vec::new();
        loop {
            let next = digits.next();
            let Some(c) = next.or(if put.is_empty() { pad } else { None }) else { break };
            if thousands && n > 0 && n % 3 == 0 {
                put.push(if c == ' ' { ' ' } else { ',' });
            }
            put.push(c);
            n += 1;
            if k > 0 {
                break;
            }
        }
        out[at] = put.iter().rev().collect();
    }
}

/// The size of `v` (its sign is the caller's) in a section with digit placeholders. Every placeholder gets its own
/// digits, so what's written between them stays between them ("000-00-0000").
fn format_number(v: f64, s: &Section) -> String {
    let toks = &s.toks;
    if !v.is_finite() {
        return "#NUM!".into();
    }
    let is_digit = |t: &Tok| matches!(t, Tok::Digit(_));
    let mut out: Vec<String> = toks
        .iter()
        .map(|t| match t {
            Tok::Lit(l) => l.clone(),
            Tok::Percent => "%".into(),
            Tok::Point => ".".into(),
            Tok::Slash => "/".into(),
            _ => String::new(),
        })
        .collect();
    // Each % multiplies by a hundred.
    let percents = toks.iter().filter(|t| **t == Tok::Percent).count() as i32;
    let v = v.abs() * 100f64.powi(percents);
    if let Some(fr) = fraction_of(toks) {
        let slots: Vec<usize> = (0..fr.num).filter(|&i| is_digit(&toks[i])).collect();
        let mixed = !slots.is_empty();
        let (whole, part) = if mixed { (v.floor(), v - v.floor()) } else { (0.0, v) };
        let (mut num, den) = match fr.fixed {
            Some(d) => ((part * d as f64).round() as u64, d),
            None => nearest_fraction(part, 10u64.pow(fr.width.min(9) as u32) - 1),
        };
        let mut whole = whole;
        if mixed && num >= den {
            whole += 1.0;
            num = 0;
        }
        let zeros = |a: usize, b: usize| toks[a..b].contains(&Tok::Digit('0'));
        let int = if whole == 0.0 && !(num == 0 && mixed) { String::new() } else { format!("{whole:.0}") };
        fill_int(&mut out, toks, &slots, &int, false);
        let tail = match &toks[fr.end - 1] {
            Tok::Lit(l) if fr.lit > 0 => l[fr.lit..].to_string(),
            _ => String::new(),
        };
        let wide = fr.slash - fr.num;
        for o in &mut out[fr.num..fr.end] {
            o.clear();
        }
        out[fr.num] = if num == 0 && mixed && !zeros(fr.num, fr.slash) {
            // A whole number leaves the fraction's room empty.
            " ".repeat(wide + 1 + fr.width)
        } else {
            let n = num.to_string();
            let n = if zeros(fr.num, fr.slash) { format!("{n:0>wide$}") } else if toks[fr.num..fr.slash].contains(&Tok::Digit('?')) { format!("{n:>wide$}") } else { n };
            let d = den.to_string();
            let w = fr.width;
            let d = if fr.fixed.is_some() { d } else if zeros(fr.slash, fr.end) { format!("{d:0>w$}") } else if toks[fr.slash..fr.end].contains(&Tok::Digit('?')) { format!("{d:<w$}") } else { d };
            format!("{n}/{d}")
        };
        out[fr.end - 1].push_str(&tail);
        return out.concat();
    }

    let exp = toks.iter().position(|t| matches!(t, Tok::Exp(_)));
    let digit_end = exp.unwrap_or(toks.len());
    let point = toks[..digit_end].iter().position(|t| *t == Tok::Point);
    let int_end = point.unwrap_or(digit_end);
    let ints: Vec<usize> = (0..int_end).filter(|&i| is_digit(&toks[i])).collect();
    let fracs: Vec<usize> = (int_end..digit_end).filter(|&i| is_digit(&toks[i])).collect();
    let decimals = fracs.len();
    let between = |c: usize| ints.first().is_some_and(|&f| f < c) && ints.last().is_some_and(|&l| l > c);
    let thousands = (0..int_end).any(|i| toks[i] == Tok::Comma && between(i));
    // Commas straight after the last digit, or straight before the point, scale by a thousand each.
    let after = |at: Option<&usize>| at.map_or(0, |&l| toks[l + 1..].iter().take_while(|t| **t == Tok::Comma).count());
    let scale = after(ints.last()) + after(fracs.last());
    let v = v / 1000f64.powi(scale as i32);

    let mut mant = v;
    if let Some(e) = exp {
        // "##0.0E+0": the exponent is a multiple of the integer placeholders (engineering).
        let step = ints.len().max(1) as i32;
        let mut ex = if v == 0.0 { 0 } else { (v.log10().floor() as i32).div_euclid(step) * step };
        let scaled = |ex: i32| if ex < -300 { v * 1e300 / 10f64.powi(ex + 300) } else { v / 10f64.powi(ex) };
        mant = round_away(scaled(ex), decimals);
        // 9.999 rounds to 10.00: that's 1.00 and one more on the exponent.
        if mant >= 10f64.powi(step) {
            ex += step;
            mant = round_away(scaled(ex), decimals);
        }
        out[e] = match (ex < 0, &toks[e]) {
            (true, _) => "E-".into(),
            (false, Tok::Exp(true)) => "E+".into(),
            _ => "E".into(),
        };
        let slots: Vec<usize> = (e + 1..toks.len()).filter(|&i| is_digit(&toks[i])).collect();
        let digits = ex.abs().to_string();
        if slots.is_empty() {
            out[e].push_str(&digits);
        } else {
            fill_int(&mut out, toks, &slots, &digits, false);
        }
    }
    let rounded = format!("{:.*}", decimals, round_away(mant, decimals));
    let (int, frac) = rounded.split_once('.').unwrap_or((&rounded, ""));
    let int = if int == "0" { "" } else { int };
    match (ints.is_empty(), point) {
        // ".00": there's no placeholder for the whole part, which shows all the same.
        (true, Some(p)) => out[p] = format!("{int}."),
        _ => fill_int(&mut out, toks, &ints, int, thousands),
    }
    // Decimals past the last that's a figure or a `0` are a space (`?`) or nothing (`#`).
    let frac: Vec<char> = frac.chars().collect();
    let last = (0..decimals).rev().find(|&i| frac[i] != '0' || toks[fracs[i]] == Tok::Digit('0'));
    for (i, &at) in fracs.iter().enumerate() {
        out[at] = if last.is_some_and(|l| i <= l) {
            frac[i].to_string()
        } else if toks[at] == Tok::Digit('?') {
            " ".into()
        } else {
            String::new()
        };
    }
    out.concat()
}

fn format_date(v: f64, s: &Section, date1904: bool) -> Option<String> {
    let toks = &s.toks;
    let places_after = |i: usize| if toks.get(i) == Some(&Tok::Point) { toks[i + 1..].iter().take_while(|t| **t == Tok::Digit('0')).count() } else { 0 };
    let seconds = |t: &Tok| matches!(t, Tok::Elapsed('s', _)) || matches!(t, Tok::Date(p) if p.starts_with('s'));
    // Everything shown comes from one instant, rounded to the smallest part of a second the code shows: 8 hours stored a
    // hair short is 8:00, not 7:00.
    let timed = toks.iter().any(|t| matches!(t, Tok::Elapsed(..) | Tok::AmPm(_)) || seconds(t) || matches!(t, Tok::Date(p) if p.starts_with('h')));
    let v = if timed {
        let places = (0..toks.len()).filter(|&i| seconds(&toks[i])).map(|i| places_after(i + 1)).max().unwrap_or(0).min(3);
        let k = 86400.0 * 10f64.powi(places as i32);
        (v * k).round() / k
    } else {
        v
    };
    let (y, mo, d, h, mi, sec, frac) = serial_to_date(v, date1904)?;
    let ampm = toks.iter().any(|t| matches!(t, Tok::AmPm(_)));
    // The whole seconds since the start (a thousandth's slack for the division above).
    let total = (v * 86400.0 + 0.0005).floor() as i64;
    let mut out = String::new();
    let mut i = 0;
    let fraction = |out: &mut String, i: &mut usize| {
        // "ss.0": tenths (the next tokens are a point and zeros).
        let places = places_after(*i);
        if places > 0 {
            let f = format!("{:.*}", places, frac.min(1.0 - 10f64.powi(-(places as i32))));
            out.push_str(&f[1..]);
            *i += 1 + places;
        }
    };
    while i < toks.len() {
        let t = &toks[i];
        i += 1;
        match t {
            Tok::Lit(l) => out.push_str(l),
            Tok::Elapsed(c, width) => {
                let n = match c {
                    'h' => total / 3600,
                    'm' => total / 60,
                    _ => total,
                };
                out.push_str(&format!("{n:0width$}"));
                if *c == 's' {
                    fraction(&mut out, &mut i);
                }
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
                        fraction(&mut out, &mut i);
                    }
                    b'm' => {
                        // Minutes after an hour or before a second; otherwise the month.
                        let prev_h = toks[..i - 1].iter().rev().find(|t| matches!(t, Tok::Date(_) | Tok::Elapsed(..))).is_some_and(|t| matches!(t, Tok::Date(p) if p.starts_with('h')) || matches!(t, Tok::Elapsed('h', _)));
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
    if s.toks.iter().any(|t| matches!(t, Tok::Text | Tok::General)) && !is_date(s) && !s.toks.iter().any(|t| matches!(t, Tok::Digit(_))) {
        // "General kg": the number as General shows it, with what's written round it.
        let body: String = s
            .toks
            .iter()
            .map(|t| match t {
                Tok::Text | Tok::General => general(v.abs()),
                Tok::Lit(l) => l.clone(),
                Tok::Percent => "%".into(),
                Tok::Point => ".".into(),
                Tok::Comma => ",".into(),
                Tok::Slash => "/".into(),
                _ => String::new(),
            })
            .collect();
        return Shown { text: if v < 0.0 && !negate { format!("-{body}") } else { body }, color: s.color };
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

    /// Odd codes show something and never panic.
    #[test]
    fn any_code_is_safe() {
        let parts = ["0", "#", "?", ".", ",", "%", "E+", "E-", "/", "@", "General", "\"a", "\\", "_", "*", "[h]", "[Red", "[$-", ";", "m", "s", "AM/PM", "d", " ", "é"];
        for a in parts {
            for b in parts {
                for c in parts {
                    for d in ["", "0", ".", "/", "E+"] {
                        for v in [0.0, 1.5, -12345.678, 1e300, 1e-300, f64::NAN, f64::INFINITY] {
                            let _ = format(v, &format!("{a}{b}{c}{d}"), false);
                        }
                    }
                }
            }
        }
        assert_eq!(f(12345.0, "0E+0.0"), "1E+0.4");
    }

    #[test]
    fn fractions() {
        assert_eq!(f(0.5, "# ?/?"), " 1/2");
        assert_eq!(f(1.25, "# ?/?"), "1 1/4");
        assert_eq!(f(3.0, "# ?/?"), "3    ");
        assert_eq!(f(0.0, "# ?/?"), "0    ");
        assert_eq!(f(-1.25, "# ?/?"), "-1 1/4");
        assert_eq!(f(0.99, "# ?/?"), "1    ");
        assert_eq!(f(3.14159, "# ??/??"), "3  1/7 ");
        assert_eq!(f(0.3, "# ??/??"), "  3/10");
        assert_eq!(f(3.14159, "# ???/???"), "3  16/113");
        assert_eq!(f(1.25, "?/?"), "5/4");
        assert_eq!(f(2.375, "# ?/8"), "2 3/8");
        assert_eq!(f(0.3, "# ??/100"), " 30/100");
        assert_eq!(f(5.5, "0 0/0\" in\""), "5 1/2 in");
    }

    #[test]
    fn literals_between_digits_keep_their_places() {
        assert_eq!(f(123456789.0, "000-00-0000"), "123-45-6789");
        assert_eq!(f(5551234567.0, "(000) 000-0000"), "(555) 123-4567");
        assert_eq!(f(5551234567.0, "[<=9999999]###-####;(###) ###-####"), "(555) 123-4567");
        assert_eq!(f(5551234.0, "[<=9999999]###-####;(###) ###-####"), "555-1234");
        assert_eq!(f(1234567.0, "00-00"), "12345-67");
        assert_eq!(f(7.0, "000-00"), "000-07");
        assert_eq!(f(12.345, "0.0\"-\"00"), "12.3-45");
        assert_eq!(f(1234.0, "#,##0\" x\""), "1,234 x");
        assert_eq!(f(1234567.0, "00\"a\"#,##0"), "1,23a4,567");
    }

    #[test]
    fn general_among_other_parts() {
        assert_eq!(f(12.5, "General\" kg\""), "12.5 kg");
        assert_eq!(f(-12.5, "General\" kg\""), "-12.5 kg");
        assert_eq!(f(-3.0, "General;[Red]-General"), "-3");
        assert_eq!(f(3.0, "\"~\"general"), "~3");
    }

    #[test]
    fn exponents_carry() {
        assert_eq!(f(9.999, "0.00E+00"), "1.00E+01");
        assert_eq!(f(999.96, "##0.0E+0"), "1.0E+3");
        assert_eq!(f(-0.00012345, "0.00E+00"), "-1.23E-04");
        assert_eq!(f(1000.0, "0.00E+00"), "1.00E+03");
    }

    /// Every part of a time comes from the same rounded instant.
    #[test]
    fn elapsed_times() {
        assert_eq!(f(0.333333333333333, "[h]:mm"), "8:00");
        assert_eq!(f(0.333333333333333, "[h]:mm:ss"), "8:00:00");
        assert_eq!(f(0.25, "[hh]:mm"), "06:00");
        assert_eq!(f(1.0 / 24.0 / 60.0 * 5.0, "[mm]:ss"), "05:00");
        assert_eq!(f(0.333333333333333, "[mm]"), "480");
        assert_eq!(f(2.0, "[h]"), "48");
        assert_eq!(f(0.5 + 59.6 / 86400.0, "h:mm:ss"), "12:01:00");
        assert_eq!(f(0.5 + 59.6 / 86400.0, "mm:ss.0"), "00:59.6");
        assert_eq!(f(45000.9999999, "d/mm/yyyy h:mm:ss"), "16/03/2023 0:00:00");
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

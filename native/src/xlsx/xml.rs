//! A small pull tokenizer for the big parts of a workbook (worksheets, shared strings), which can be hundreds of
//! megabytes of XML: no tree, one pass, borrowing from the text. Namespace prefixes are dropped from names (some
//! writers use `x:row`). Good enough for SpreadsheetML; not a general XML parser (no DTDs).

use std::borrow::Cow;

#[derive(Debug, PartialEq)]
pub enum Ev<'a> {
    /// A start tag: its local name, its attributes' text, and whether it closes itself (`<c/>`).
    Start { name: &'a str, attrs: &'a str, empty: bool },
    End(&'a str),
    Text(Cow<'a, str>),
}

pub struct Pull<'a> {
    s: &'a str,
    i: usize,
}

impl<'a> Pull<'a> {
    pub fn new(s: &'a str) -> Self {
        Pull { s, i: 0 }
    }
}

fn local(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

impl<'a> Iterator for Pull<'a> {
    type Item = Ev<'a>;

    fn next(&mut self) -> Option<Ev<'a>> {
        loop {
            let rest = &self.s[self.i..];
            if rest.is_empty() {
                return None;
            }
            if !rest.starts_with('<') {
                let end = rest.find('<').unwrap_or(rest.len());
                self.i += end;
                let t = &rest[..end];
                if t.is_empty() {
                    continue;
                }
                return Some(Ev::Text(unescape(t)));
            }
            if let Some(r) = rest.strip_prefix("<![CDATA[") {
                let end = r.find("]]>").unwrap_or(r.len());
                self.i += (9 + end + 3).min(rest.len());
                return Some(Ev::Text(Cow::Borrowed(&r[..end])));
            }
            if rest.starts_with("<!--") {
                self.i += rest.find("-->").map_or(rest.len(), |p| p + 3);
                continue;
            }
            if rest.starts_with("<?") || rest.starts_with("<!") {
                self.i += rest.find('>').map_or(rest.len(), |p| p + 1);
                continue;
            }
            // A tag: up to the '>' that isn't inside a quoted attribute.
            let b = rest.as_bytes();
            let mut j = 1;
            let mut quote = 0u8;
            while j < b.len() {
                match b[j] {
                    q @ (b'"' | b'\'') if quote == 0 => quote = q,
                    q if q == quote => quote = 0,
                    b'>' if quote == 0 => break,
                    _ => {}
                }
                j += 1;
            }
            self.i += (j + 1).min(rest.len());
            let inner = &rest[1..j.min(rest.len())];
            if let Some(n) = inner.strip_prefix('/') {
                return Some(Ev::End(local(n.trim())));
            }
            let empty = inner.ends_with('/');
            let inner = inner.trim_end_matches('/');
            let (name, attrs) = match inner.find(|c: char| c.is_ascii_whitespace()) {
                Some(p) => (&inner[..p], &inner[p..]),
                None => (inner, ""),
            };
            return Some(Ev::Start { name: local(name), attrs, empty });
        }
    }
}

/// An attribute's value (by local name), unescaped.
pub fn attr<'a>(attrs: &'a str, key: &str) -> Option<Cow<'a, str>> {
    let b = attrs.as_bytes();
    let mut i = 0;
    while i < b.len() {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        let start = i;
        while i < b.len() && b[i] != b'=' && !b[i].is_ascii_whitespace() {
            i += 1;
        }
        let name = &attrs[start..i];
        while i < b.len() && (b[i] == b'=' || b[i].is_ascii_whitespace()) {
            i += 1;
        }
        if i >= b.len() {
            return None;
        }
        let q = b[i];
        if q != b'"' && q != b'\'' {
            return None;
        }
        let vstart = i + 1;
        let vend = attrs[vstart..].find(q as char).map_or(attrs.len(), |p| vstart + p);
        if local(name) == key {
            return Some(unescape(&attrs[vstart..vend]));
        }
        i = vend + 1;
    }
    None
}

pub fn unescape(s: &str) -> Cow<'_, str> {
    if !s.contains('&') {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(p) = rest.find('&') {
        out.push_str(&rest[..p]);
        rest = &rest[p..];
        let end = rest.find(';').filter(|&e| e <= 10);
        let Some(end) = end else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let ent = &rest[1..end];
        let ch = match ent {
            "lt" => Some('<'),
            "gt" => Some('>'),
            "amp" => Some('&'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ if ent.starts_with("#x") || ent.starts_with("#X") => u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32),
            _ if ent.starts_with('#') => ent[1..].parse().ok().and_then(char::from_u32),
            _ => None,
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pulls_tags_text_and_attributes() {
        let x = r#"<?xml version="1.0"?><x:row r="2" spans="1:3"><c r="A2" t="s"><v>0</v></c><c r='B2'/><!-- note --><t xml:space="preserve">a &amp; b &#x41;</t></x:row>"#;
        let evs: Vec<Ev> = Pull::new(x).collect();
        assert_eq!(evs[0], Ev::Start { name: "row", attrs: r#" r="2" spans="1:3""#, empty: false });
        assert!(matches!(evs[1], Ev::Start { name: "c", .. }));
        assert_eq!(evs[3], Ev::Text(Cow::Borrowed("0")));
        assert!(matches!(evs[6], Ev::Start { name: "c", empty: true, .. }));
        assert_eq!(evs[8], Ev::Text(Cow::Owned("a & b A".into())));
        assert_eq!(*evs.last().unwrap(), Ev::End("row"));
        assert_eq!(attr(r#" r="2" spans="1:3""#, "spans").as_deref(), Some("1:3"));
        assert_eq!(attr(r#" xml:space="preserve" r='B&lt;'"#, "r").as_deref(), Some("B<"));
        assert_eq!(attr(r#" r="2""#, "s"), None);
    }

    /// Files cut off anywhere end the events; nothing runs past the end.
    #[test]
    fn stops_at_the_end_of_a_cut_off_part() {
        let x = r#"<?xml version="1.0"?><!-- n --><sst><si><t a="1" b='2'><![CDATA[a & é]]></t></si></sst>"#;
        for n in (0..=x.len()).filter(|&n| x.is_char_boundary(n)) {
            for ev in Pull::new(&x[..n]) {
                if let Ev::Start { attrs, .. } = ev {
                    let _ = attr(attrs, "b");
                }
            }
        }
        assert_eq!(Pull::new("<t><![CDATA[ab").last(), Some(Ev::Text(Cow::Borrowed("ab"))));
    }
}

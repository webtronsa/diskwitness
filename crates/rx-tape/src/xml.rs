//! Just enough XML for LTFS labels and indexes, and safe on damaged ones.

pub enum Event<'a> {
    /// Name and attributes.
    Open(&'a str, &'a str),
    Close(&'a str),
    Text(String),
}

pub struct Xml<'a> {
    s: &'a str,
    /// `<x/>` closes itself.
    close: Option<&'a str>,
}

impl<'a> Xml<'a> {
    pub fn new(s: &'a str) -> Self {
        Self { s, close: None }
    }

    fn until(&mut self, end: &str) -> Option<&'a str> {
        let i = self.s.find(end)?;
        let part = &self.s[..i];
        self.s = &self.s[i + end.len()..];
        Some(part)
    }
}

impl<'a> Iterator for Xml<'a> {
    type Item = Event<'a>;

    /// Ends at the end of the text, or where it stops being XML.
    fn next(&mut self) -> Option<Event<'a>> {
        if let Some(name) = self.close.take() {
            return Some(Event::Close(name));
        }
        loop {
            if self.s.is_empty() {
                return None;
            }
            if !self.s.starts_with('<') {
                let n = self.s.find('<').unwrap_or(self.s.len());
                let (text, rest) = self.s.split_at(n);
                self.s = rest;
                return Some(Event::Text(plain(text)));
            }
            if self.s.starts_with("<?") {
                self.until("?>")?;
            } else if self.s.starts_with("<!--") {
                self.until("-->")?;
            } else if let Some(rest) = self.s.strip_prefix("<![CDATA[") {
                self.s = rest;
                return Some(Event::Text(self.until("]]>")?.to_string()));
            } else if self.s.starts_with("<!") {
                self.until(">")?;
            } else if let Some(rest) = self.s.strip_prefix("</") {
                self.s = rest;
                return Some(Event::Close(self.until(">")?.trim()));
            } else {
                self.s = &self.s[1..];
                let tag = self.until(">")?;
                let (tag, closed) = tag.strip_suffix('/').map_or((tag, false), |t| (t, true));
                let n = tag.find(char::is_whitespace).unwrap_or(tag.len());
                let (name, attributes) = tag.split_at(n);
                self.close = closed.then_some(name);
                return Some(Event::Open(name, attributes));
            }
        }
    }
}

/// Text with `&amp;` and the like put back.
fn plain(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let end = rest.bytes().take(12).position(|c| c == b';');
        let c = end.and_then(|e| {
            let name = &rest[1..e];
            match name {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ => {
                    let n = name.strip_prefix('#')?;
                    let n = match n.strip_prefix('x') {
                        Some(h) => u32::from_str_radix(h, 16).ok()?,
                        None => n.parse().ok()?,
                    };
                    char::from_u32(n)
                }
            }
        });
        match (c, end) {
            (Some(c), Some(e)) => {
                out.push(c);
                rest = &rest[e + 1..];
            }
            _ => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

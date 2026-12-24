//! Response text split into lines, so a list can show any part of a large body at once.

use harkara_http::Response;
use memchr::{memchr2, memchr_iter, memmem::Finder};
use std::{borrow::Cow, sync::Arc};

/// Longer lines are wrapped, because drawing one line has to stay cheap.
const MAX_LINE: usize = 2000;
/// A search stops here. Nobody steps through more matches.
const MAX_MATCHES: usize = 100_000;

#[derive(Debug)]
enum Source {
    Own(Vec<u8>),
    /// Shares the body with the response, which may be on disk.
    Response(Arc<Response>),
}

#[derive(Debug)]
pub struct Document {
    source: Source,
    /// Where each line starts.
    starts: Vec<usize>,
    widest: usize,
}

impl Document {
    pub fn new(bytes: Vec<u8>) -> Self {
        Self::build(Source::Own(bytes))
    }

    pub fn of_response(response: Arc<Response>) -> Self {
        Self::build(Source::Response(response))
    }

    fn build(source: Source) -> Self {
        let mut document = Self {
            source,
            starts: vec![],
            widest: 0,
        };
        document.starts = line_starts(document.bytes());
        document.widest = widest(document.bytes(), &document.starts);
        document
    }

    pub fn bytes(&self) -> &[u8] {
        match &self.source {
            Source::Own(b) => b,
            Source::Response(r) => &r.body,
        }
    }

    /// Number of lines, at least 1.
    #[allow(clippy::len_without_is_empty)]
    pub fn len(&self) -> usize {
        self.starts.len()
    }

    /// The line that takes the most room, which decides how far a list scrolls sideways.
    pub fn widest(&self) -> usize {
        self.widest
    }

    /// A line without its line break.
    pub fn line(&self, index: usize) -> Cow<'_, str> {
        let bytes = self.bytes();
        let Some(&start) = self.starts.get(index) else {
            return Cow::Borrowed("");
        };
        let end = self.starts.get(index + 1).copied().unwrap_or(bytes.len());
        let line = &bytes[start..end];
        let line = match line.strip_suffix(b"\n") {
            Some(l) => l.strip_suffix(b"\r").unwrap_or(l),
            None => line,
        };
        String::from_utf8_lossy(line)
    }

    /// The line of every match, ignoring ASCII case.
    pub fn search(&self, text: &str) -> Vec<usize> {
        const CHUNK: usize = 64 * 1024;
        let needle = text.to_ascii_lowercase();
        if needle.is_empty() {
            return vec![];
        }
        let finder = Finder::new(needle.as_bytes());
        let bytes = self.bytes();
        let (mut out, mut line, mut buffer) = (vec![], 0, Vec::with_capacity(CHUNK + needle.len()));
        for offset in (0..bytes.len()).step_by(CHUNK) {
            // Chunks overlap, so a match across the edge is found once.
            let end = (offset + CHUNK + needle.len() - 1).min(bytes.len());
            buffer.clear();
            buffer.extend_from_slice(&bytes[offset..end]);
            buffer.make_ascii_lowercase();
            for at in finder.find_iter(&buffer) {
                line += self.starts[line..].partition_point(|s| *s <= offset + at) - 1;
                out.push(line);
                if out.len() == MAX_MATCHES {
                    return out;
                }
            }
        }
        out
    }
}

fn widest(bytes: &[u8], starts: &[usize]) -> usize {
    let columns = |b: &u8| match b {
        b'\t' => 4,
        // Only the first byte of a character counts, and wide ones have three or more.
        0x80..=0xBF => 0,
        0xE0.. => 2,
        _ => 1usize,
    };
    let (mut best, mut most) = (0, 0);
    for (i, &start) in starts.iter().enumerate() {
        let end = starts.get(i + 1).copied().unwrap_or(bytes.len());
        // No byte takes more than four columns, so most lines need no count.
        if (end - start) * 4 > most {
            let width = bytes[start..end].iter().map(columns).sum();
            if width > most {
                (best, most) = (i, width);
            }
        }
    }
    best
}

fn line_starts(bytes: &[u8]) -> Vec<usize> {
    let mut starts = vec![0];
    let wrap = |starts: &mut Vec<usize>, mut from: usize, to: usize| {
        while to - from > MAX_LINE {
            let mut cut = from + MAX_LINE;
            // Do not cut a character in half.
            while cut > from + MAX_LINE - 4 && bytes[cut] & 0xC0 == 0x80 {
                cut -= 1;
            }
            starts.push(cut);
            from = cut;
        }
    };
    let mut from = 0;
    for at in memchr_iter(b'\n', bytes) {
        wrap(&mut starts, from, at);
        from = at + 1;
        starts.push(from);
    }
    wrap(&mut starts, from, bytes.len());
    starts
}

/// Indents JSON without changing numbers, strings or key order. `None` if it is not JSON, or if it is
/// nested so deeply that the spaces would fill the memory.
pub fn pretty_json(text: &[u8]) -> Option<Vec<u8>> {
    #[derive(PartialEq, Clone, Copy)]
    enum Want {
        Value,
        ValueOrEnd,
        Key,
        KeyOrEnd,
        Colon,
        CommaOrEnd,
        Nothing,
    }
    fn new_line(out: &mut Vec<u8>, depth: usize) {
        out.push(b'\n');
        out.resize(out.len() + depth * 2, b' ');
    }
    let text = text.strip_prefix(b"\xef\xbb\xbf").unwrap_or(text);
    let mut out = Vec::with_capacity(text.len() + text.len() / 2);
    let spaces = text.len().saturating_mul(40).min(512 << 20);
    let limit = text.len() * 2 + spaces + (1 << 20);
    let mut open: Vec<u8> = vec![];
    let (mut want, mut i) = (Want::Value, 0);
    while let Some(&c) = text.get(i) {
        if matches!(c, b' ' | b'\n' | b'\r' | b'\t') {
            i += 1;
            continue;
        }
        if out.len() > limit {
            return None;
        }
        let after_value = |open: &[u8]| match open.is_empty() {
            true => Want::Nothing,
            false => Want::CommaOrEnd,
        };
        match (c, want) {
            (b'}' | b']', Want::ValueOrEnd | Want::KeyOrEnd | Want::CommaOrEnd) => {
                if open.pop() != Some(c) {
                    return None;
                }
                if want == Want::CommaOrEnd {
                    new_line(&mut out, open.len());
                }
                out.push(c);
                want = after_value(&open);
                i += 1;
                continue;
            }
            (b',', Want::CommaOrEnd) => {
                out.push(c);
                new_line(&mut out, open.len());
                want = match open.last() {
                    Some(b'}') => Want::Key,
                    _ => Want::Value,
                };
                i += 1;
                continue;
            }
            (b':', Want::Colon) => {
                out.extend_from_slice(b": ");
                want = Want::Value;
                i += 1;
                continue;
            }
            (_, Want::Colon | Want::CommaOrEnd | Want::Nothing) => return None,
            _ => {}
        }
        if matches!(want, Want::ValueOrEnd | Want::KeyOrEnd) {
            new_line(&mut out, open.len());
        }
        let is_key = matches!(want, Want::Key | Want::KeyOrEnd);
        match c {
            b'"' => {
                let mut end = i + 1;
                loop {
                    end += memchr2(b'"', b'\\', text.get(end..)?)?;
                    if text[end] == b'"' {
                        break;
                    }
                    end += 2;
                }
                out.extend_from_slice(&text[i..=end]);
                i = end + 1;
                want = if is_key {
                    Want::Colon
                } else {
                    after_value(&open)
                };
            }
            _ if is_key => return None,
            b'{' | b'[' => {
                out.push(c);
                let (close, next) = match c {
                    b'{' => (b'}', Want::KeyOrEnd),
                    _ => (b']', Want::ValueOrEnd),
                };
                open.push(close);
                want = next;
                i += 1;
            }
            _ => {
                let rest = &text[i..];
                let word = |b: &u8| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.');
                let len = rest.iter().take_while(|b| word(b)).count();
                let token = &rest[..len];
                let number = matches!(c, b'-' | b'0'..=b'9')
                    && token
                        .iter()
                        .all(|b| !b.is_ascii_alphabetic() || matches!(b, b'e' | b'E'));
                if !number && !matches!(token, b"true" | b"false" | b"null") {
                    return None;
                }
                out.extend_from_slice(token);
                i += len;
                want = after_value(&open);
            }
        }
    }
    (want == Want::Nothing).then_some(out)
}

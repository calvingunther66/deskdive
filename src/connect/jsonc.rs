//! Set or remove one member of a JSON file without touching anything else.
//! People keep comments, key order and their own layout in these files.
use serde::Serialize;
use serde_json::Value;
use std::{io, ops::Range};

struct Member {
    key: String,
    start: usize,
    value: Range<usize>,
}

struct Object {
    open: usize,
    close: usize,
    members: Vec<Member>,
}

impl Object {
    // JSON parsers keep the last of two equal keys.
    fn find(&self, key: &str) -> Option<usize> {
        self.members.iter().rposition(|member| member.key == key)
    }
}

struct Document<'a> {
    raw: &'a str,
    /// Comments replaced by spaces. Offsets match `raw`.
    code: String,
    /// The same without trailing commas, which is plain JSON.
    json: String,
}

pub(super) fn parse(raw: &str) -> io::Result<Value> {
    Ok(serde_json::from_str(&Document::new(raw).json)?)
}

pub(super) fn set(raw: &str, path: &[&str], value: &Value) -> io::Result<String> {
    let doc = Document::new(raw);
    let mut expected: Value = serde_json::from_str(&doc.json)?;
    let mut slot = &mut expected;
    for key in path {
        slot = slot
            .as_object_mut()
            .ok_or(io::ErrorKind::InvalidData)?
            .entry(*key)
            .or_insert_with(|| Value::Object(Default::default()));
    }
    *slot = value.clone();

    let mut at = 0;
    let mut edits = Vec::new();
    for (depth, key) in path.iter().enumerate() {
        let object = doc.object(at)?;
        let rest = &path[depth + 1..];
        if let Some(index) = object.find(key) {
            let member = &object.members[index];
            if rest.is_empty() {
                let indent = doc.line_indent(member.start);
                edits.push((member.value.clone(), doc.render(value, indent, true)?));
            }
            at = member.value.start;
            continue;
        }
        let mut nested = value.clone();
        for key in rest.iter().rev() {
            nested = Value::Object([((*key).to_owned(), nested)].into_iter().collect());
        }
        doc.insert(&object, key, &nested, &mut edits)?;
        break;
    }
    doc.apply(edits, &expected)
}

/// Remove the member, and the objects around it that would be left empty.
pub(super) fn remove(raw: &str, path: &[&str]) -> io::Result<String> {
    let doc = Document::new(raw);
    let mut expected: Value = serde_json::from_str(&doc.json)?;
    let mut chain: Vec<(Object, usize)> = Vec::new();
    let mut at = 0;
    for key in path {
        let object = doc.object(at)?;
        let index = object.find(key).ok_or(io::ErrorKind::InvalidData)?;
        at = object.members[index].value.start;
        chain.push((object, index));
    }
    while chain.len() > 1 && doc.holds_only_member(&chain.last().unwrap().0) {
        chain.pop();
    }
    let (object, index) = chain.last().unwrap();

    let mut parent = &mut expected;
    for key in &path[..chain.len() - 1] {
        parent = parent.get_mut(key).ok_or(io::ErrorKind::InvalidData)?;
    }
    parent
        .as_object_mut()
        .ok_or(io::ErrorKind::InvalidData)?
        .remove(path[chain.len() - 1]);

    if doc.holds_only_member(object) {
        return doc.apply(
            vec![(object.open + 1..object.close, String::new())],
            &expected,
        );
    }
    doc.apply(doc.cut(object, *index), &expected)
}

impl<'a> Document<'a> {
    fn new(raw: &'a str) -> Self {
        let code = without_comments(raw);
        let json = without_trailing_commas(&code);
        Self { raw, code, json }
    }

    fn object(&self, at: usize) -> io::Result<Object> {
        scan_object(&self.json, at).ok_or_else(|| io::ErrorKind::InvalidData.into())
    }

    /// Nothing but this member, not even a comment.
    fn holds_only_member(&self, object: &Object) -> bool {
        let [member] = object.members.as_slice() else {
            return false;
        };
        let blank = |range: Range<usize>| {
            self.raw[range]
                .chars()
                .all(|c| c.is_whitespace() || c == ',')
        };
        blank(object.open + 1..member.start) && blank(member.value.end..object.close)
    }

    fn line_start(&self, at: usize) -> usize {
        self.raw[..at].rfind('\n').map_or(0, |newline| newline + 1)
    }

    fn line_indent(&self, at: usize) -> &str {
        let line = &self.raw[self.line_start(at)..];
        &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
    }

    fn starts_line(&self, at: usize) -> bool {
        let start = self.line_start(at);
        start > 0 && self.raw[start..at].trim().is_empty()
    }

    fn indent_unit(&self) -> &str {
        self.object(0)
            .ok()
            .and_then(|root| root.members.first().map(|member| member.start))
            .filter(|start| self.starts_line(*start))
            .map(|start| self.line_indent(start))
            .filter(|indent| !indent.is_empty())
            .unwrap_or("  ")
    }

    fn render(&self, value: &Value, indent: &str, pretty: bool) -> io::Result<String> {
        if !pretty {
            return Ok(value.to_string());
        }
        let mut out = Vec::new();
        let style = serde_json::ser::PrettyFormatter::with_indent(self.indent_unit().as_bytes());
        value.serialize(&mut serde_json::Serializer::with_formatter(&mut out, style))?;
        let text = String::from_utf8(out).map_err(|_| io::ErrorKind::InvalidData)?;
        Ok(text.replace('\n', &format!("{}{indent}", self.newline())))
    }

    fn newline(&self) -> &'static str {
        if self.raw.contains("\r\n") {
            "\r\n"
        } else {
            "\n"
        }
    }

    fn insert(
        &self,
        object: &Object,
        key: &str,
        value: &Value,
        edits: &mut Vec<(Range<usize>, String)>,
    ) -> io::Result<()> {
        let first = object.members.first();
        let last = object.members.last();
        let tail = last.map_or(object.open + 1, |member| member.value.end);
        let own_line = first.is_some_and(|member| self.starts_line(member.start));
        let lines = first.is_none() || own_line || self.raw[tail..object.close].contains('\n');
        if last.is_some() && !self.code[tail..object.close].contains(',') {
            edits.push((tail..tail, ",".into()));
        }
        let outer = self.line_indent(object.open);
        let indent = match first {
            Some(member) if own_line => self.line_indent(member.start).to_owned(),
            _ => format!("{outer}{}", self.indent_unit()),
        };
        let member = format!(
            "{}: {}",
            serde_json::to_string(key)?,
            self.render(value, &indent, lines)?
        );
        // After any comment that belongs to the member before.
        let at = self.raw[..object.close].trim_end().len();
        let text = if !lines {
            format!(" {member}")
        } else if self.raw[at..object.close].contains('\n') {
            format!("{}{indent}{member}", self.newline())
        } else {
            format!("{0}{indent}{member}{0}{outer}", self.newline())
        };
        edits.push((at..at, text));
        Ok(())
    }

    fn cut(&self, object: &Object, index: usize) -> Vec<(Range<usize>, String)> {
        let member = &object.members[index];
        let until = object
            .members
            .get(index + 1)
            .map_or(object.close, |next| next.start);
        let comma = self.code[member.value.end..until].find(',');
        let mut from = member.start;
        let mut to = comma.map_or(member.value.end, |at| member.value.end + at + 1);
        let mut edits = Vec::new();
        if comma.is_none() && index > 0 {
            let before = object.members[index - 1].value.end;
            if let Some(at) = self.code[before..member.start].find(',') {
                edits.push((before + at..before + at + 1, String::new()));
            }
        }
        let after = &self.raw[to..];
        let line_ends = after
            .trim_start_matches([' ', '\t', '\r'])
            .starts_with('\n');
        if self.starts_line(from) && line_ends {
            from = self.raw[..self.line_start(from)]
                .trim_end_matches('\n')
                .trim_end_matches('\r')
                .len();
        } else if comma.is_some() {
            to += after.len() - after.trim_start_matches([' ', '\t']).len();
        } else {
            from = self.raw[..from].trim_end_matches([' ', '\t']).len();
        }
        edits.push((from..to, String::new()));
        edits
    }

    /// Edits are in file order and do not overlap. A result that does not mean
    /// exactly what was asked for is never returned.
    fn apply(&self, edits: Vec<(Range<usize>, String)>, expected: &Value) -> io::Result<String> {
        let mut out = self.raw.to_owned();
        for (range, text) in edits.into_iter().rev() {
            out.replace_range(range, &text);
        }
        if parse(&out)? != *expected {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(out)
    }
}

fn string_end(bytes: &[u8], open: usize) -> usize {
    let mut at = open + 1;
    while at < bytes.len() && bytes[at] != b'"' {
        at += if bytes[at] == b'\\' { 2 } else { 1 };
    }
    (at + 1).min(bytes.len())
}

fn without_comments(raw: &str) -> String {
    let mut out = raw.as_bytes().to_vec();
    let mut at = 0;
    while at < out.len() {
        let end = match &out[at..] {
            [b'"', ..] => {
                at = string_end(&out, at);
                continue;
            }
            [b'/', b'/', rest @ ..] => rest
                .iter()
                .position(|b| *b == b'\n')
                .map_or(out.len(), |n| at + 2 + n),
            [b'/', b'*', rest @ ..] => match rest.windows(2).position(|pair| pair == b"*/") {
                Some(n) => at + n + 4,
                None => break,
            },
            _ => {
                at += 1;
                continue;
            }
        };
        for byte in &mut out[at..end] {
            if !matches!(byte, b'\n' | b'\r') {
                *byte = b' ';
            }
        }
        at = end;
    }
    String::from_utf8(out).expect("whole comments are replaced by ASCII")
}

fn without_trailing_commas(code: &str) -> String {
    let mut out = code.as_bytes().to_vec();
    let mut at = 0;
    while at < out.len() {
        match out[at] {
            b'"' => {
                at = string_end(&out, at);
                continue;
            }
            b',' if matches!(out.get(space(&out, at + 1)), Some(b'}' | b']')) => out[at] = b' ',
            _ => {}
        }
        at += 1;
    }
    String::from_utf8(out).expect("only ASCII commas are replaced")
}

fn space(bytes: &[u8], mut at: usize) -> usize {
    while bytes.get(at).is_some_and(u8::is_ascii_whitespace) {
        at += 1;
    }
    at
}

// The caller has parsed the text, so this only needs to find boundaries.
fn scan_object(text: &str, at: usize) -> Option<Object> {
    let bytes = text.as_bytes();
    let open = space(bytes, at);
    if *bytes.get(open)? != b'{' {
        return None;
    }
    let mut members = Vec::new();
    let mut at = open + 1;
    loop {
        at = space(bytes, at);
        match bytes.get(at)? {
            b'}' => {
                return Some(Object {
                    open,
                    close: at,
                    members,
                });
            }
            b',' => {
                at += 1;
                continue;
            }
            _ => {}
        }
        let start = at;
        let end = value_end(bytes, start);
        let key = serde_json::from_str(text.get(start..end)?).ok()?;
        let colon = space(bytes, end);
        if *bytes.get(colon)? != b':' {
            return None;
        }
        let from = space(bytes, colon + 1);
        at = value_end(bytes, from);
        members.push(Member {
            key,
            start,
            value: from..at,
        });
    }
}

fn value_end(bytes: &[u8], mut at: usize) -> usize {
    let mut depth = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'"' => {
                at = string_end(bytes, at);
                if depth == 0 {
                    return at;
                }
                continue;
            }
            b'{' | b'[' => depth += 1,
            b'}' | b']' if depth == 0 => return at,
            b'}' | b']' => {
                depth -= 1;
                if depth == 0 {
                    return at + 1;
                }
            }
            b',' | b':' if depth == 0 => return at,
            byte if depth == 0 && byte.is_ascii_whitespace() => return at,
            _ => {}
        }
        at += 1;
    }
    at
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const PATH: [&str; 2] = ["mcpServers", "deskdive"];

    fn entry() -> Value {
        json!({"command":"/bin/deskdive","args":["mcp"]})
    }

    #[test]
    fn adding_and_removing_restores_every_byte() {
        for raw in [
            "{}",
            "{\n  \"zeta\": 1,\n  \"alpha\": 2\n}\n",
            "{\n\t\"mcpServers\": {\n\t\t\"other\": {\"command\": \"x\"} // mine, {not} \"yours\"\n\t}\n}\n",
            "{\"a\":1,\"mcpServers\":{\"b\":{}}}",
            "{\r\n  \"a\": \"é // not a comment\"\r\n}\r\n",
            "{\n  /* 说明 */\n  \"mcpServers\": {\n    // none yet\n  }\n}\n",
        ] {
            let added = set(raw, &PATH, &entry()).unwrap();
            assert_eq!(parse(&added).unwrap()["mcpServers"]["deskdive"], entry());
            assert_eq!(remove(&added, &PATH).unwrap(), raw, "{added}");
        }
    }

    #[test]
    fn comments_order_and_trailing_commas_survive_an_edit() {
        let raw = "{\n  \"z\": 1, // first\n  \"mcpServers\": {\n    \"b\": {}, // keep\n  },\n}\n";
        let added = set(raw, &PATH, &entry()).unwrap();
        assert!(added.starts_with("{\n  \"z\": 1, // first\n"), "{added}");
        assert!(
            added.contains("\"b\": {}, // keep\n    \"deskdive\": {\n      \"args\""),
            "{added}"
        );
        let removed = remove(&added, &PATH).unwrap();
        assert!(removed.contains("// keep") && !removed.contains("deskdive"));
        assert_eq!(
            parse(&removed).unwrap(),
            json!({"z":1,"mcpServers":{"b":{}}})
        );
    }

    #[test]
    fn a_first_or_middle_member_can_be_removed_or_replaced() {
        let raw = "{\"mcpServers\": {\"deskdive\": 1, \"b\": 2}}";
        assert_eq!(remove(raw, &PATH).unwrap(), "{\"mcpServers\": {\"b\": 2}}");
        assert_eq!(
            parse(&set(raw, &PATH, &json!(3)).unwrap()).unwrap(),
            json!({"mcpServers":{"deskdive":3,"b":2}})
        );
        let raw = "{\n  \"mcpServers\": {\n    \"deskdive\": 1,\n    \"b\": 2\n  }\n}\n";
        assert_eq!(
            remove(raw, &PATH).unwrap(),
            "{\n  \"mcpServers\": {\n    \"b\": 2\n  }\n}\n"
        );
    }

    #[test]
    fn unexpected_shapes_are_refused() {
        for raw in [
            "[",
            "[]",
            "{\"mcpServers\": []}",
            "{\"a\": 1 /* open",
            "{\"a\" 1}",
        ] {
            assert!(set(raw, &PATH, &entry()).is_err(), "{raw}");
        }
    }
}

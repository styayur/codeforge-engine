//! Example third-party CodeForge diagnostics adapter for wire protocol v1.
//!
//! It links no CodeForge crate and no registry dependency: it only reads and writes
//! the documented newline-delimited JSON frames. It reports `TODO` (info) and
//! `FIXME` (warning) markers as half-open UTF-8 byte ranges of the supplied text.

use std::io::{self, BufRead, Read, Write};
use std::process::ExitCode;

const ADAPTER_ID: &str = "todo-markers";
const MAX_FRAME_BYTES: u64 = 4096;
const MAX_DIAGNOSE_BYTES: u64 = 6 * 64 * 1024 + 512;
const MAX_DIAGNOSTICS: usize = 32;
const MAX_DEPTH: usize = 8;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("todo-markers: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let mut stdin = io::stdin().lock();
    let hello = read_frame(&mut stdin, MAX_FRAME_BYTES)?;
    let kind = hello.field_str("type")?;
    if !matches!(kind, "hello" | "diagnostic_hello") {
        return Err("unsupported request type".into());
    }
    if hello.field_str("adapter_id")? != ADAPTER_ID {
        return Err("hello addresses a different adapter".into());
    }
    let versions = hello
        .field("supported_versions")?
        .as_array()
        .ok_or("supported_versions is not an array")?;
    if !versions
        .iter()
        .any(|version| matches!(version, Value::Number(number) if number == "1"))
    {
        return Err("no common protocol version".into());
    }
    let mut stdout = io::stdout().lock();
    write_line(
        &mut stdout,
        &format!(
            r#"{{"type":"hello_ack","adapter_id":"{ADAPTER_ID}","version":1,"capabilities":["diagnostics"]}}"#
        ),
    )?;
    if kind == "hello" {
        return Ok(());
    }
    let mut request = String::new();
    stdin
        .by_ref()
        .take(MAX_DIAGNOSE_BYTES + 1)
        .read_to_string(&mut request)
        .map_err(|error| format!("cannot read diagnose request: {error}"))?;
    if request.is_empty() {
        // The host rejected the acknowledgement and closed stdin without source.
        return Ok(());
    }
    if request.len() as u64 > MAX_DIAGNOSE_BYTES {
        return Err("diagnose request exceeds byte limit".into());
    }
    let request = parse_line(&request)?;
    if request.field_str("type")? != "diagnose" {
        return Err("expected a diagnose request".into());
    }
    let request_id = request.field_str("request_id")?;
    let file_id = request.field_str("file_id")?;
    let text = request.field_str("text")?;
    let response = if text.contains('\0') {
        format!(
            r#"{{"type":"tool_error","request_id":{},"code":"unsupported_source"}}"#,
            json_string(request_id)
        )
    } else {
        diagnostics_frame(request_id, file_id, text)
    };
    write_line(&mut stdout, &response)
}

fn markers(text: &str) -> Vec<(usize, &'static str)> {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let mut found = Vec::new();
    for marker in ["TODO", "FIXME"] {
        for (start, _) in text.match_indices(marker) {
            let end = start + marker.len();
            let joined_before = text[..start].chars().next_back().is_some_and(word);
            let joined_after = text[end..].chars().next().is_some_and(word);
            if !joined_before && !joined_after {
                found.push((start, marker));
            }
        }
    }
    found.sort_unstable();
    // Protocol v1 has no truncation flag; the first 32 markers are reported.
    found.truncate(MAX_DIAGNOSTICS);
    found
}

fn diagnostics_frame(request_id: &str, file_id: &str, text: &str) -> String {
    let diagnostics = markers(text)
        .into_iter()
        .map(|(start, marker)| {
            let severity = if marker == "FIXME" { "warning" } else { "info" };
            format!(
                r#"{{"id":"{}-{start}","severity":"{severity}","message":"{marker} marker","file_id":{},"start_byte":{start},"end_byte":{}}}"#,
                marker.to_ascii_lowercase(),
                json_string(file_id),
                start + marker.len()
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    format!(
        r#"{{"type":"diagnostics","request_id":{},"diagnostics":[{diagnostics}]}}"#,
        json_string(request_id)
    )
}

fn write_line(output: &mut impl Write, line: &str) -> Result<(), String> {
    output
        .write_all(line.as_bytes())
        .and_then(|()| output.write_all(b"\n"))
        .and_then(|()| output.flush())
        .map_err(|error| format!("cannot write frame: {error}"))
}

fn read_frame(input: &mut impl BufRead, limit: u64) -> Result<Value, String> {
    let mut line = String::new();
    Read::take(&mut *input, limit)
        .read_line(&mut line)
        .map_err(|error| format!("cannot read frame: {error}"))?;
    parse_line(&line)
}

fn parse_line(raw: &str) -> Result<Value, String> {
    let line = raw.strip_suffix('\n').ok_or("frame is not LF-terminated")?;
    let line = line.strip_suffix('\r').unwrap_or(line);
    if line.contains('\n') {
        return Err("expected exactly one frame".into());
    }
    let mut parser = Parser { text: line, pos: 0 };
    let value = parser.value(0)?;
    if parser.pos != line.len() {
        return Err("trailing data after frame".into());
    }
    Ok(value)
}

fn json_string(value: &str) -> String {
    let mut output = String::with_capacity(value.len() + 2);
    output.push('"');
    for c in value.chars() {
        match c {
            '"' => output.push_str("\\\""),
            '\\' => output.push_str("\\\\"),
            '\n' => output.push_str("\\n"),
            '\r' => output.push_str("\\r"),
            '\t' => output.push_str("\\t"),
            c if c < ' ' => output.push_str(&format!("\\u{:04x}", c as u32)),
            c => output.push(c),
        }
    }
    output.push('"');
    output
}

enum Value {
    Literal,
    Number(String),
    String(String),
    Array(Vec<Value>),
    Object(Vec<(String, Value)>),
}

impl Value {
    fn as_array(&self) -> Option<&[Value]> {
        match self {
            Self::Array(items) => Some(items),
            _ => None,
        }
    }

    fn field(&self, key: &str) -> Result<&Value, String> {
        let Self::Object(fields) = self else {
            return Err("frame is not a JSON object".into());
        };
        fields
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
            .ok_or_else(|| format!("missing field {key}"))
    }

    fn field_str(&self, key: &str) -> Result<&str, String> {
        match self.field(key)? {
            Self::String(text) => Ok(text),
            Self::Literal | Self::Number(_) | Self::Array(_) | Self::Object(_) => {
                Err(format!("field {key} is not a string"))
            }
        }
    }
}

struct Parser<'a> {
    text: &'a str,
    pos: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.pos).copied()
    }

    fn skip_whitespace(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.pos += 1;
        }
    }

    fn expect(&mut self, byte: u8) -> Result<(), String> {
        if self.peek() == Some(byte) {
            self.pos += 1;
            Ok(())
        } else {
            Err(format!("expected {:?} at byte {}", byte as char, self.pos))
        }
    }

    fn value(&mut self, depth: usize) -> Result<Value, String> {
        if depth > MAX_DEPTH {
            return Err("JSON nesting too deep".into());
        }
        self.skip_whitespace();
        let value = match self.peek() {
            Some(b'{') => self.object(depth)?,
            Some(b'[') => self.array(depth)?,
            Some(b'"') => Value::String(self.string()?),
            Some(b't') => self.literal("true")?,
            Some(b'f') => self.literal("false")?,
            Some(b'n') => self.literal("null")?,
            Some(b'-' | b'0'..=b'9') => self.number()?,
            _ => return Err(format!("unexpected input at byte {}", self.pos)),
        };
        self.skip_whitespace();
        Ok(value)
    }

    fn literal(&mut self, word: &str) -> Result<Value, String> {
        if self.text[self.pos..].starts_with(word) {
            self.pos += word.len();
            Ok(Value::Literal)
        } else {
            Err(format!("invalid literal at byte {}", self.pos))
        }
    }

    fn number(&mut self) -> Result<Value, String> {
        let start = self.pos;
        while matches!(
            self.peek(),
            Some(b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9')
        ) {
            self.pos += 1;
        }
        let raw = &self.text[start..self.pos];
        raw.parse::<f64>()
            .map_err(|_| format!("invalid number {raw:?}"))?;
        Ok(Value::Number(raw.to_owned()))
    }

    fn array(&mut self, depth: usize) -> Result<Value, String> {
        self.expect(b'[')?;
        self.skip_whitespace();
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Value::Array(items));
        }
        loop {
            items.push(self.value(depth + 1)?);
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Value::Array(items));
                }
                _ => return Err(format!("malformed array at byte {}", self.pos)),
            }
        }
    }

    fn object(&mut self, depth: usize) -> Result<Value, String> {
        self.expect(b'{')?;
        self.skip_whitespace();
        let mut fields: Vec<(String, Value)> = Vec::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Value::Object(fields));
        }
        loop {
            self.skip_whitespace();
            let key = self.string()?;
            self.skip_whitespace();
            self.expect(b':')?;
            let value = self.value(depth + 1)?;
            if fields.iter().any(|(name, _)| *name == key) {
                return Err(format!("duplicate field {key}"));
            }
            fields.push((key, value));
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(Value::Object(fields));
                }
                _ => return Err(format!("malformed object at byte {}", self.pos)),
            }
        }
    }

    fn string(&mut self) -> Result<String, String> {
        self.expect(b'"')?;
        let mut output = String::new();
        loop {
            let start = self.pos;
            while let Some(byte) = self.peek() {
                if byte == b'"' || byte == b'\\' || byte < 0x20 {
                    break;
                }
                self.pos += 1;
            }
            // The scan stops only at ASCII bytes, so this is a char boundary.
            output.push_str(&self.text[start..self.pos]);
            match self.peek() {
                Some(b'"') => {
                    self.pos += 1;
                    return Ok(output);
                }
                Some(b'\\') => {
                    self.pos += 1;
                    output.push(self.escape()?);
                }
                _ => return Err("unterminated string or raw control character".into()),
            }
        }
    }

    fn escape(&mut self) -> Result<char, String> {
        let byte = self.peek().ok_or("unterminated escape")?;
        self.pos += 1;
        Ok(match byte {
            b'"' => '"',
            b'\\' => '\\',
            b'/' => '/',
            b'b' => '\u{8}',
            b'f' => '\u{c}',
            b'n' => '\n',
            b'r' => '\r',
            b't' => '\t',
            b'u' => {
                let high = self.hex4()?;
                if (0xD800..0xDC00).contains(&high) {
                    if !self.text[self.pos..].starts_with("\\u") {
                        return Err("unpaired surrogate escape".into());
                    }
                    self.pos += 2;
                    let low = self.hex4()?;
                    if !(0xDC00..0xE000).contains(&low) {
                        return Err("unpaired surrogate escape".into());
                    }
                    char::from_u32(0x10000 + ((high - 0xD800) << 10) + (low - 0xDC00))
                        .ok_or("invalid code point")?
                } else {
                    char::from_u32(high).ok_or("unpaired surrogate escape")?
                }
            }
            _ => return Err("invalid escape".into()),
        })
    }

    fn hex4(&mut self) -> Result<u32, String> {
        let digits = self
            .text
            .get(self.pos..self.pos + 4)
            .filter(|digits| digits.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .ok_or("invalid unicode escape")?;
        self.pos += 4;
        u32::from_str_radix(digits, 16).map_err(|_| "invalid unicode escape".into())
    }
}

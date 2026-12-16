//! Lenient server-sent events parser for streamed JSON (providers/_http.py
//! `sse_json`). Compatible servers differ: some omit the blank line between
//! events, some split one JSON object over several `data:` lines. Each
//! `data:` line is parsed on its own when it is complete JSON; an incomplete
//! one waits for the following lines of the same event.

use serde_json::{Map, Value};

#[derive(Default)]
pub struct SseParser {
    buf: Vec<u8>,
    pending: Vec<String>,
    done: bool,
}

impl SseParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// `data: [DONE]` was seen; nothing after it is read.
    pub fn done(&self) -> bool {
        self.done
    }

    /// Feed bytes; returns the JSON objects completed by them.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<Map<String, Value>> {
        let mut out = Vec::new();
        if self.done {
            return out;
        }
        self.buf.extend_from_slice(bytes);
        while let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
            let mut line: Vec<u8> = self.buf.drain(..=pos).collect();
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            let line = String::from_utf8_lossy(&line).into_owned();
            self.line(&line, &mut out);
            if self.done {
                self.buf.clear();
                break;
            }
        }
        out
    }

    /// The stream ended: a final event without its blank line still counts.
    pub fn finish(&mut self) -> Vec<Map<String, Value>> {
        let mut out = Vec::new();
        if !self.done && !self.buf.is_empty() {
            let rest = String::from_utf8_lossy(&std::mem::take(&mut self.buf)).into_owned();
            self.line(rest.trim_end_matches('\r'), &mut out);
        }
        self.boundary(&mut out);
        out
    }

    fn line(&mut self, line: &str, out: &mut Vec<Map<String, Value>>) {
        if line.is_empty() {
            self.boundary(out);
            return;
        }
        let Some(data) = line.strip_prefix("data:") else { return };
        let data = data.trim();
        if data == "[DONE]" {
            self.done = true;
            self.pending.clear();
            return;
        }
        if data.is_empty() {
            return;
        }
        if !self.pending.is_empty() {
            self.pending.push(data.to_string());
            return;
        }
        match serde_json::from_str::<Value>(data) {
            Ok(Value::Object(obj)) => out.push(obj),
            Ok(_) => {}
            // Only an incomplete first line can continue after a newline.
            Err(e) if e.is_eof() => self.pending.push(data.to_string()),
            Err(_) => {}
        }
    }

    fn boundary(&mut self, out: &mut Vec<Map<String, Value>>) {
        if self.pending.is_empty() {
            return;
        }
        let raw = self.pending.join("\n");
        self.pending.clear();
        if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&raw) {
            out.push(obj);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(chunks: &[&str]) -> (Vec<Value>, bool) {
        let mut p = SseParser::new();
        let mut out: Vec<Value> = Vec::new();
        for c in chunks {
            out.extend(p.feed(c.as_bytes()).into_iter().map(Value::Object));
        }
        out.extend(p.finish().into_iter().map(Value::Object));
        (out, p.done())
    }

    #[test]
    fn plain_events_split_anywhere() {
        let (v, done) = all(&[
            "data: {\"a\"",
            ":1}\n\ndata: {\"a\":2}\r\n\r\n",
            "data: [DONE]\n\ndata: {\"a\":3}\n\n",
        ]);
        assert_eq!(v, vec![serde_json::json!({"a":1}), serde_json::json!({"a":2})]);
        assert!(done);
    }

    #[test]
    fn missing_separators_and_multiline() {
        let (v, _) = all(&[
            "data: {\"a\":1}\ndata: {\"a\":2}\n",
            "data: {\"b\":\ndata: 3}\n\n",
            "event: x\n: comment\n",
        ]);
        assert_eq!(
            v,
            vec![
                serde_json::json!({"a":1}),
                serde_json::json!({"a":2}),
                serde_json::json!({"b":3})
            ]
        );
    }

    #[test]
    fn final_event_without_blank_line() {
        let (v, _) = all(&["data: {\"a\":1}"]);
        assert_eq!(v, vec![serde_json::json!({"a":1})]);
    }

    #[test]
    fn garbage_is_skipped() {
        let (v, _) = all(&["data: nope\n\ndata: [1,2]\n\ndata: {\"ok\":true}\n\n"]);
        assert_eq!(v, vec![serde_json::json!({"ok":true})]);
    }
}

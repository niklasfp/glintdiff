//! Incremental Server-Sent Events reader for streaming assistant responses.

use std::io::{self, BufRead, Read};

/// Upper bound for a single SSE line, so a misbehaving server cannot exhaust memory.
const MAX_LINE_BYTES: u64 = 4 * 1024 * 1024;

/// One dispatched SSE event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SseEvent {
    /// Value of the `event:` field, when present.
    pub event: Option<String>,
    /// `data:` lines joined with newlines.
    pub data: String,
}

/// Reads SSE events one at a time from a blocking stream.
pub struct SseReader<R> {
    reader: R,
    line: String,
}

impl<R: BufRead> SseReader<R> {
    pub fn new(reader: R) -> Self {
        Self {
            reader,
            line: String::new(),
        }
    }

    /// Returns the next event, or `None` once the stream ends.
    pub fn next_event(&mut self) -> io::Result<Option<SseEvent>> {
        let mut event: Option<String> = None;
        let mut data: Option<String> = None;

        loop {
            self.line.clear();
            let read = (&mut self.reader)
                .take(MAX_LINE_BYTES)
                .read_line(&mut self.line)?;
            if read == 0 {
                // End of stream: flush an event that was not terminated by a blank line.
                return Ok(data.map(|data| SseEvent { event, data }));
            }
            if read as u64 == MAX_LINE_BYTES && !self.line.ends_with('\n') {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "event stream line exceeds the size limit",
                ));
            }

            let line = self.line.trim_end_matches(['\n', '\r']);
            if line.is_empty() {
                if let Some(data) = data.take() {
                    return Ok(Some(SseEvent { event, data }));
                }
                event = None;
                continue;
            }
            if line.starts_with(':') {
                continue;
            }

            let (field, value) = match line.split_once(':') {
                Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
                None => (line, ""),
            };
            match field {
                "event" => event = Some(value.to_string()),
                "data" => match data.as_mut() {
                    Some(existing) => {
                        existing.push('\n');
                        existing.push_str(value);
                    }
                    None => data = Some(value.to_string()),
                },
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn parses_events_comments_multiline_data_and_unterminated_tail() {
        let raw = concat!(
            ": keepalive\n",
            "event: message_start\r\n",
            "data: {\"a\":1}\r\n",
            "\r\n",
            "\n",
            "data: first\n",
            "data: second\n",
            "id: 7\n",
            "\n",
            "event: done\n",
            "data:[DONE]",
        );
        let mut reader = SseReader::new(Cursor::new(raw.as_bytes()));

        let first = reader.next_event().unwrap().unwrap();
        assert_eq!(first.event.as_deref(), Some("message_start"));
        assert_eq!(first.data, "{\"a\":1}");

        let second = reader.next_event().unwrap().unwrap();
        assert_eq!(second.event, None);
        assert_eq!(second.data, "first\nsecond");

        let third = reader.next_event().unwrap().unwrap();
        assert_eq!(third.event.as_deref(), Some("done"));
        assert_eq!(third.data, "[DONE]");

        assert!(reader.next_event().unwrap().is_none());
    }
}

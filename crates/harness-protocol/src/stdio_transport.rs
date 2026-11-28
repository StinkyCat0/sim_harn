//! Newline-delimited transport with a hard line cap.
//!
//! The reader never buffers past the cap: an oversize line is drained and
//! reported, so the next frame starts on a frame boundary instead of in the
//! middle of a rejected one.

use std::fmt;
use std::io::{BufRead, Write};

use crate::jsonrpc_frame::{parse_line, to_line, Frame, FrameError};

/// 8 MiB, including the terminator's line content.
pub const MAX_LINE: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransportError {
    Io(String),
    Eof,
    TooLarge,
    Parse(String),
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TransportError::Io(message) => write!(f, "io: {message}"),
            TransportError::Eof => f.write_str("end of stream"),
            TransportError::TooLarge => {
                write!(f, "line exceeds the {MAX_LINE}-byte limit")
            }
            TransportError::Parse(message) => write!(f, "parse: {message}"),
        }
    }
}

impl std::error::Error for TransportError {}

impl From<FrameError> for TransportError {
    fn from(error: FrameError) -> Self {
        TransportError::Parse(error.to_string())
    }
}

pub struct LineReader<R: BufRead> {
    reader: R,
}

impl<R: BufRead> LineReader<R> {
    pub fn new(reader: R) -> Self {
        Self { reader }
    }

    /// `Ok(None)` is a clean EOF at a frame boundary.
    pub fn read_frame(&mut self) -> Result<Option<Frame>, TransportError> {
        let mut line: Vec<u8> = Vec::new();
        loop {
            let available = self
                .reader
                .fill_buf()
                .map_err(|error| TransportError::Io(error.to_string()))?;
            if available.is_empty() {
                return if line.is_empty() {
                    Ok(None)
                } else {
                    Err(TransportError::Parse(
                        "stream ended without a line terminator".into(),
                    ))
                };
            }
            let newline = available.iter().position(|byte| *byte == b'\n');
            let (chunk, consume) = match newline {
                Some(index) => (&available[..index], index + 1),
                None => (available, available.len()),
            };
            line.extend_from_slice(chunk);
            self.reader.consume(consume);

            if newline.is_some() {
                if line.len() > MAX_LINE {
                    return Err(TransportError::TooLarge);
                }
                if line.ends_with(b"\r") {
                    line.pop();
                }
                let text = std::str::from_utf8(&line)
                    .map_err(|error| TransportError::Parse(error.to_string()))?;
                if text.trim().is_empty() {
                    line.clear();
                    continue;
                }
                return parse_line(text).map(Some).map_err(Into::into);
            }

            if line.len() > MAX_LINE {
                self.discard_line()?;
                return Err(TransportError::TooLarge);
            }
        }
    }

    fn discard_line(&mut self) -> Result<(), TransportError> {
        loop {
            let available = self
                .reader
                .fill_buf()
                .map_err(|error| TransportError::Io(error.to_string()))?;
            if available.is_empty() {
                return Ok(());
            }
            match available.iter().position(|byte| *byte == b'\n') {
                Some(index) => {
                    self.reader.consume(index + 1);
                    return Ok(());
                }
                None => {
                    let len = available.len();
                    self.reader.consume(len);
                }
            }
        }
    }
}

pub struct LineTransport<R: BufRead, W: Write> {
    reader: LineReader<R>,
    writer: W,
}

impl<R: BufRead, W: Write> LineTransport<R, W> {
    pub fn new(reader: R, writer: W) -> Self {
        Self {
            reader: LineReader::new(reader),
            writer,
        }
    }

    pub fn read_frame(&mut self) -> Result<Frame, TransportError> {
        self.reader.read_frame()?.ok_or(TransportError::Eof)
    }

    pub fn write_frame(&mut self, frame: &Frame) -> Result<(), TransportError> {
        self.write_line(&to_line(frame))
    }

    pub fn write_line(&mut self, line: &str) -> Result<(), TransportError> {
        self.writer
            .write_all(line.as_bytes())
            .and_then(|_| self.writer.write_all(b"\n"))
            .and_then(|_| self.writer.flush())
            .map_err(|error| TransportError::Io(error.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn reads_frames_and_skips_blank_lines() {
        let input = b"{\"jsonrpc\":\"2.0\",\"method\":\"ping\"}\n\n{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n";
        let mut reader = LineReader::new(Cursor::new(input.to_vec()));
        assert!(matches!(
            reader.read_frame().unwrap(),
            Some(Frame::Notification { .. })
        ));
        assert!(matches!(
            reader.read_frame().unwrap(),
            Some(Frame::Response { .. })
        ));
        assert!(reader.read_frame().unwrap().is_none());
    }

    #[test]
    fn an_oversize_line_is_reported_and_the_next_frame_survives() {
        let mut input = vec![b'x'; MAX_LINE + 10];
        input.push(b'\n');
        input.extend_from_slice(b"{\"jsonrpc\":\"2.0\",\"method\":\"ping\"}\n");
        let mut reader = LineReader::new(Cursor::new(input));
        assert_eq!(reader.read_frame().unwrap_err(), TransportError::TooLarge);
        assert!(matches!(
            reader.read_frame().unwrap(),
            Some(Frame::Notification { .. })
        ));
    }
}

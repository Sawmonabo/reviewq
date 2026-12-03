//! Reading one JSON row with bounded names, strings and nesting.

use std::io::{self, Read, Write};

use struson::reader::{JsonReader, JsonStreamReader, ValueType};

use super::records::{StringSpan, Text, Window};
use crate::Error;

/// The longest ID a row field may hold.
pub const ID_BYTES: u64 = 512;
const NAME_BYTES: usize = 6 * 256;
const MAX_NESTING: usize = 128;

/// Rejects names before the JSON parser has to allocate them. JSON syntax and
/// decoded strings still belong to Struson.
pub struct NameBudget<R> {
    inner: R,
    stack: Vec<Scope>,
    string: Option<StringState>,
}

impl<R: Read> NameBudget<R> {
    pub fn new(inner: R) -> Self {
        Self {
            inner,
            stack: Vec::new(),
            string: None,
        }
    }

    fn check(&mut self, byte: u8) -> io::Result<()> {
        if let Some(string) = &mut self.string {
            if byte == b'"' && !string.escaped {
                self.string = None;
            } else {
                if let Some(length) = &mut string.name_bytes {
                    *length += 1;
                    if *length > NAME_BYTES {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "Field name exceeds its limit.",
                        ));
                    }
                }
                string.escaped = byte == b'\\' && !string.escaped;
            }
            return Ok(());
        }
        match byte {
            b'"' => {
                self.string = Some(StringState {
                    name_bytes: matches!(
                        self.stack.last(),
                        Some(Scope::Object { expects_name: true })
                    )
                    .then_some(0),
                    escaped: false,
                })
            }
            b'{' => self.stack.push(Scope::Object { expects_name: true }),
            b'[' => self.stack.push(Scope::Array),
            b'}' | b']' => {
                self.stack.pop();
            }
            b':' | b',' => {
                if let Some(Scope::Object { expects_name }) = self.stack.last_mut() {
                    *expects_name = byte == b',';
                }
            }
            _ => {}
        }
        if self.stack.len() > MAX_NESTING {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Record nesting exceeds its limit.",
            ));
        }
        Ok(())
    }
}

impl<R: Read> Read for NameBudget<R> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        let written = self.inner.read(output)?;
        for byte in &output[..written] {
            self.check(*byte)?;
        }
        Ok(written)
    }
}

enum Scope {
    Object { expects_name: bool },
    Array,
}

struct StringState {
    name_bytes: Option<usize>,
    escaped: bool,
}

pub fn display_id(value: &str) -> bool {
    !value.is_empty() && value.len() <= 128 && !value.chars().any(char::is_control)
}

pub fn capture<R: Read>(
    reader: &mut JsonStreamReader<R>,
    window: Window,
    origin: u64,
    mut output: Option<&mut dyn Write>,
) -> Result<Text, Error> {
    reader.peek().map_err(invalid)?;
    let quoted_start = reader.current_position(false).data_pos;
    let mut stream = reader.next_string_reader().map_err(invalid)?;
    let mut result = Text::default();
    let mut buffer = [0; 16 * 1024];
    let wanted_end = window
        .start
        .checked_add(window.limit as u64)
        .ok_or(Error::InvalidRequest)?;
    loop {
        let size = stream.read(&mut buffer).map_err(invalid)?;
        if size == 0 {
            break;
        }
        if let Some(output) = output.as_mut() {
            output.write_all(&buffer[..size]).map_err(invalid)?;
        }
        let first = origin
            .checked_add(result.bytes)
            .ok_or(Error::PayloadTooLarge)?;
        let end = first
            .checked_add(size as u64)
            .ok_or(Error::PayloadTooLarge)?;
        let low = window.start.max(first);
        let high = wanted_end.min(end);
        if low < high {
            result
                .picked
                .extend_from_slice(&buffer[(low - first) as usize..(high - first) as usize]);
        }
        result.bytes += size as u64;
    }
    drop(stream);
    if let (Some(start), Some(end)) = (quoted_start, reader.current_position(false).data_pos) {
        result.string_span = Some(StringSpan {
            span: start..end,
            string: true,
        });
    }
    Ok(result)
}

pub fn string<R: Read>(
    reader: &mut JsonStreamReader<R>,
    limit: u64,
) -> Result<Option<String>, Error> {
    if reader.peek().map_err(invalid)? != ValueType::String {
        reader.skip_value().map_err(invalid)?;
        return Ok(None);
    }
    let mut bytes = Vec::new();
    reader
        .next_string_reader()
        .map_err(invalid)?
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(invalid)?;
    if bytes.len() as u64 > limit {
        return Err(Error::Unavailable);
    }
    String::from_utf8(bytes).map(Some).map_err(invalid)
}

/// A string value of at most `limit` bytes, or `None` for a longer string or another value,
/// which is passed over; only a row that is not JSON fails.
pub fn bounded<R: Read>(
    reader: &mut JsonStreamReader<R>,
    limit: u64,
) -> Result<Option<String>, Error> {
    if reader.peek().map_err(invalid)? != ValueType::String {
        reader.skip_value().map_err(invalid)?;
        return Ok(None);
    }
    let mut bytes = Vec::new();
    let mut stream = reader.next_string_reader().map_err(invalid)?;
    (&mut stream)
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(invalid)?;
    if bytes.len() as u64 > limit {
        io::copy(&mut stream, &mut io::sink()).map_err(invalid)?;
        return Ok(None);
    }
    drop(stream);
    Ok(String::from_utf8(bytes).ok())
}

pub fn object<R: Read>(
    reader: &mut JsonStreamReader<R>,
    mut field: impl FnMut(&str, &mut JsonStreamReader<R>) -> Result<(), Error>,
) -> Result<(), Error> {
    reader.begin_object().map_err(invalid)?;
    let mut count = 0;
    let mut seen = std::collections::HashSet::new();
    while reader.has_next().map_err(invalid)? {
        let name = reader.next_name_owned().map_err(invalid)?;
        if !seen.insert(name.clone()) {
            return Err(Error::Unavailable);
        }
        count += 1;
        if name.len() > 256 || count > 256 {
            return Err(Error::Unavailable);
        }
        field(&name, reader)?;
    }
    reader.end_object().map_err(invalid)
}

pub fn date(raw: Option<String>) -> Option<i64> {
    raw?.parse::<jiff::Timestamp>()
        .ok()
        .map(|stamp| stamp.as_millisecond())
}

pub fn invalid<T>(_: T) -> Error {
    Error::Unavailable
}

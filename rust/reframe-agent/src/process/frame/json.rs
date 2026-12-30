//! Strict JSON over a spool with bounded memory: one pass validates a document, and values are ranges of it.
//! Nothing the size of the message is ever built, neither a tree nor a decoded string.
use super::{storage_error, Spool, SpoolReader, CHUNK};
use crate::process::rpc::{rpc_checkpoint, RpcError};
use base64::engine::general_purpose::{GeneralPurpose, STANDARD};
use base64::read::DecoderReader;
use serde_json::Value;
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

type Result<T> = std::result::Result<T, RpcError>;

/// Same nesting as serde_json accepts, which parses the small values taken out of a document.
const DEPTH: usize = 127;
/// For a value that is needed as a tree or a scalar, such as the schema of a tool. Everything that is only stored,
/// shown or skipped is a range without a limit.
pub(crate) const ITEM_LIMIT: u64 = 4 * 1024 * 1024;
/// Smallest part a string reader hands on, so that a run of escapes is not copied one by one.
const PART: usize = 4096;

/// Checked before every chunk read from a spool. A saved result is read without the deadline of its request.
#[derive(Clone, Copy)]
pub(crate) struct Watch<'a> {
    pub cancel: &'a AtomicBool,
    pub until: Option<Instant>,
}

impl Watch<'_> {
    pub(crate) fn check(self) -> Result<()> {
        match self.until {
            Some(until) => rpc_checkpoint(self.cancel, until),
            None if self.cancel.load(Ordering::Relaxed) => Err(RpcError::Cancelled),
            None => Ok(()),
        }
    }
}

fn malformed<T>() -> Result<T> {
    Err(RpcError::MalformedFrame("invalid MCP JSON".into()))
}

struct Cursor<'a> {
    spool: Spool,
    watch: Option<Watch<'a>>,
    buffer: Vec<u8>,
    at: usize,
    filled: usize,
    /// Spool offset of the first byte that is not in the buffer yet.
    next: u64,
    end: u64,
}

impl<'a> Cursor<'a> {
    fn new(spool: &Spool, start: u64, end: u64, watch: Option<Watch<'a>>) -> Self {
        let size = usize::try_from(end - start).map_or(CHUNK, |size| size.min(CHUNK));
        Self {
            spool: spool.clone(),
            watch,
            buffer: vec![0; size],
            at: 0,
            filled: 0,
            next: start,
            end,
        }
    }

    fn offset(&self) -> u64 {
        self.next - (self.filled - self.at) as u64
    }

    /// Adds bytes behind the unread ones. False at the end of the range.
    fn fill(&mut self) -> Result<bool> {
        self.buffer.copy_within(self.at..self.filled, 0);
        self.filled -= self.at;
        self.at = 0;
        let room = self.buffer.len() - self.filled;
        let want = usize::try_from(self.end - self.next).map_or(room, |left| left.min(room));
        if want == 0 {
            return Ok(false);
        }
        if let Some(watch) = self.watch {
            watch.check()?;
        }
        let target = &mut self.buffer[self.filled..self.filled + want];
        let count = self.spool.read_at(target, self.next).map_err(storage_error)?;
        if count == 0 {
            return Err(storage_error("unexpected end"));
        }
        self.filled += count;
        self.next += count as u64;
        Ok(true)
    }

    fn peek(&mut self) -> Result<Option<u8>> {
        if self.at == self.filled && !self.fill()? {
            return Ok(None);
        }
        Ok(Some(self.buffer[self.at]))
    }

    fn take(&mut self) -> Result<u8> {
        let Some(byte) = self.peek()? else {
            return malformed();
        };
        self.at += 1;
        Ok(byte)
    }

    fn space(&mut self) -> Result<()> {
        while matches!(self.peek()?, Some(b' ' | b'\n' | b'\r' | b'\t')) {
            self.at += 1;
        }
        Ok(())
    }

    /// Decodes the next part of a string after its opening quote. False once the closing quote is consumed.
    fn piece(&mut self, out: &mut Vec<u8>) -> Result<bool> {
        self.peek()?;
        let run = &self.buffer[self.at..self.filled];
        let special = run.iter().position(|b| matches!(b, b'"' | b'\\' | 0..=0x1f));
        let run = &run[..special.unwrap_or(run.len())];
        if run.is_empty() {
            return match self.take()? {
                b'"' => Ok(false),
                b'\\' => self.escape(out).map(|()| true),
                _ => malformed(),
            };
        }
        let valid = match std::str::from_utf8(run) {
            Ok(_) => run.len(),
            // A character cut by the end of the buffer.
            Err(e) if e.error_len().is_none() && special.is_none() => e.valid_up_to(),
            Err(_) => return malformed(),
        };
        out.extend_from_slice(&run[..valid]);
        self.at += valid;
        if valid == 0 && !self.fill()? {
            return malformed();
        }
        Ok(true)
    }

    /// Several pieces at once. False after the closing quote; `out` may still have received the last part.
    fn part(&mut self, out: &mut Vec<u8>) -> Result<bool> {
        while out.len() < PART {
            if !self.piece(out)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Writes a string after its opening quote, escaped as `JSON.stringify` does.
    fn quote(&mut self, out: &mut impl Write) -> Result<()> {
        let (mut part, mut more) = (Vec::new(), true);
        out.write_all(b"\"").map_err(storage_error)?;
        while more {
            more = self.part(&mut part)?;
            let text = std::str::from_utf8(&part).or_else(|_| malformed())?;
            let quoted = Value::from(text).to_string();
            out.write_all(&quoted.as_bytes()[1..quoted.len() - 1])
                .map_err(storage_error)?;
            part.clear();
        }
        out.write_all(b"\"").map_err(storage_error)
    }

    /// Writes the rest of a validated range without the space between its tokens.
    fn compact(&mut self, out: &mut impl Write) -> Result<()> {
        loop {
            self.space()?;
            match self.peek()? {
                None => return Ok(()),
                Some(b'"') => {
                    self.at += 1;
                    self.quote(out)?;
                }
                Some(_) => {
                    let run = &self.buffer[self.at..self.filled];
                    let end = run
                        .iter()
                        .position(|b| matches!(b, b'"' | b' ' | b'\n' | b'\r' | b'\t'))
                        .unwrap_or(run.len());
                    out.write_all(&run[..end]).map_err(storage_error)?;
                    self.at += end;
                }
            }
        }
    }

    fn escape(&mut self, out: &mut Vec<u8>) -> Result<()> {
        out.push(match self.take()? {
            byte @ (b'"' | b'\\' | b'/') => byte,
            b'b' => 0x08,
            b'f' => 0x0c,
            b'n' => b'\n',
            b'r' => b'\r',
            b't' => b'\t',
            b'u' => {
                let mut code = self.hex()?;
                if (0xD800..0xDC00).contains(&code) {
                    if self.take()? != b'\\' || self.take()? != b'u' {
                        return malformed();
                    }
                    let low = self.hex()?;
                    if !(0xDC00..0xE000).contains(&low) {
                        return malformed();
                    }
                    code = 0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00);
                }
                // The second half of a pair on its own is not a character either.
                let Some(c) = char::from_u32(code) else {
                    return malformed();
                };
                out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
                return Ok(());
            }
            _ => return malformed(),
        });
        Ok(())
    }

    fn hex(&mut self) -> Result<u32> {
        let mut code = 0;
        for _ in 0..4 {
            let Some(digit) = char::from(self.take()?).to_digit(16) else {
                return malformed();
            };
            code = code * 16 + digit;
        }
        Ok(code)
    }

    /// A key compares like its decoded text. Only the start of a long one is kept, which matches no known key.
    fn key(&mut self) -> Result<Vec<u8>> {
        let (mut key, mut piece) = (Vec::new(), Vec::new());
        while self.piece(&mut piece)? {
            if key.len() < 64 {
                key.extend_from_slice(&piece);
            }
            piece.clear();
        }
        Ok(key)
    }

    fn digits(&mut self) -> Result<()> {
        if !self.take()?.is_ascii_digit() {
            return malformed();
        }
        while self.peek()?.is_some_and(|b| b.is_ascii_digit()) {
            self.at += 1;
        }
        Ok(())
    }

    fn number(&mut self) -> Result<()> {
        if self.peek()? == Some(b'-') {
            self.at += 1;
        }
        if self.peek()? == Some(b'0') {
            self.at += 1;
        } else {
            self.digits()?;
        }
        if self.peek()? == Some(b'.') {
            self.at += 1;
            self.digits()?;
        }
        if matches!(self.peek()?, Some(b'e' | b'E')) {
            self.at += 1;
            if matches!(self.peek()?, Some(b'+' | b'-')) {
                self.at += 1;
            }
            self.digits()?;
        }
        Ok(())
    }

    /// Validates one value and moves behind it.
    fn skip(&mut self, depth: usize) -> Result<()> {
        let literal: &[u8] = match self.peek()? {
            Some(b'{') => return self.object(depth, [""; 0]).map(|_| ()),
            Some(b'[') => return self.array(depth),
            Some(b'-' | b'0'..=b'9') => return self.number(),
            Some(b'"') => {
                self.at += 1;
                let mut piece = Vec::new();
                while self.piece(&mut piece)? {
                    piece.clear();
                }
                return Ok(());
            }
            Some(b't') => b"true",
            Some(b'f') => b"false",
            Some(b'n') => b"null",
            _ => return malformed(),
        };
        for expected in literal {
            if self.take()? != *expected {
                return malformed();
            }
        }
        Ok(())
    }

    fn array(&mut self, depth: usize) -> Result<()> {
        if depth >= DEPTH {
            return malformed();
        }
        self.at += 1;
        self.space()?;
        if self.peek()? == Some(b']') {
            self.at += 1;
            return Ok(());
        }
        loop {
            self.space()?;
            self.skip(depth + 1)?;
            self.space()?;
            match self.take()? {
                b',' => {}
                b']' => return Ok(()),
                _ => return malformed(),
            }
        }
    }

    /// Validates an object and returns the ranges of the wanted fields. The last of equal keys counts.
    fn object<const N: usize>(&mut self, depth: usize, keys: [&str; N]) -> Result<[Option<Json>; N]> {
        let mut found = std::array::from_fn(|_| None);
        if depth >= DEPTH {
            return malformed();
        }
        // Taken, not skipped: `Json::fields` starts here with a cursor that has not read anything yet.
        if self.take()? != b'{' {
            return malformed();
        }
        self.space()?;
        if self.peek()? == Some(b'}') {
            self.at += 1;
            return Ok(found);
        }
        loop {
            self.space()?;
            if self.take()? != b'"' {
                return malformed();
            }
            let key = self.key()?;
            self.space()?;
            if self.take()? != b':' {
                return malformed();
            }
            let value = self.value(depth + 1)?;
            if let Some(index) = keys.iter().position(|wanted| wanted.as_bytes() == key) {
                found[index] = Some(value);
            }
            self.space()?;
            match self.take()? {
                b',' => {}
                b'}' => return Ok(found),
                _ => return malformed(),
            }
        }
    }

    fn value(&mut self, depth: usize) -> Result<Json> {
        self.space()?;
        let start = self.offset();
        let Some(first) = self.peek()? else {
            return malformed();
        };
        self.skip(depth)?;
        Ok(Json {
            spool: self.spool.clone(),
            start,
            end: self.offset(),
            first,
        })
    }
}

/// One validated value inside a spool. Cheap to clone; keeps the whole message alive.
#[derive(Clone, Debug)]
pub(crate) struct Json {
    spool: Spool,
    start: u64,
    end: u64,
    first: u8,
}

impl Json {
    /// Validates the complete document and returns the wanted fields, none if it is not an object.
    pub(crate) fn document<const N: usize>(spool: &Spool, keys: [&str; N], watch: Watch) -> Result<[Option<Json>; N]> {
        let mut cursor = Cursor::new(spool, 0, spool.len(), Some(watch));
        cursor.space()?;
        let found = if cursor.peek()? == Some(b'{') {
            cursor.object(0, keys)?
        } else {
            cursor.skip(0)?;
            std::array::from_fn(|_| None)
        };
        cursor.space()?;
        if cursor.peek()?.is_some() {
            return malformed();
        }
        Ok(found)
    }

    fn cursor<'a>(&self, watch: Option<Watch<'a>>) -> Cursor<'a> {
        Cursor::new(&self.spool, self.start, self.end, watch)
    }

    pub(crate) fn is_object(&self) -> bool {
        self.first == b'{'
    }

    pub(crate) fn is_array(&self) -> bool {
        self.first == b'['
    }

    pub(crate) fn is_null(&self) -> bool {
        self.first == b'n'
    }

    pub(crate) fn boolean(&self) -> Option<bool> {
        match self.first {
            b't' => Some(true),
            b'f' => Some(false),
            _ => None,
        }
    }

    /// The JSON text exactly as the server wrote it.
    pub(crate) fn reader(&self) -> io::Take<SpoolReader> {
        let mut reader = self.spool.reader();
        reader.at = self.start;
        reader.take(self.end - self.start)
    }

    /// The value as `JSON.stringify` lays it out, on one line, for a value of any size and type. Numbers and equal
    /// keys stay as the server wrote them.
    pub(crate) fn write_json(&self, out: &mut impl Write, watch: Watch) -> Result<()> {
        self.cursor(Some(watch)).compact(out)
    }

    /// Like `Value::get` for several keys at once: a value that is no object has none of them.
    pub(crate) fn fields<const N: usize>(&self, keys: [&str; N], watch: Watch) -> Result<[Option<Json>; N]> {
        if !self.is_object() {
            return Ok(std::array::from_fn(|_| None));
        }
        self.cursor(Some(watch)).object(0, keys)
    }

    /// The elements in order, one range at a time. Nothing for a value that is no array.
    pub(crate) fn items<'a>(&self, watch: Watch<'a>) -> Items<'a> {
        Items {
            cursor: self.cursor(Some(watch)),
            state: if self.is_array() { State::Start } else { State::Done },
        }
    }

    /// A small value as a tree. Refused before anything is read if its text is longer than `limit`.
    pub(crate) fn value(&self, limit: u64) -> Result<Value> {
        let size = self.end - self.start;
        if size > limit {
            return Err(RpcError::Oversized(format!("MCP metadata exceeds {limit} bytes")));
        }
        let mut bytes = Vec::new();
        self.reader().read_to_end(&mut bytes).map_err(storage_error)?;
        serde_json::from_slice(&bytes).or_else(|_| malformed())
    }

    pub(crate) fn text(&self) -> Option<JsonText> {
        (self.first == b'"').then(|| JsonText(self.clone()))
    }
}

enum State {
    /// Separated by line ends instead, without brackets.
    Lines,
    Start,
    More,
    Done,
}

pub(crate) struct Items<'a> {
    cursor: Cursor<'a>,
    state: State,
}

impl<'a> Items<'a> {
    /// One value per line of a spool this client wrote.
    pub(crate) fn lines(spool: &Spool, watch: Watch<'a>) -> Self {
        Items {
            cursor: Cursor::new(spool, 0, spool.len(), Some(watch)),
            state: State::Lines,
        }
    }

    fn advance(&mut self) -> Result<Option<Json>> {
        match self.state {
            State::Done => return Ok(None),
            State::Lines => {
                self.cursor.space()?;
                if self.cursor.peek()?.is_none() {
                    return Ok(None);
                }
                return self.cursor.value(0).map(Some);
            }
            State::More => {}
            State::Start => {
                self.cursor.take()?;
                self.cursor.space()?;
                if self.cursor.peek()? == Some(b']') {
                    return Ok(None);
                }
            }
        }
        let item = self.cursor.value(0)?;
        self.cursor.space()?;
        self.state = match self.cursor.take()? {
            b',' => State::More,
            b']' => State::Done,
            _ => return malformed(),
        };
        Ok(Some(item))
    }
}

impl Iterator for Items<'_> {
    type Item = Result<Json>;

    /// Ends after an error.
    fn next(&mut self) -> Option<Self::Item> {
        let item = self.advance();
        if !matches!(item, Ok(Some(_))) {
            self.state = State::Done;
        }
        item.transpose()
    }
}

/// A string of any length. Every reader starts at its beginning and decodes escapes as it goes.
#[derive(Clone, Debug)]
pub(crate) struct JsonText(Json);

impl JsonText {
    fn cursor<'a>(&self, watch: Option<Watch<'a>>) -> Cursor<'a> {
        Cursor::new(&self.0.spool, self.0.start + 1, self.0.end, watch)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.end - self.0.start == 2
    }

    /// At most `limit` decoded bytes from the start, cut between characters, and whether that is everything.
    pub(crate) fn prefix(&self, limit: u64) -> Result<(String, bool)> {
        let mut bytes = Vec::new();
        self.reader()
            .take(limit + 1)
            .read_to_end(&mut bytes)
            .map_err(storage_error)?;
        let complete = bytes.len() as u64 <= limit;
        if !complete {
            bytes.pop();
        }
        // The text is valid, so an error is a character cut by the limit.
        let valid = std::str::from_utf8(&bytes).map_or_else(|e| e.valid_up_to(), str::len);
        bytes.truncate(valid);
        let text = String::from_utf8(bytes).or_else(|_| malformed())?;
        Ok((text, complete))
    }

    /// The decoded UTF-8 bytes.
    pub(crate) fn reader(&self) -> TextReader {
        TextReader {
            cursor: self.cursor(None),
            part: Vec::new(),
            at: 0,
            more: true,
        }
    }

    /// For text the caller has room for. `limit` counts decoded bytes.
    pub(crate) fn within(&self, limit: u64) -> Result<String> {
        let mut text = String::new();
        match self.reader().take(limit + 1).read_to_string(&mut text) {
            Ok(count) if count as u64 <= limit => Ok(text),
            // The text itself is valid, so invalid data is a character cut by the limit.
            Err(e) if e.kind() != io::ErrorKind::InvalidData => Err(storage_error(e)),
            _ => Err(RpcError::Oversized(format!("MCP text exceeds {limit} bytes"))),
        }
    }

    /// Writes the string with its quotes, escaped as `JSON.stringify` does whatever escapes the server chose.
    pub(crate) fn write_json(&self, out: &mut impl Write, watch: Watch) -> Result<()> {
        self.cursor(Some(watch)).quote(out)
    }
}

fn read_error(error: RpcError) -> io::Error {
    io::Error::other(error.into_string())
}

pub(crate) struct TextReader {
    cursor: Cursor<'static>,
    part: Vec<u8>,
    at: usize,
    more: bool,
}

impl Read for TextReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.at == self.part.len() && self.more {
            self.part.clear();
            self.at = 0;
            self.more = self.cursor.part(&mut self.part).map_err(read_error)?;
        }
        let count = buffer.len().min(self.part.len() - self.at);
        buffer[..count].copy_from_slice(&self.part[self.at..self.at + count]);
        self.at += count;
        Ok(count)
    }
}

/// Base64 content of any length. The decoded bytes exist only in the reader's buffers.
#[derive(Clone, Debug)]
pub(crate) struct JsonBlob(JsonText);

pub(crate) type BlobReader = DecoderReader<'static, GeneralPurpose, TextReader>;

impl JsonBlob {
    pub(crate) fn new(encoded: JsonText) -> Self {
        Self(encoded)
    }

    /// The decoded bytes, for `resource_store::save_stream`.
    pub(crate) fn reader(&self) -> BlobReader {
        DecoderReader::new(self.0.reader(), &STANDARD)
    }

    /// Decodes everything once without keeping it, so that nothing invalid is published. Returns the decoded size.
    pub(crate) fn verify(&self, watch: Watch) -> Result<u64> {
        let (mut reader, mut buffer, mut size) = (self.reader(), vec![0; CHUNK], 0);
        loop {
            watch.check()?;
            // The decoder returns up to 768 bytes at a time, so check the clock less often.
            for _ in 0..256 {
                match reader.read(&mut buffer) {
                    Ok(0) => return Ok(size),
                    Ok(count) => size += count as u64,
                    Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                        return Err(RpcError::Invalid("Invalid base64 in MCP content".into()));
                    }
                    Err(e) => return Err(storage_error(e)),
                }
            }
        }
    }
}

//! Protobuf decoding and incremental scanning for agy Gemini conversation databases (U3).

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::store::{slice_key, Bucket, SliceKey};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GeminiDbError {
    /// Database is locked or busy; retry next time without advancing cursors.
    Busy,
    Other(String),
}

/// Abstract read-only SQLite access so `reframe-transcripts` stays free of unsafe code and testable without DLLs.
pub trait GeminiDbReader: Send + Sync {
    /// Reads `steps` in descending `idx` order first (stopping early when `on_step` returns `false`), then if
    /// `need_gen_meta()` is true, reads `gen_metadata` in descending `idx` order (at most 200 rows, stopping early
    /// when `on_gen_meta` returns `false`).
    fn read_db(
        &self,
        path: &Path,
        on_step: &mut dyn FnMut(i64, &[u8]) -> bool,
        need_gen_meta: &mut dyn FnMut() -> bool,
        on_gen_meta: &mut dyn FnMut(&[u8]) -> bool,
    ) -> Result<(), GeminiDbError>;
}

/// No-op reader used when no SQLite backend is wired.
pub struct NullGeminiDbReader;

impl GeminiDbReader for NullGeminiDbReader {
    fn read_db(
        &self,
        _path: &Path,
        _on_step: &mut dyn FnMut(i64, &[u8]) -> bool,
        _need_gen_meta: &mut dyn FnMut() -> bool,
        _on_gen_meta: &mut dyn FnMut(&[u8]) -> bool,
    ) -> Result<(), GeminiDbError> {
        Ok(())
    }
}

/// Result of scanning one Gemini `.db` file back to `cutoff_sec`.
#[derive(Debug, Default)]
pub struct GeminiScan {
    pub buckets: BTreeMap<SliceKey, BTreeMap<String, Bucket>>,
    pub newest_hour: Option<i64>,
    pub newest_idx: Option<i64>,
}

/// Reads `steps` (newest `idx` first) from `path` until timestamps fall before `cutoff_sec`, then reads
/// `gen_metadata` (newest `idx` first, at most 200 rows) only until every model number seen in the steps is resolved.
pub fn scan_gemini_db(
    path: &Path,
    reader: &dyn GeminiDbReader,
    cutoff_sec: i64,
    resets: &[i64],
) -> Result<GeminiScan, GeminiDbError> {
    let mut models: BTreeMap<u64, String> = BTreeMap::new();
    let mut raw_steps: Vec<(i64, StepInfo)> = Vec::new();
    let needed: RefCell<BTreeSet<u64>> = RefCell::new(BTreeSet::new());
    let mut gen_rows_read = 0usize;
    reader.read_db(
        path,
        &mut |idx, blob| {
            let Some(step) = parse_step_metadata(blob) else {
                return true;
            };
            if step.timestamp_sec < cutoff_sec {
                return false;
            }
            {
                let mut set = needed.borrow_mut();
                for u in &step.usages {
                    set.insert(u.model_num);
                }
            }
            raw_steps.push((idx, step));
            true
        },
        &mut || !needed.borrow().is_empty(),
        &mut |blob| {
            gen_rows_read += 1;
            parse_gen_metadata(blob, &mut models);
            gen_rows_read < 200 && needed.borrow().iter().any(|num| !models.contains_key(num))
        },
    )?;
    let mut scan = GeminiScan::default();
    for (idx, step) in raw_steps {
        if scan.newest_idx.is_none_or(|prev| idx > prev) {
            scan.newest_idx = Some(idx);
        }
        let hour = step.timestamp_sec.div_euclid(3600) * 3600;
        if scan.newest_hour.is_none_or(|prev| hour > prev) {
            scan.newest_hour = Some(hour);
        }
        let key = slice_key(step.timestamp_sec, resets);
        for usage in step.usages {
            let model = models
                .get(&usage.model_num)
                .cloned()
                .unwrap_or_else(|| format!("model-{}", usage.model_num));
            if model.is_empty() || model.starts_with('<') {
                continue;
            }
            let bucket = scan.buckets.entry(key).or_default().entry(model).or_default();
            bucket.requests += 1;
            bucket.input += usage.input;
            bucket.cached += usage.cached;
            bucket.output += usage.output;
        }
    }
    Ok(scan)
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct StepUsage {
    pub model_num: u64,
    pub input: u64,
    pub output: u64,
    pub cached: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct StepInfo {
    pub timestamp_sec: i64,
    pub usages: Vec<StepUsage>,
}

/// Parses `gen_metadata.data` protobuf: field 1 is a submessage containing 1.4.1 (model number) and 1.19 (model name).
pub(crate) fn parse_gen_metadata(bytes: &[u8], out: &mut BTreeMap<u64, String>) {
    for (field, value) in ProtoIter::new(bytes) {
        if field == 1 {
            if let ProtoValue::Bytes(sub) = value {
                let mut model_num: Option<u64> = None;
                let mut model_name: Option<String> = None;
                for (f2, v2) in ProtoIter::new(sub) {
                    match (f2, v2) {
                        (4, ProtoValue::Bytes(f4)) => {
                            for (f3, v3) in ProtoIter::new(f4) {
                                if f3 == 1 {
                                    if let ProtoValue::Varint(n) = v3 {
                                        model_num = Some(n);
                                    }
                                }
                            }
                        }
                        (19, ProtoValue::Bytes(name_bytes)) => {
                            if let Ok(name) = std::str::from_utf8(name_bytes) {
                                if !name.is_empty() {
                                    model_name = Some(name.to_owned());
                                }
                            }
                        }
                        _ => {}
                    }
                }
                if let (Some(num), Some(name)) = (model_num, model_name) {
                    out.insert(num, name);
                }
            }
        }
    }
}

/// Parses `steps.metadata` protobuf: field 1.1 is unix seconds; field 9 is request usage (9.1 model number,
/// 9.2 new input, 9.3 output, 9.5 cached input). A step without field 9 has empty `usages`.
pub(crate) fn parse_step_metadata(bytes: &[u8]) -> Option<StepInfo> {
    let mut timestamp_sec: Option<i64> = None;
    let mut usages = Vec::new();
    for (field, value) in ProtoIter::new(bytes) {
        match (field, value) {
            (1, ProtoValue::Bytes(ts_bytes)) => {
                for (f2, v2) in ProtoIter::new(ts_bytes) {
                    if f2 == 1 {
                        if let ProtoValue::Varint(sec) = v2 {
                            timestamp_sec = Some(sec as i64);
                        }
                    }
                }
            }
            (9, ProtoValue::Bytes(u_bytes)) => {
                let mut usage = StepUsage::default();
                for (f2, v2) in ProtoIter::new(u_bytes) {
                    if let ProtoValue::Varint(n) = v2 {
                        match f2 {
                            1 => usage.model_num = n,
                            2 => usage.input = n,
                            3 => usage.output = n,
                            5 => usage.cached = n,
                            _ => {}
                        }
                    }
                }
                usages.push(usage);
            }
            _ => {}
        }
    }
    let timestamp_sec = timestamp_sec.filter(|&t| t > 0)?;
    Some(StepInfo { timestamp_sec, usages })
}

enum ProtoValue<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
    Other,
}

struct ProtoIter<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> ProtoIter<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn read_varint(&mut self) -> Option<u64> {
        let mut out = 0u64;
        let mut shift = 0u32;
        while self.pos < self.buf.len() && shift < 64 {
            let b = self.buf[self.pos];
            self.pos += 1;
            out |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Some(out);
            }
            shift += 7;
        }
        None
    }
}

impl<'a> Iterator for ProtoIter<'a> {
    type Item = (u32, ProtoValue<'a>);

    fn next(&mut self) -> Option<Self::Item> {
        if self.pos >= self.buf.len() {
            return None;
        }
        let tag = self.read_varint()?;
        let field = (tag >> 3) as u32;
        let wire = (tag & 0x07) as u8;
        let value = match wire {
            0 => ProtoValue::Varint(self.read_varint()?),
            1 => {
                if self.pos + 8 > self.buf.len() {
                    return None;
                }
                self.pos += 8;
                ProtoValue::Other
            }
            2 => {
                let len = self.read_varint()? as usize;
                let end = self.pos.checked_add(len)?;
                if end > self.buf.len() {
                    return None;
                }
                let slice = &self.buf[self.pos..end];
                self.pos = end;
                ProtoValue::Bytes(slice)
            }
            5 => {
                if self.pos + 4 > self.buf.len() {
                    return None;
                }
                self.pos += 4;
                ProtoValue::Other
            }
            _ => return None,
        };
        Some((field, value))
    }
}

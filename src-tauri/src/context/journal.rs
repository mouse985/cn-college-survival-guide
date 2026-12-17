use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::context::budget::estimate_content_tokens;
use crate::context::entry::{Content, Entry, EntryId};
use crate::context::fold::{FoldGroup, FoldId};
use crate::context::ContextError;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExpireMode {
    KeepRaw,
    Purge,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ContextOp {
    Append { entry: Entry },
    UpdateNote { slot: String, text: String },
    Fold { group: FoldGroup },
    Restore { group: FoldId },
    Expire {
        entries: Vec<EntryId>,
        mode: ExpireMode,
    },
}

impl ContextOp {
    pub fn purge_targets(&self) -> Option<&[EntryId]> {
        match self {
            ContextOp::Expire { entries, mode } if *mode == ExpireMode::Purge => Some(entries),
            _ => None,
        }
    }
}

pub trait JournalStore: Send {
    fn append(&mut self, op: &ContextOp) -> Result<(), ContextError>;
    fn load(&self) -> Result<Vec<ContextOp>, ContextError>;
    fn redact(&mut self, _entries: &[EntryId]) -> Result<(), ContextError> {
        Ok(())
    }
    /// 压缩状态快照与 journal 同目录持久化；默认内存实现不落盘。
    fn load_compression_state(
        &self,
    ) -> Result<Option<crate::context::compress::CompressionState>, ContextError> {
        Ok(None)
    }
    fn save_compression_state(
        &mut self,
        _state: &crate::context::compress::CompressionState,
    ) -> Result<(), ContextError> {
        Ok(())
    }
    fn snapshot_path(&self) -> Option<PathBuf> {
        None
    }
}

#[derive(Default, Clone, Debug)]
pub struct MemoryJournal {
    ops: Vec<ContextOp>,
    compression_state: Option<crate::context::compress::CompressionState>,
}

impl MemoryJournal {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn ops(&self) -> &[ContextOp] {
        &self.ops
    }

    pub fn compression_state(&self) -> Option<&crate::context::compress::CompressionState> {
        self.compression_state.as_ref()
    }
}

impl JournalStore for MemoryJournal {
    fn append(&mut self, op: &ContextOp) -> Result<(), ContextError> {
        self.ops.push(op.clone());
        Ok(())
    }

    fn load(&self) -> Result<Vec<ContextOp>, ContextError> {
        Ok(self.ops.clone())
    }

    fn redact(&mut self, entries: &[EntryId]) -> Result<(), ContextError> {
        redact_ops(&mut self.ops, entries);
        if let Some(state) = &mut self.compression_state {
            redact_compression_state(state, entries);
        }
        Ok(())
    }

    fn load_compression_state(
        &self,
    ) -> Result<Option<crate::context::compress::CompressionState>, ContextError> {
        Ok(self.compression_state.clone())
    }

    fn save_compression_state(
        &mut self,
        state: &crate::context::compress::CompressionState,
    ) -> Result<(), ContextError> {
        self.compression_state = Some(state.clone());
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct JsonlJournal {
    path: PathBuf,
}

impl JsonlJournal {
    pub fn new(path: impl Into<PathBuf>) -> Result<Self, ContextError> {
        let path = path.into();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| ContextError::JournalIo(error.to_string()))?;
        }
        Ok(Self { path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn read_ops(&self) -> Result<Vec<ContextOp>, ContextError> {
        if !self.path.exists() {
            return Ok(Vec::new());
        }
        let raw = fs::read_to_string(&self.path)
            .map_err(|error| ContextError::JournalIo(error.to_string()))?;
        let mut ops = Vec::new();
        for line in raw.lines() {
            if line.trim().is_empty() {
                continue;
            }
            let op: ContextOp = serde_json::from_str(line)
                .map_err(|error| ContextError::JournalDecode(error.to_string()))?;
            ops.push(op);
        }
        Ok(ops)
    }

    fn write_ops(&self, ops: &[ContextOp]) -> Result<(), ContextError> {
        let mut raw = String::new();
        for op in ops {
            let line = serde_json::to_string(op)
                .map_err(|error| ContextError::JournalDecode(error.to_string()))?;
            raw.push_str(&line);
            raw.push('\n');
        }
        fs::write(&self.path, raw).map_err(|error| ContextError::JournalIo(error.to_string()))
    }
}

impl JournalStore for JsonlJournal {
    fn append(&mut self, op: &ContextOp) -> Result<(), ContextError> {
        let line = serde_json::to_string(op)
            .map_err(|error| ContextError::JournalDecode(error.to_string()))?;
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .map_err(|error| ContextError::JournalIo(error.to_string()))?;
        writeln!(file, "{line}").map_err(|error| ContextError::JournalIo(error.to_string()))?;
        file.flush()
            .map_err(|error| ContextError::JournalIo(error.to_string()))
    }

    fn load(&self) -> Result<Vec<ContextOp>, ContextError> {
        self.read_ops()
    }

    fn redact(&mut self, entries: &[EntryId]) -> Result<(), ContextError> {
        let mut ops = self.read_ops()?;
        redact_ops(&mut ops, entries);
        self.write_ops(&ops)?;
        if let Some(mut state) = self.load_compression_state()? {
            redact_compression_state(&mut state, entries);
            self.save_compression_state(&state)?;
        }
        Ok(())
    }

    fn load_compression_state(
        &self,
    ) -> Result<Option<crate::context::compress::CompressionState>, ContextError> {
        let path = self.snapshot_path().expect("jsonl snapshot path");
        if !path.exists() {
            return Ok(None);
        }
        let raw = fs::read_to_string(&path)
            .map_err(|error| ContextError::JournalIo(error.to_string()))?;
        let state = serde_json::from_str(&raw)
            .map_err(|error| ContextError::JournalDecode(error.to_string()))?;
        Ok(Some(state))
    }

    fn save_compression_state(
        &mut self,
        state: &crate::context::compress::CompressionState,
    ) -> Result<(), ContextError> {
        let path = self.snapshot_path().expect("jsonl snapshot path");
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| ContextError::JournalIo(error.to_string()))?;
        }
        let raw = serde_json::to_string_pretty(state)
            .map_err(|error| ContextError::JournalDecode(error.to_string()))?;
        let temp = path.with_extension("json.tmp");
        fs::write(&temp, raw).map_err(|error| ContextError::JournalIo(error.to_string()))?;
        fs::rename(&temp, &path).map_err(|error| ContextError::JournalIo(error.to_string()))?;
        Ok(())
    }

    fn snapshot_path(&self) -> Option<PathBuf> {
        Some(self.path.with_file_name("compression_state.json"))
    }
}

fn redact_ops(ops: &mut [ContextOp], entries: &[EntryId]) {
    for op in ops {
        match op {
            ContextOp::Append { entry } => {
                if entries.contains(&entry.id) {
                    entry.content = Content::Text("[purged]".to_string());
                    entry.tokens_est = estimate_content_tokens(&entry.content);
                }
            }
            _ => {}
        }
    }
}

fn redact_compression_state(
    state: &mut crate::context::compress::CompressionState,
    entries: &[EntryId],
) {
    let purged: std::collections::HashSet<&str> = entries.iter().map(|id| id.as_str()).collect();
    for block in &mut state.blocks {
        let touches = block
            .effective_message_ids
            .iter()
            .any(|id| purged.contains(id.as_str()));
        if touches {
            block.summary = "[purged]".to_string();
            block.previous_summary = None;
        }
    }
    for record in &mut state.absorb_records {
        let touches = record
            .message_id
            .as_ref()
            .map(|id| purged.contains(id.as_str()))
            .unwrap_or(false)
            || record
                .result_message_id
                .as_ref()
                .map(|id| purged.contains(id.as_str()))
                .unwrap_or(false);
        if touches {
            record.summary = "[purged]".to_string();
        }
    }
}

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::CodeModeError;

const MAX_RUN_ID_LEN: usize = 128;
/// Maximum number of distinct cached steps persisted per workflow run.
pub const MAX_WORKFLOW_STEPS: usize = 256;
/// Maximum serialized byte size of a single workflow step entry.
pub const MAX_ENTRY_BYTES: usize = 256 * 1024;
/// Maximum length of a workflow step key (in characters).
pub const MAX_KEY_LEN: usize = 256;
/// Maximum number of workflow runs retained in memory at once.
pub const MAX_CACHED_RUNS: usize = 128;

/// A single cached idempotent step entry recorded for a workflow run.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WorkflowEntry {
    pub key: String,
    pub input_sha256: String,
    pub value: Value,
    pub recorded_at_ms: u64,
}

#[derive(Debug)]
enum CacheBackend {
    Memory {
        runs: HashMap<String, HashMap<String, WorkflowEntry>>,
        order: VecDeque<String>,
    },
    Disk {
        dir: PathBuf,
        runs: HashMap<String, HashMap<String, WorkflowEntry>>,
        line_counts: HashMap<String, usize>,
        order: VecDeque<String>,
    },
}

fn touch_run_lru(
    runs: &mut HashMap<String, HashMap<String, WorkflowEntry>>,
    mut line_counts: Option<&mut HashMap<String, usize>>,
    order: &mut VecDeque<String>,
    run_id: &str,
) {
    if let Some(pos) = order.iter().position(|id| id == run_id) {
        order.remove(pos);
    }
    order.push_back(run_id.to_owned());
    while runs.len() > MAX_CACHED_RUNS {
        if let Some(oldest) = order.pop_front() {
            runs.remove(&oldest);
            if let Some(ref mut counts) = line_counts {
                counts.remove(&oldest);
            }
        } else {
            break;
        }
    }
}

/// Thread-safe cache for idempotent `pacific.workflow.step(key, input, fn)` calls.
///
/// Supports both ephemeral in-memory storage and durable per-run JSONL files
/// written incrementally in append mode.
#[derive(Clone, Debug)]
pub struct WorkflowCache {
    inner: Arc<Mutex<CacheBackend>>,
}

impl Default for WorkflowCache {
    fn default() -> Self {
        Self::in_memory()
    }
}

impl WorkflowCache {
    /// Creates an ephemeral in-memory workflow cache.
    pub fn in_memory() -> Self {
        Self {
            inner: Arc::new(Mutex::new(CacheBackend::Memory {
                runs: HashMap::new(),
                order: VecDeque::new(),
            })),
        }
    }

    /// Opens or creates a durable workflow cache directory.
    ///
    /// Each `run_id` is persisted to `<dir>/<run_id>.jsonl` using append-mode writes.
    pub fn open(dir: &Path) -> Result<Self, CodeModeError> {
        #[cfg(unix)]
        {
            use std::fs::DirBuilder;
            use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
            DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)
                .map_err(|e| {
                    CodeModeError::Io(format!(
                        "failed to create workflow cache dir {}: {e}",
                        dir.display()
                    ))
                })?;
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(|e| {
                CodeModeError::Io(format!(
                    "failed to tighten workflow cache dir permissions {}: {e}",
                    dir.display()
                ))
            })?;
        }
        #[cfg(not(unix))]
        {
            fs::create_dir_all(dir).map_err(|e| {
                CodeModeError::Io(format!(
                    "failed to create workflow cache dir {}: {e}",
                    dir.display()
                ))
            })?;
        }
        Ok(Self {
            inner: Arc::new(Mutex::new(CacheBackend::Disk {
                dir: dir.to_path_buf(),
                runs: HashMap::new(),
                line_counts: HashMap::new(),
                order: VecDeque::new(),
            })),
        })
    }

    /// Looks up a cached step value for `(run_id, key)` whose canonical input hash
    /// matches `input_sha256`.
    pub fn lookup(
        &self,
        run_id: &str,
        key: &str,
        input_sha256: &str,
    ) -> Result<Option<Value>, CodeModeError> {
        validate_run_id(run_id)?;
        validate_step_key(key)?;
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| CodeModeError::Runtime("workflow cache mutex poisoned".into()))?;
        let map = match &mut *guard {
            CacheBackend::Memory { runs, order } => {
                if runs.contains_key(run_id) {
                    touch_run_lru(runs, None, order, run_id);
                }
                runs.get(run_id)
            }
            CacheBackend::Disk {
                dir,
                runs,
                line_counts,
                order,
            } => {
                if !runs.contains_key(run_id) {
                    let (loaded, lines) = load_run_file(dir, run_id)?;
                    runs.insert(run_id.to_owned(), loaded);
                    line_counts.insert(run_id.to_owned(), lines);
                }
                touch_run_lru(runs, Some(line_counts), order, run_id);
                runs.get(run_id)
            }
        };
        Ok(map
            .and_then(|entries| entries.get(key))
            .filter(|entry| entry.input_sha256 == input_sha256)
            .map(|entry| entry.value.clone()))
    }

    /// Records a step result under `run_id`.
    ///
    /// Enforces `MAX_KEY_LEN`, `MAX_ENTRY_BYTES`, `MAX_WORKFLOW_STEPS`, and `MAX_CACHED_RUNS`.
    /// In disk mode the new entry is appended incrementally to `<run_id>.jsonl`.
    pub fn record(
        &self,
        run_id: &str,
        key: &str,
        input_sha256: &str,
        value: Value,
    ) -> Result<(), CodeModeError> {
        validate_run_id(run_id)?;
        validate_step_key(key)?;
        let entry = WorkflowEntry {
            key: key.to_owned(),
            input_sha256: input_sha256.to_owned(),
            value,
            recorded_at_ms: now_unix_ms(),
        };
        let serialized_line = serde_json::to_string(&entry).map_err(|e| {
            CodeModeError::Io(format!("failed to serialize workflow entry '{key}': {e}"))
        })?;
        if serialized_line.len() > MAX_ENTRY_BYTES {
            return Err(CodeModeError::Runtime(format!(
                "workflow step entry '{key}' exceeds maximum size of {MAX_ENTRY_BYTES} bytes ({} bytes)",
                serialized_line.len()
            )));
        }

        let mut guard = self
            .inner
            .lock()
            .map_err(|_| CodeModeError::Runtime("workflow cache mutex poisoned".into()))?;
        match &mut *guard {
            CacheBackend::Memory { runs, order } => {
                let run_entries = runs.entry(run_id.to_owned()).or_default();
                if !run_entries.contains_key(key) && run_entries.len() >= MAX_WORKFLOW_STEPS {
                    return Err(CodeModeError::Runtime(format!(
                        "workflow run '{run_id}' exceeded maximum of {MAX_WORKFLOW_STEPS} steps"
                    )));
                }
                run_entries.insert(key.to_owned(), entry);
                touch_run_lru(runs, None, order, run_id);
                Ok(())
            }
            CacheBackend::Disk {
                dir,
                runs,
                line_counts,
                order,
            } => {
                if !runs.contains_key(run_id) {
                    let (loaded, lines) = load_run_file(dir, run_id)?;
                    runs.insert(run_id.to_owned(), loaded);
                    line_counts.insert(run_id.to_owned(), lines);
                }
                let run_entries = runs.entry(run_id.to_owned()).or_default();
                if !run_entries.contains_key(key) && run_entries.len() >= MAX_WORKFLOW_STEPS {
                    return Err(CodeModeError::Runtime(format!(
                        "workflow run '{run_id}' exceeded maximum of {MAX_WORKFLOW_STEPS} steps"
                    )));
                }
                append_run_entry(dir, run_id, &serialized_line)?;
                run_entries.insert(key.to_owned(), entry);
                let total_lines = {
                    let count = line_counts.entry(run_id.to_owned()).or_insert(0);
                    *count += 1;
                    *count
                };
                if total_lines > 2 * MAX_WORKFLOW_STEPS {
                    compact_run_file(dir, run_id, run_entries)?;
                    line_counts.insert(run_id.to_owned(), run_entries.len());
                }
                touch_run_lru(runs, Some(line_counts), order, run_id);
                Ok(())
            }
        }
    }

    /// Returns all recorded entries for `run_id`, sorted by step key for deterministic inspection.
    pub fn entries(&self, run_id: &str) -> Result<Vec<WorkflowEntry>, CodeModeError> {
        validate_run_id(run_id)?;
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| CodeModeError::Runtime("workflow cache mutex poisoned".into()))?;
        let map = match &mut *guard {
            CacheBackend::Memory { runs, order } => {
                if runs.contains_key(run_id) {
                    touch_run_lru(runs, None, order, run_id);
                }
                runs.get(run_id)
            }
            CacheBackend::Disk {
                dir,
                runs,
                line_counts,
                order,
            } => {
                if !runs.contains_key(run_id) {
                    let (loaded, lines) = load_run_file(dir, run_id)?;
                    runs.insert(run_id.to_owned(), loaded);
                    line_counts.insert(run_id.to_owned(), lines);
                }
                touch_run_lru(runs, Some(line_counts), order, run_id);
                runs.get(run_id)
            }
        };
        let mut out: Vec<WorkflowEntry> = map
            .map(|m| m.values().cloned().collect())
            .unwrap_or_default();
        out.sort_by(|a, b| a.key.cmp(&b.key));
        Ok(out)
    }

    /// Returns the number of runs currently cached in memory (useful for tests/diagnostics).
    pub fn cached_run_count(&self) -> usize {
        self.inner
            .lock()
            .map(|guard| match &*guard {
                CacheBackend::Memory { runs, .. } => runs.len(),
                CacheBackend::Disk { runs, .. } => runs.len(),
            })
            .unwrap_or(0)
    }
}

/// Validates a workflow step key is non-empty and within `MAX_KEY_LEN`.
pub fn validate_step_key(key: &str) -> Result<(), CodeModeError> {
    if key.is_empty() {
        return Err(CodeModeError::Runtime(
            "workflow step key must not be empty".into(),
        ));
    }
    if key.chars().count() > MAX_KEY_LEN {
        return Err(CodeModeError::Runtime(format!(
            "workflow step key exceeds maximum length of {MAX_KEY_LEN} characters"
        )));
    }
    Ok(())
}

/// Validates that a `run_id` is safe to use as a single filename stem (no path traversal).
pub fn validate_run_id(run_id: &str) -> Result<(), CodeModeError> {
    if run_id.is_empty() {
        return Err(CodeModeError::InvalidRunId {
            run_id: run_id.to_owned(),
            reason: "run_id must not be empty".into(),
        });
    }
    if run_id.len() > MAX_RUN_ID_LEN {
        return Err(CodeModeError::InvalidRunId {
            run_id: run_id.to_owned(),
            reason: format!("run_id exceeds maximum length of {MAX_RUN_ID_LEN} characters"),
        });
    }
    if run_id == "." || run_id == ".." || run_id.contains("..") {
        return Err(CodeModeError::InvalidRunId {
            run_id: run_id.to_owned(),
            reason: "run_id must not contain '..' path segments".into(),
        });
    }
    if !run_id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
    {
        return Err(CodeModeError::InvalidRunId {
            run_id: run_id.to_owned(),
            reason: "run_id may only contain ASCII letters, digits, '-', '_', and '.'".into(),
        });
    }
    if run_id.starts_with('.') {
        return Err(CodeModeError::InvalidRunId {
            run_id: run_id.to_owned(),
            reason: "run_id must not start with '.'".into(),
        });
    }
    Ok(())
}

/// Recursively sorts all object keys to produce canonical JSON for deterministic hashing.
pub fn canonicalize_value(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let sorted: BTreeMap<&String, Value> = map
                .iter()
                .map(|(k, v)| (k, canonicalize_value(v)))
                .collect();
            let mut out = Map::with_capacity(sorted.len());
            for (k, v) in sorted {
                out.insert(k.clone(), v);
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonicalize_value).collect()),
        other => other.clone(),
    }
}

/// Serializes `value` as compact canonical JSON with recursively sorted object keys.
pub fn canonical_json(value: &Value) -> String {
    let canonical = canonicalize_value(value);
    serde_json::to_string(&canonical).unwrap_or_else(|_| "null".into())
}

/// Computes the lowercase hex SHA-256 digest of the canonical JSON representation of `value`.
pub fn canonical_sha256(value: &Value) -> String {
    let serialized = canonical_json(value);
    let digest = Sha256::digest(serialized.as_bytes());
    hex_encode(&digest)
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0f) as usize] as char);
    }
    s
}

fn run_file_path(dir: &Path, run_id: &str) -> PathBuf {
    dir.join(format!("{run_id}.jsonl"))
}

fn load_run_file(
    dir: &Path,
    run_id: &str,
) -> Result<(HashMap<String, WorkflowEntry>, usize), CodeModeError> {
    let path = run_file_path(dir, run_id);
    if !path.exists() {
        return Ok((HashMap::new(), 0));
    }
    let file = File::open(&path).map_err(|e| {
        CodeModeError::Io(format!(
            "failed to open workflow cache file {}: {e}",
            path.display()
        ))
    })?;
    #[cfg(unix)]
    tighten_file_mode_0600(&file, &path)?;
    let mut reader = BufReader::new(file);
    let mut buf = Vec::new();
    let mut valid_offset: u64 = 0;
    let mut current_offset: u64 = 0;
    let mut line_num: usize = 0;
    let mut total_lines: usize = 0;
    let mut entries = HashMap::new();
    let mut truncate_to: Option<u64> = None;
    let mut needs_newline_repair = false;

    loop {
        buf.clear();
        let n = reader.read_until(b'\n', &mut buf).map_err(|e| {
            CodeModeError::Io(format!(
                "failed to read workflow cache file {} line {}: {e}",
                path.display(),
                line_num + 1
            ))
        })?;
        if n == 0 {
            break;
        }
        line_num += 1;
        let ends_with_newline = buf.last() == Some(&b'\n');
        current_offset += n as u64;

        let line_str = match std::str::from_utf8(&buf) {
            Ok(s) => s,
            Err(e) => {
                if !ends_with_newline {
                    eprintln!(
                        "warning: discarding truncated trailing UTF-8 line in workflow cache {} (line {line_num}): {e}",
                        path.display()
                    );
                    truncate_to = Some(valid_offset);
                    break;
                }
                return Err(CodeModeError::Io(format!(
                    "failed to decode UTF-8 in workflow cache file {} line {line_num}: {e}",
                    path.display()
                )));
            }
        };

        let trimmed = line_str.trim();
        if trimmed.is_empty() {
            if ends_with_newline {
                valid_offset = current_offset;
            }
            continue;
        }

        match serde_json::from_str::<WorkflowEntry>(trimmed) {
            Ok(entry) => {
                entries.insert(entry.key.clone(), entry);
                total_lines += 1;
                if ends_with_newline {
                    valid_offset = current_offset;
                } else {
                    // Valid JSON missing a trailing newline; repair before future appends.
                    needs_newline_repair = true;
                }
            }
            Err(e) => {
                let is_eof = if !ends_with_newline {
                    true
                } else {
                    let mut peek = [0u8; 1];
                    reader.read(&mut peek).map_err(|io_e| {
                        CodeModeError::Io(format!(
                            "failed to inspect trailing bytes of workflow cache file {}: {io_e}",
                            path.display()
                        ))
                    })? == 0
                };
                if is_eof {
                    eprintln!(
                        "warning: discarding truncated trailing line in workflow cache {} (line {line_num}, truncating to {valid_offset} bytes): {e}",
                        path.display()
                    );
                    truncate_to = Some(valid_offset);
                    break;
                }
                return Err(CodeModeError::Io(format!(
                    "failed to parse workflow cache file {} line {line_num}: {e}",
                    path.display()
                )));
            }
        }
    }

    drop(reader);

    if let Some(offset) = truncate_to {
        let file = OpenOptions::new().write(true).open(&path).map_err(|e| {
            CodeModeError::Io(format!(
                "failed to open workflow cache file {} for truncation: {e}",
                path.display()
            ))
        })?;
        file.set_len(offset)
            .and_then(|_| file.sync_data())
            .map_err(|e| {
                CodeModeError::Io(format!(
                    "failed to truncate workflow cache file {} to {offset} bytes: {e}",
                    path.display()
                ))
            })?;
    } else if needs_newline_repair {
        compact_run_file(dir, run_id, &entries)?;
        total_lines = entries.len();
    }

    Ok((entries, total_lines))
}

fn append_run_entry(dir: &Path, run_id: &str, serialized_line: &str) -> Result<(), CodeModeError> {
    let target = run_file_path(dir, run_id);
    let mut opts = OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(&target).map_err(|e| {
        CodeModeError::Io(format!(
            "failed to open workflow file {} for append: {e}",
            target.display()
        ))
    })?;
    #[cfg(unix)]
    tighten_file_mode_0600(&file, &target)?;
    let mut line = String::with_capacity(serialized_line.len() + 1);
    line.push_str(serialized_line);
    line.push('\n');
    file.write_all(line.as_bytes())
        .and_then(|_| file.sync_data())
        .map_err(|e| {
            CodeModeError::Io(format!(
                "failed to append to workflow file {}: {e}",
                target.display()
            ))
        })?;
    Ok(())
}

fn compact_run_file(
    dir: &Path,
    run_id: &str,
    entries: &HashMap<String, WorkflowEntry>,
) -> Result<(), CodeModeError> {
    let target = run_file_path(dir, run_id);
    let tmp_path = dir.join(format!(".{run_id}.{}.tmp", Uuid::new_v4()));

    let mut sorted: Vec<&WorkflowEntry> = entries.values().collect();
    sorted.sort_by(|a, b| a.key.cmp(&b.key));

    let write_res = (|| -> Result<(), CodeModeError> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp_path).map_err(|e| {
            CodeModeError::Io(format!(
                "failed to create temp file {} for workflow compaction: {e}",
                tmp_path.display()
            ))
        })?;
        for entry in sorted {
            let serialized = serde_json::to_string(entry).map_err(|e| {
                CodeModeError::Io(format!(
                    "failed to serialize workflow entry '{}' during compaction: {e}",
                    entry.key
                ))
            })?;
            let mut line = String::with_capacity(serialized.len() + 1);
            line.push_str(&serialized);
            line.push('\n');
            file.write_all(line.as_bytes()).map_err(|e| {
                CodeModeError::Io(format!(
                    "failed to write temp file {} during workflow compaction: {e}",
                    tmp_path.display()
                ))
            })?;
        }
        file.sync_all().map_err(|e| {
            CodeModeError::Io(format!(
                "failed to sync temp file {} during workflow compaction: {e}",
                tmp_path.display()
            ))
        })?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(e) = fs::rename(&tmp_path, &target) {
        let _ = fs::remove_file(&tmp_path);
        return Err(CodeModeError::Io(format!(
            "failed to rename compacted workflow file {} to {}: {e}",
            tmp_path.display(),
            target.display()
        )));
    }
    Ok(())
}

#[cfg(unix)]
fn tighten_file_mode_0600(file: &File, path: &Path) -> Result<(), CodeModeError> {
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(fs::Permissions::from_mode(0o600))
        .map_err(|e| {
            CodeModeError::Io(format!(
                "failed to tighten workflow cache file permissions {}: {e}",
                path.display()
            ))
        })
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

//! Compact thread reader, history slicer, regex searcher, and a question-driven extractor
//! that returns the matching messages in time order and leaves judging them to the reader.

use std::collections::{BTreeSet, HashMap, HashSet};

use chrono::{DateTime, Utc};
use pacific_doc::{MessagePart, MessageRole, SessionMessageEntry};
use pacific_proto::{ReadThreadMode, ToolCall};
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};

/// Default number of newest messages returned by `ReadThreadMode::Compact`.
pub const DEFAULT_COMPACT_LIMIT: usize = 12;

/// Default number of messages returned by `ReadThreadMode::Slice`.
pub const DEFAULT_SLICE_LIMIT: usize = 40;

/// Default number of match entries returned by `ReadThreadMode::Search`.
pub const DEFAULT_SEARCH_LIMIT: usize = 50;

/// Default character budget per rendered message body.
pub const DEFAULT_MAX_CHARS_PER_MESSAGE: usize = 1_200;

/// Tighter default per-message character budget for `ReadThreadMode::Compact`.
pub const DEFAULT_COMPACT_MAX_CHARS_PER_MESSAGE: usize = 480;

/// How many matching messages `ReadThreadMode::Extract` returns for being relevant.
const EXTRACT_BEST_MATCHES: usize = 6;

/// How many of the newest matching messages `ReadThreadMode::Extract` returns whatever their
/// relevance, because a decision is usually replaced in fewer words than it was made in.
const EXTRACT_NEWEST_MATCHES: usize = 4;

/// Character budget for one extracted excerpt.
const EXTRACT_EXCERPT_CHARS: usize = 500;

/// Options controlling how a thread transcript is read.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ReadThreadOptions {
    pub mode: ReadThreadMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start: Option<isize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role_glob: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub question: Option<String>,
    pub include_reasoning: bool,
    pub include_tools: bool,
    pub max_chars_per_message: usize,
}

impl Default for ReadThreadOptions {
    fn default() -> Self {
        Self {
            mode: ReadThreadMode::Compact,
            limit: None,
            offset: None,
            start: None,
            role_glob: None,
            pattern: None,
            question: None,
            include_reasoning: false,
            include_tools: true,
            max_chars_per_message: DEFAULT_MAX_CHARS_PER_MESSAGE,
        }
    }
}

/// Compact metadata header returned on every `read_thread` call.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadReadHeader {
    pub chat_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default)]
    pub device_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space_id: Option<String>,
    #[serde(default)]
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_chat_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_chat_id: Option<String>,
    #[serde(default)]
    pub depth: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at_iso: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_activity_iso: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
}

/// Summary row for a direct child thread in a compact read header.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadChildSummary {
    pub chat_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree_path: Option<String>,
    #[serde(default)]
    pub depth: u8,
}

/// Compact summary of a single tool invocation and its outcome.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactToolLine {
    pub tool: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_error: bool,
    #[serde(default)]
    pub resolved: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    pub summary: String,
}

/// Bounded message entry returned by `Compact`, `Slice`, and `Search` modes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadThreadMessage {
    pub index: usize,
    pub id: String,
    pub role: String,
    pub created_at_iso: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<CompactToolLine>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub media_pointers: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_compaction_summary: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

/// Match result produced by `ReadThreadMode::Search`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadSearchMatch {
    pub index: usize,
    pub id: String,
    pub role: String,
    pub created_at_iso: String,
    pub matched_lines: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_before: Option<ReadThreadMessage>,
    pub message: ReadThreadMessage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_after: Option<ReadThreadMessage>,
}

/// A message that matches the question asked of `ReadThreadMode::Extract`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractedMatch {
    pub message_index: usize,
    pub role: String,
    pub created_at_iso: String,
    pub excerpt: String,
    /// Tool calls in this message that failed, so its text may describe work that never landed.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub failed_tools: usize,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// Tool call recorded as failed (`is_error == true` or non-zero `exit_code`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FailedAttempt {
    pub message_index: usize,
    pub tool: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    pub is_error: bool,
    pub summary: String,
    pub output_excerpt: String,
}

/// Output of `ReadThreadMode::Extract`: evidence, oldest first, not a verdict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractedThreadAnswer {
    /// How to read the matches, including how many newer messages did not match.
    pub guidance: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub matches: Vec<ExtractedMatch>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed_attempts: Vec<FailedAttempt>,
}

/// Unified JSON-ready response returned by `read_thread`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadThreadResult {
    pub mode: ReadThreadMode,
    pub chat_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub total_messages: usize,
    pub returned: usize,
    pub header: ThreadReadHeader,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub messages: Vec<ReadThreadMessage>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub matches: Vec<ThreadSearchMatch>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extracted: Option<ExtractedThreadAnswer>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifact_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children_summary: Vec<ThreadChildSummary>,
    pub omitted_chars: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Reads a thread in any of the four modes.
pub fn read_thread_sync(
    header: ThreadReadHeader,
    entries: &[SessionMessageEntry],
    children_summary: Vec<ThreadChildSummary>,
    artifact_paths: Vec<String>,
    options: &ReadThreadOptions,
) -> ReadThreadResult {
    let folded = fold_continuations(entries);
    let total_messages = folded.len();
    let max_chars = options.max_chars_per_message.max(32);

    let mut result = ReadThreadResult {
        mode: options.mode,
        chat_id: header.chat_id.clone(),
        title: header.title.clone(),
        total_messages,
        returned: 0,
        header,
        messages: Vec::new(),
        matches: Vec::new(),
        extracted: None,
        artifact_paths,
        children_summary,
        omitted_chars: 0,
        note: None,
    };

    match options.mode {
        ReadThreadMode::Compact => {
            let limit = options.limit.unwrap_or(DEFAULT_COMPACT_LIMIT);
            let offset = options.offset.unwrap_or(0);
            let end = total_messages.saturating_sub(offset);
            let start = end.saturating_sub(limit);
            let compact_max_chars =
                if options.max_chars_per_message == DEFAULT_MAX_CHARS_PER_MESSAGE {
                    DEFAULT_COMPACT_MAX_CHARS_PER_MESSAGE
                } else {
                    max_chars
                };

            let mut omitted = 0usize;
            for (idx, msg) in folded.iter().enumerate() {
                if idx < start || idx >= end {
                    omitted += raw_entry_chars(msg);
                    continue;
                }
                let (rendered, clipped) = render_folded(
                    idx,
                    msg,
                    options.include_reasoning,
                    options.include_tools,
                    compact_max_chars,
                );
                omitted += clipped;
                result.messages.push(rendered);
            }
            result.returned = result.messages.len();
            result.omitted_chars = omitted;
        }
        ReadThreadMode::Slice => {
            let role_filter = RoleGlob::parse(options.role_glob.as_deref());
            let filtered: Vec<(usize, &FoldedEntry)> = folded
                .iter()
                .enumerate()
                .filter(|(_, msg)| role_filter.matches(msg))
                .collect();

            let len = filtered.len();
            let start_idx = match options.start {
                Some(s) if s < 0 => len.saturating_sub(s.unsigned_abs()),
                Some(s) => (s as usize).min(len),
                None => options.offset.unwrap_or(0).min(len),
            };
            let limit = options.limit.unwrap_or(DEFAULT_SLICE_LIMIT);
            let end_idx = start_idx.saturating_add(limit).min(len);

            let mut omitted = 0usize;
            for (i, (orig_idx, msg)) in filtered.iter().enumerate() {
                if i < start_idx || i >= end_idx {
                    omitted += raw_entry_chars(msg);
                    continue;
                }
                let (rendered, clipped) = render_folded(
                    *orig_idx,
                    msg,
                    options.include_reasoning,
                    options.include_tools,
                    max_chars,
                );
                omitted += clipped;
                result.messages.push(rendered);
            }
            result.returned = result.messages.len();
            result.omitted_chars = omitted;
        }
        ReadThreadMode::Search => {
            let raw_pattern = options.pattern.as_deref().unwrap_or("").trim();
            if raw_pattern.is_empty() {
                result.note = Some("empty search pattern".into());
                return result;
            }
            let (regex, fallback_note) = compile_search_regex(raw_pattern);
            result.note = fallback_note;

            let limit = options.limit.unwrap_or(DEFAULT_SEARCH_LIMIT);
            let mut omitted = 0usize;
            let mut matched_indices = HashSet::new();

            for (idx, msg) in folded.iter().enumerate() {
                if result.matches.len() >= limit {
                    omitted += raw_entry_chars(msg);
                    continue;
                }
                let matched_lines = find_matching_lines(
                    msg,
                    &regex,
                    options.include_reasoning,
                    options.include_tools,
                );
                if matched_lines.is_empty() {
                    continue;
                }
                matched_indices.insert(idx);
                let (rendered, clipped) = render_folded(
                    idx,
                    msg,
                    options.include_reasoning,
                    options.include_tools,
                    max_chars,
                );
                omitted += clipped;
                let context_before = idx.checked_sub(1).map(|bi| {
                    render_folded(
                        bi,
                        &folded[bi],
                        false,
                        options.include_tools,
                        max_chars.min(400),
                    )
                    .0
                });
                let context_after = (idx + 1 < total_messages).then(|| {
                    render_folded(
                        idx + 1,
                        &folded[idx + 1],
                        false,
                        options.include_tools,
                        max_chars.min(400),
                    )
                    .0
                });
                result.matches.push(ThreadSearchMatch {
                    index: idx,
                    id: rendered.id.clone(),
                    role: rendered.role.clone(),
                    created_at_iso: rendered.created_at_iso.clone(),
                    matched_lines,
                    context_before,
                    message: rendered,
                    context_after,
                });
            }
            for (idx, msg) in folded.iter().enumerate() {
                if !matched_indices.contains(&idx) {
                    omitted += raw_entry_chars(msg);
                }
            }
            result.returned = result.matches.len();
            result.omitted_chars = omitted;
        }
        ReadThreadMode::Extract => {
            let question = options.question.as_deref().unwrap_or("");
            let extracted = extract_structured_evidence(entries, question);
            let total_raw: usize = folded.iter().map(raw_entry_chars).sum();
            let returned_chars: usize = extracted.matches.iter().map(|m| m.excerpt.len()).sum();
            result.returned = extracted.matches.len();
            result.omitted_chars = total_raw.saturating_sub(returned_chars);
            result.extracted = Some(extracted);
        }
    }

    result
}

/// Finds the messages that bear on `question` and returns them oldest first.
///
/// It never says which one is current. Wording cannot settle that: a decision is replaced as
/// often by "moved it to 9313" as by "actually, switch to 9313".
pub fn extract_structured_evidence(
    entries: &[SessionMessageEntry],
    question: &str,
) -> ExtractedThreadAnswer {
    struct Analyzed {
        index: usize,
        text: String,
        terms: HashSet<String>,
        is_compaction: bool,
        failed_tools: usize,
        score: f64,
    }

    let folded = fold_continuations(entries);
    let question_terms = extract_topic_terms(&question.to_ascii_lowercase());
    let phrase = Some(question.trim().to_ascii_lowercase()).filter(|p| p.len() >= 4 && p.contains(' '));

    let mut failed_attempts: Vec<FailedAttempt> = Vec::new();
    let mut analyzed: Vec<Analyzed> = Vec::with_capacity(folded.len());
    for (index, msg) in folded.iter().enumerate() {
        let text = collect_plain_text(msg);
        let text_lower = text.to_ascii_lowercase();
        let mut searchable = text_lower.clone();
        let mut failed_tools = 0;
        for part in &msg.parts {
            let MessagePart::Tool { call, is_error, resolved, output, exit_code, .. } = part else {
                continue;
            };
            if let Some(path) = tool_call_path(call) {
                searchable.push(' ');
                searchable.push_str(&path.to_ascii_lowercase());
            }
            if *is_error || exit_code.is_some_and(|c| c != 0) {
                failed_tools += 1;
                failed_attempts.push(FailedAttempt {
                    message_index: index,
                    tool: short_tool_name(call),
                    exit_code: *exit_code,
                    is_error: *is_error,
                    summary: format_tool_line(call, *is_error, *resolved, *exit_code, None).summary,
                    output_excerpt: output.as_deref().map(|o| clip_chars(o.trim(), 220)).unwrap_or_default(),
                });
            }
        }
        let message_terms = extract_topic_terms(&searchable);
        analyzed.push(Analyzed {
            index,
            is_compaction: is_compaction_summary(msg.role, &text_lower),
            terms: question_terms.intersection(&message_terms).cloned().collect(),
            text,
            failed_tools,
            score: 0.0,
        });
    }

    // A word in every message says little; one in two messages says a lot.
    let total = analyzed.len().max(1) as f64;
    let weights: HashMap<String, f64> = question_terms
        .iter()
        .map(|term| {
            let seen = analyzed.iter().filter(|a| a.terms.contains(term)).count().max(1) as f64;
            (term.clone(), (1.0 + total / seen).ln())
        })
        .collect();
    for a in &mut analyzed {
        a.score = a.terms.iter().map(|t| weights[t]).sum();
        if a.score > 0.0 && phrase.as_ref().is_some_and(|p| a.text.to_ascii_lowercase().contains(p)) {
            a.score *= 1.5;
        }
    }

    // Compaction summaries repeat what the original messages say, often after it stopped being true.
    let original = |a: &&Analyzed| !a.is_compaction && !a.text.trim().is_empty();
    let mut relevant: Vec<&Analyzed> = analyzed.iter().filter(original).filter(|a| a.score > 0.0).collect();
    let matched_words = !relevant.is_empty();
    if !matched_words {
        relevant = analyzed.iter().filter(original).collect();
    }
    let mut picked: BTreeSet<usize> =
        relevant.iter().rev().take(EXTRACT_NEWEST_MATCHES).map(|a| a.index).collect();
    relevant.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| b.index.cmp(&a.index)));
    picked.extend(relevant.iter().take(EXTRACT_BEST_MATCHES).map(|a| a.index));

    let newest = picked.last().copied();
    let matches: Vec<ExtractedMatch> = picked
        .iter()
        .map(|&index| {
            let a = &analyzed[index];
            ExtractedMatch {
                message_index: index,
                role: role_str(folded[index].role).to_owned(),
                created_at_iso: iso_ts(folded[index].created_at),
                excerpt: excerpt_around(&a.text, &weights, EXTRACT_EXCERPT_CHARS),
                failed_tools: a.failed_tools,
            }
        })
        .collect();

    failed_attempts.sort_by(|a, b| {
        failed_relevance(b, &question_terms)
            .cmp(&failed_relevance(a, &question_terms))
            .then_with(|| b.message_index.cmp(&a.message_index))
    });
    if !question_terms.is_empty() {
        failed_attempts.retain(|f| picked.contains(&f.message_index) || failed_relevance(f, &question_terms) > 0);
    }
    failed_attempts.truncate(8);

    let guidance = match newest {
        None => "This thread has no messages with text.".to_owned(),
        Some(_) if !matched_words && !question_terms.is_empty() => format!(
            "No message uses the question's words, so these are the last {} messages. Read further back with mode \"slice\", or search other words with `pattern`.",
            matches.len()
        ),
        Some(newest) => {
            let mut text = "Matching messages, oldest first. A later one may replace an earlier one, so compare them before you answer.".to_owned();
            let after = folded.len() - 1 - newest;
            if after > 0 && matched_words {
                text.push_str(&format!(
                    " {after} newer {} not match; read from start {} with mode \"slice\" if the answer could have changed.",
                    if after == 1 { "message does" } else { "messages do" },
                    newest + 1
                ));
            }
            text
        }
    };

    ExtractedThreadAnswer { guidance, matches, failed_attempts }
}

/// The part of `text` that best matches `weights`, so an answer deep in a long message survives.
fn excerpt_around(text: &str, weights: &HashMap<String, f64>, max_chars: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let lines: Vec<&str> = text.lines().collect();
    let score = |line: &str| -> f64 {
        extract_topic_terms(&line.to_ascii_lowercase()).iter().filter_map(|t| weights.get(t)).sum()
    };
    let mut best = (0, 0.0);
    for (i, line) in lines.iter().enumerate() {
        let s = score(line);
        if s > 0.0 && s >= best.1 {
            best = (i, s);
        }
    }
    // One line of lead-in, then as much of what follows as fits.
    let from = best.0.saturating_sub(1);
    let window = if lines[best.0].chars().count() >= max_chars {
        let line = lines[best.0];
        let lower = line.to_ascii_lowercase();
        let hit = weights.keys().filter_map(|t| lower.find(t.as_str())).min().unwrap_or(0);
        let start = line.floor_char_boundary(hit.saturating_sub(max_chars / 4));
        clip_chars(&line[start..], max_chars)
    } else {
        let lead: usize = lines[from].chars().count();
        let from = if lead + lines[best.0].chars().count() > max_chars { best.0 } else { from };
        clip_chars(&lines[from..].join("\n"), max_chars)
    };
    if text.starts_with(window.trim_end_matches('…')) { window } else { format!("…{window}") }
}

struct FoldedEntry {
    id: String,
    role: MessageRole,
    parts: Vec<MessagePart>,
    created_at: i64,
}

fn fold_continuations(entries: &[SessionMessageEntry]) -> Vec<FoldedEntry> {
    let mut id_to_entry_idx: HashMap<&str, usize> = HashMap::with_capacity(entries.len());
    for (idx, entry) in entries.iter().enumerate() {
        id_to_entry_idx.entry(entry.id.as_str()).or_insert(idx);
    }

    // Resolve each entry to its root entry index, handling out-of-order continuations and cycles.
    let mut root_entry_idx: Vec<usize> = vec![0; entries.len()];
    for idx in 0..entries.len() {
        let mut cur = idx;
        let mut path: Vec<usize> = vec![cur];
        while let Some(parent_id) = entries[cur].continuation_of.as_deref() {
            let Some(&parent_idx) = id_to_entry_idx.get(parent_id) else {
                break;
            };
            if let Some(cycle_pos) = path.iter().position(|&p| p == parent_idx) {
                cur = *path[cycle_pos..].iter().min().unwrap_or(&parent_idx);
                break;
            }
            path.push(parent_idx);
            cur = parent_idx;
        }
        root_entry_idx[idx] = cur;
    }

    let mut out: Vec<FoldedEntry> = Vec::with_capacity(entries.len());
    let mut entry_idx_to_out: HashMap<usize, usize> = HashMap::with_capacity(entries.len());
    for (idx, entry) in entries.iter().enumerate() {
        if root_entry_idx[idx] == idx {
            let out_idx = out.len();
            entry_idx_to_out.insert(idx, out_idx);
            out.push(FoldedEntry {
                id: entry.id.clone(),
                role: entry.role,
                parts: entry.parts.clone(),
                created_at: entry.created_at,
            });
        }
    }

    // Second pass: attach deferred/in-order continuations sorted by (created_at, original index).
    let mut grouped: HashMap<usize, Vec<(i64, usize)>> = HashMap::new();
    for (idx, entry) in entries.iter().enumerate() {
        let root_idx = root_entry_idx[idx];
        if root_idx != idx {
            grouped
                .entry(root_idx)
                .or_default()
                .push((entry.created_at, idx));
        }
    }
    for (root_idx, mut children) in grouped {
        if let Some(&out_idx) = entry_idx_to_out.get(&root_idx) {
            children.sort_unstable();
            for (_, child_idx) in children {
                out[out_idx]
                    .parts
                    .extend(entries[child_idx].parts.iter().cloned());
            }
        }
    }
    out
}

fn render_folded(
    index: usize,
    msg: &FoldedEntry,
    include_reasoning: bool,
    include_tools: bool,
    max_chars: usize,
) -> (ReadThreadMessage, usize) {
    let mut text_parts: Vec<&str> = Vec::new();
    let mut reasoning_parts: Vec<&str> = Vec::new();
    let mut tools: Vec<CompactToolLine> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    let mut media_pointers: Vec<String> = Vec::new();
    let mut omitted = 0usize;

    for part in &msg.parts {
        match part {
            MessagePart::Text { text, .. } => {
                if !text.trim().is_empty() {
                    text_parts.push(text.as_str());
                }
            }
            MessagePart::Reasoning { text, .. } => {
                if include_reasoning && !text.trim().is_empty() {
                    reasoning_parts.push(text.as_str());
                } else {
                    omitted += text.len();
                }
            }
            MessagePart::Image { name, path, .. } => {
                media_pointers.push(format!("[image: {name} -> {path}]"));
            }
            MessagePart::Visual { title, path, .. } => {
                media_pointers.push(format!("[visual: {title} -> {path}]"));
            }
            MessagePart::Tool {
                call,
                is_error,
                resolved,
                output,
                output_ref,
                output_bytes,
                diff_ref,
                diff,
                exit_code,
                ..
            } => {
                if let Some(o) = output.as_deref() {
                    omitted += o.len();
                }
                if let Some(d) = diff.as_ref() {
                    omitted += d.new_text.len() + d.old_text.as_deref().map_or(0, str::len);
                }
                if let Some(r) = output_ref.as_deref() {
                    let sz = output_bytes
                        .map(|b| format!(" ({b} bytes)"))
                        .unwrap_or_default();
                    media_pointers.push(format!("[tool output -> {r}{sz}]"));
                }
                if let Some(r) = diff_ref.as_deref() {
                    media_pointers.push(format!("[diff -> {r}]"));
                }
                if include_tools {
                    let out_hint = if let Some(out) = output.as_deref() {
                        let (cleaned_out, media_cut) =
                            strip_inline_data_uris(out, Some(&mut media_pointers));
                        omitted += media_cut;
                        let trimmed = cleaned_out.trim();
                        if trimmed.is_empty()
                            || (trimmed.len() > 160 && output_ref.is_some())
                            || (trimmed.starts_with("[inline ") && trimmed.ends_with(" omitted]"))
                        {
                            None
                        } else {
                            trimmed.lines().next().map(|l| clip_chars(l, 120))
                        }
                    } else {
                        None
                    };
                    tools.push(format_tool_line(
                        call,
                        *is_error,
                        *resolved,
                        *exit_code,
                        out_hint.as_deref(),
                    ));
                }
            }
            MessagePart::Error { message, .. } => {
                let (sanitized, media_cut) =
                    strip_inline_data_uris(message, Some(&mut media_pointers));
                omitted += media_cut;
                let (clipped, cut) = clip_with_omitted(&sanitized, max_chars);
                omitted += cut;
                errors.push(clipped);
            }
            MessagePart::Input { request_id, resolved, .. } => {
                if include_tools {
                    let state = if *resolved { "resolved" } else { "pending" };
                    tools.push(CompactToolLine {
                        tool: "input".into(),
                        is_error: false,
                        resolved: *resolved,
                        exit_code: None,
                        summary: format!("input request {request_id} ({state})"),
                    });
                }
            }
            MessagePart::Fork { source_thread_id, source_title, .. } => {
                media_pointers.push(format!("[fork: {source_title} ({source_thread_id})]"));
            }
            MessagePart::Switch { from, to, .. } => {
                media_pointers.push(format!("[switch: {from} -> {to}]"));
            }
        }
    }

    let raw_text = text_parts.join("\n\n");
    let (sanitized_text, text_media_cut) =
        strip_inline_data_uris(&raw_text, Some(&mut media_pointers));
    omitted += text_media_cut;
    let is_compaction = is_compaction_summary(msg.role, &sanitized_text.to_ascii_lowercase());
    let (text, text_cut) = clip_with_omitted(&sanitized_text, max_chars);
    omitted += text_cut;

    let (reasoning, reasoning_cut) = if reasoning_parts.is_empty() {
        (None, 0)
    } else {
        let joined = reasoning_parts.join("\n\n");
        let (sanitized_r, r_media_cut) = strip_inline_data_uris(&joined, None);
        omitted += r_media_cut;
        let (r, cut) = clip_with_omitted(&sanitized_r, max_chars);
        (Some(r), cut)
    };
    omitted += reasoning_cut;

    (
        ReadThreadMessage {
            index,
            id: msg.id.clone(),
            role: role_str(msg.role).to_owned(),
            created_at_iso: iso_ts(msg.created_at),
            text,
            reasoning,
            tools,
            errors,
            media_pointers,
            is_compaction_summary: is_compaction,
            truncated: text_cut > 0 || reasoning_cut > 0,
        },
        omitted,
    )
}

fn format_tool_line(
    call: &ToolCall,
    is_error: bool,
    resolved: bool,
    exit_code: Option<i32>,
    output_hint: Option<&str>,
) -> CompactToolLine {
    let tool = short_tool_name(call);
    let mut summary = match call {
        ToolCall::Exec { command } => format!("exec: {}", clip_chars(command, 140)),
        ToolCall::ReadFile { path } => format!("read: {path}"),
        ToolCall::WriteFile { path, .. } => format!("write: {path}"),
        ToolCall::EditFile { path, .. } => format!("edit: {path}"),
        ToolCall::ApplyPatch { path: Some(path) } => format!("patch: {path}"),
        ToolCall::ApplyPatch { path: None } => "patch".into(),
        ToolCall::Search { pattern, path: Some(path) } => format!("search: {pattern} in {path}"),
        ToolCall::Search { pattern, path: None } => format!("search: {pattern}"),
        ToolCall::Glob { pattern } => format!("glob: {pattern}"),
        ToolCall::WebFetch { url, .. } => format!("fetch: {url}"),
        ToolCall::WebSearch { query } => format!("web search: {query}"),
        ToolCall::Todo { items } => {
            let done = items.iter().filter(|i| i.done).count();
            format!("todo: {done}/{} done", items.len())
        }
        ToolCall::Mcp { server, tool, .. } => format!("mcp: {server}/{tool}"),
        ToolCall::Unknown { name, .. } => name.clone(),
    };
    if let Some(hint) = output_hint
        && !hint.is_empty()
    {
        summary.push_str(" -> ");
        summary.push_str(hint);
    }
    if let Some(code) = exit_code {
        summary.push_str(&format!(" [exit {code}]"));
    }
    if is_error {
        summary.push_str(" (error)");
    } else if !resolved {
        summary.push_str(" (running)");
    }
    CompactToolLine {
        tool,
        is_error,
        resolved,
        exit_code,
        summary,
    }
}

fn short_tool_name(call: &ToolCall) -> String {
    match call {
        ToolCall::Exec { .. } => "exec".into(),
        ToolCall::ReadFile { .. } => "read".into(),
        ToolCall::WriteFile { .. } => "write".into(),
        ToolCall::EditFile { .. } => "edit".into(),
        ToolCall::ApplyPatch { .. } => "patch".into(),
        ToolCall::Search { .. } => "search".into(),
        ToolCall::Glob { .. } => "glob".into(),
        ToolCall::WebFetch { .. } => "fetch".into(),
        ToolCall::WebSearch { .. } => "web_search".into(),
        ToolCall::Todo { .. } => "todo".into(),
        ToolCall::Mcp { server, tool, .. } => format!("{server}/{tool}"),
        ToolCall::Unknown { name, .. } => name.clone(),
    }
}

fn tool_call_path(call: &ToolCall) -> Option<String> {
    match call {
        ToolCall::WriteFile { path, .. }
        | ToolCall::EditFile { path, .. }
        | ToolCall::ReadFile { path } => Some(path.clone()),
        ToolCall::ApplyPatch { path: Some(path) } => Some(path.clone()),
        _ => None,
    }
}







struct RoleGlob {
    patterns: Vec<String>,
}

impl RoleGlob {
    fn parse(spec: Option<&str>) -> Self {
        let patterns = spec
            .unwrap_or("*")
            .split(',')
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>();
        Self {
            patterns: if patterns.is_empty() {
                vec!["*".into()]
            } else {
                patterns
            },
        }
    }

    fn matches(&self, msg: &FoldedEntry) -> bool {
        let role = role_str(msg.role);
        let has_tool = msg.parts.iter().any(|p| matches!(p, MessagePart::Tool { .. }));
        let has_error = msg.parts.iter().any(|p| match p {
            MessagePart::Error { .. } => true,
            MessagePart::Tool {
                is_error,
                exit_code,
                ..
            } => *is_error || exit_code.is_some_and(|c| c != 0),
            _ => false,
        });
        for pat in &self.patterns {
            if pat == "*" || glob_match(pat, role) {
                return true;
            }
            if has_tool && glob_match(pat, "tool") {
                return true;
            }
            if has_error && glob_match(pat, "error") {
                return true;
            }
        }
        false
    }
}

fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star, mut match_idx) = (None, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            match_idx = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            match_idx += 1;
            ti = match_idx;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn compile_search_regex(pattern: &str) -> (Regex, Option<String>) {
    const REGEX_SIZE_LIMIT: usize = 1 << 20;
    const DFA_SIZE_LIMIT: usize = 1 << 20;
    match RegexBuilder::new(pattern)
        .case_insensitive(true)
        .size_limit(REGEX_SIZE_LIMIT)
        .dfa_size_limit(DFA_SIZE_LIMIT)
        .build()
    {
        Ok(re) => (re, None),
        Err(err) => {
            let escaped = regex::escape(pattern);
            match RegexBuilder::new(&escaped)
                .case_insensitive(true)
                .size_limit(REGEX_SIZE_LIMIT)
                .dfa_size_limit(DFA_SIZE_LIMIT)
                .build()
            {
                Ok(re) => (
                    re,
                    Some(format!(
                        "invalid regex `{pattern}` ({err}); fell back to literal case-insensitive search"
                    )),
                ),
                Err(_) => (
                    Regex::new(r"a^").expect("never-match regex is valid"),
                    Some(format!(
                        "search pattern exceeded size limit ({err}); no matches returned"
                    )),
                ),
            }
        }
    }
}

fn find_matching_lines(
    msg: &FoldedEntry,
    regex: &Regex,
    include_reasoning: bool,
    include_tools: bool,
) -> Vec<String> {
    let mut hits: Vec<String> = Vec::new();
    for part in &msg.parts {
        match part {
            MessagePart::Text { text, .. } => {
                let (cleaned, _) = strip_inline_data_uris(text, None);
                for line in cleaned.lines() {
                    if regex.is_match(line) {
                        hits.push(clip_chars(line.trim(), 240));
                    }
                }
            }
            MessagePart::Reasoning { text, .. } if include_reasoning => {
                let (cleaned, _) = strip_inline_data_uris(text, None);
                for line in cleaned.lines() {
                    if regex.is_match(line) {
                        hits.push(format!("[reasoning] {}", clip_chars(line.trim(), 220)));
                    }
                }
            }
            MessagePart::Tool {
                call,
                is_error,
                resolved,
                output,
                exit_code,
                ..
            } if include_tools => {
                let raw_line =
                    format_tool_line(call, *is_error, *resolved, *exit_code, None).summary;
                let (line, _) = strip_inline_data_uris(&raw_line, None);
                if regex.is_match(&line) {
                    hits.push(clip_chars(&line, 240));
                }
                if let Some(out) = output.as_deref() {
                    let (cleaned_out, _) = strip_inline_data_uris(out, None);
                    for ol in cleaned_out.lines() {
                        if regex.is_match(ol) {
                            hits.push(format!("[tool output] {}", clip_chars(ol.trim(), 220)));
                        }
                    }
                }
            }
            MessagePart::Error { message, .. } => {
                let (cleaned, _) = strip_inline_data_uris(message, None);
                for line in cleaned.lines() {
                    if regex.is_match(line) {
                        hits.push(format!("[error] {}", clip_chars(line.trim(), 220)));
                    }
                }
            }
            _ => {}
        }
    }
    hits.truncate(12);
    hits
}

fn collect_plain_text(msg: &FoldedEntry) -> String {
    let mut parts: Vec<String> = Vec::new();
    for p in &msg.parts {
        match p {
            MessagePart::Text { text, .. } => {
                let (cleaned, _) = strip_inline_data_uris(text, None);
                let t = cleaned.trim();
                if !t.is_empty() {
                    parts.push(t.to_owned());
                }
            }
            MessagePart::Error { message, .. } => {
                let (cleaned, _) = strip_inline_data_uris(message, None);
                let t = cleaned.trim();
                if !t.is_empty() {
                    parts.push(t.to_owned());
                }
            }
            _ => {}
        }
    }
    parts.join("\n")
}

/// Linear-time scanner that strips inline `data:<mime>;base64,<payload>` URIs so compact and
/// extracted thread views never echo raw base64 media payloads into agent context.
fn strip_inline_data_uris(
    input: &str,
    mut media_pointers: Option<&mut Vec<String>>,
) -> (String, usize) {
    if !input.contains(";base64,") {
        return (input.to_owned(), 0);
    }
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(input.len().min(4096));
    let mut omitted = 0usize;
    let mut pos = 0usize;

    while let Some(rel) = input[pos..].find("data:") {
        let start = pos + rel;
        out.push_str(&input[pos..start]);

        // Scan mime type after `data:` up to `;base64,` (max 64 bytes, must contain `/`).
        let mime_start = start + 5;
        let mut scan_end = (mime_start + 64).min(len);
        while scan_end > mime_start && !input.is_char_boundary(scan_end) {
            scan_end -= 1;
        }
        let mut matched: Option<(String, usize)> = None;
        if let Some(semi_rel) = input[mime_start..scan_end].find(";base64,") {
            let mime = &input[mime_start..mime_start + semi_rel];
            let valid_mime = !mime.is_empty()
                && mime.contains('/')
                && mime
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'+' | b'-'));
            if valid_mime {
                let payload_start = mime_start + semi_rel + ";base64,".len();
                let mut payload_end = payload_start;
                while payload_end < len {
                    let b = bytes[payload_end];
                    if b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'_' | b'-') {
                        payload_end += 1;
                    } else {
                        break;
                    }
                }
                let payload_len = payload_end - payload_start;
                if payload_len >= 16 {
                    matched = Some((mime.to_owned(), payload_end));
                }
            }
        }

        if let Some((mime, end)) = matched {
            let raw_len = end - start;
            let placeholder = format!("[inline {mime} omitted]");
            if let Some(ptrs) = media_pointers.as_deref_mut() {
                ptrs.push(format!("[inline-media: {mime} ({raw_len} bytes)]"));
            }
            omitted += raw_len.saturating_sub(placeholder.len());
            out.push_str(&placeholder);
            pos = end;
        } else {
            out.push_str("data:");
            pos = mime_start;
        }
    }

    if pos < len {
        out.push_str(&input[pos..]);
    }
    (out, omitted)
}

fn is_compaction_summary(role: MessageRole, text_lower: &str) -> bool {
    let trimmed = text_lower.trim_start();
    const PREFIXES: &[&str] = &[
        "compaction summary",
        "[compaction",
        "<compaction",
        "conversation summary",
        "[conversation summary",
        "<conversation_summary",
        "summary of earlier",
        "summary of previous",
    ];
    if PREFIXES.iter().any(|p| trimmed.starts_with(p)) {
        return true;
    }
    role == MessageRole::System
        && (text_lower.contains("compaction summary")
            || text_lower.contains("conversation summary")
            || text_lower.contains("summary of earlier"))
}





fn extract_topic_terms(text_lower: &str) -> HashSet<String> {
    const STOP: &[&str] = &[
        "the", "and", "for", "with", "that", "this", "from", "what", "when", "where", "which",
        "who", "how", "why", "did", "does", "was", "were", "are", "is", "be", "been", "being",
        "have", "has", "had", "will", "would", "could", "should", "can", "into", "about", "over",
        "after", "before", "then", "than", "also", "just", "only", "still", "our", "your", "their",
        "its", "not", "use", "used", "using", "we", "they", "it", "to", "of", "in", "on", "at",
        "by", "as", "an", "a", "or", "do", "if", "so", "no", "me", "my", "us", "any",
    ];
    let stop_set: HashSet<&str> = STOP.iter().copied().collect();
    text_lower
        .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-' && c != '.' && c != '/')
        .map(|s| s.trim_matches(|c: char| c == '.' || c == '-' || c == '/'))
        .filter(|s| s.len() >= 2 && !stop_set.contains(*s))
        .map(|s| stem(s).to_owned())
        .collect()
}

/// Folds the common English endings, so "signing" finds "signed" and "ports" finds "port".
fn stem(word: &str) -> &str {
    if !word.chars().all(|c| c.is_ascii_alphabetic()) {
        return word;
    }
    for (ending, keep) in [("ing", 4), ("ed", 4), ("es", 4), ("s", 3), ("e", 4)] {
        if let Some(base) = word.strip_suffix(ending)
            && base.len() >= keep
            && !base.ends_with('s')
        {
            return base;
        }
    }
    word
}


fn failed_relevance(attempt: &FailedAttempt, terms: &HashSet<String>) -> usize {
    if terms.is_empty() {
        return 1;
    }
    let hay = format!("{} {}", attempt.summary, attempt.output_excerpt).to_ascii_lowercase();
    terms.iter().filter(|t| hay.contains(t.as_str())).count()
}

fn raw_entry_chars(msg: &FoldedEntry) -> usize {
    let mut total = 0usize;
    for part in &msg.parts {
        match part {
            MessagePart::Text { text, .. } | MessagePart::Reasoning { text, .. } => {
                total += text.len();
            }
            MessagePart::Error { message, .. } => total += message.len(),
            MessagePart::Tool { output, diff, .. } => {
                total += output.as_deref().map_or(0, str::len);
                if let Some(d) = diff {
                    total += d.new_text.len() + d.old_text.as_deref().map_or(0, str::len);
                }
            }
            _ => {}
        }
    }
    total
}

fn clip_with_omitted(text: &str, max_chars: usize) -> (String, usize) {
    let count = text.chars().count();
    if count <= max_chars {
        return (text.to_owned(), 0);
    }
    let cut: String = text.chars().take(max_chars).collect();
    (format!("{cut}…"), text.len() - cut.len())
}

fn clip_chars(text: &str, max_chars: usize) -> String {
    clip_with_omitted(text, max_chars).0
}

fn role_str(role: MessageRole) -> &'static str {
    match role {
        MessageRole::User => "user",
        MessageRole::Assistant => "assistant",
        MessageRole::System => "system",
    }
}

fn iso_ts(millis: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(millis)
        .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use pacific_doc::MessageStatus;

    fn sample_header(chat_id: &str) -> ThreadReadHeader {
        ThreadReadHeader {
            chat_id: chat_id.into(),
            title: Some("Meta-harness refactor".into()),
            device_id: "dev-mac".into(),
            space_id: Some("sp-1".into()),
            status: "completed".into(),
            harness: Some("claude-code".into()),
            model: Some("claude-opus-4".into()),
            branch: Some("feat/meta".into()),
            parent_chat_id: None,
            root_chat_id: Some(chat_id.into()),
            depth: 0,
            tree_path: None,
            created_at_iso: Some("2026-12-24T10:00:00Z".into()),
            last_activity_iso: Some("2026-12-24T11:00:00Z".into()),
            labels: vec!["wave-2a".into()],
        }
    }

    fn text_entry(id: &str, role: MessageRole, text: &str, ts_ms: i64) -> SessionMessageEntry {
        SessionMessageEntry {
            id: id.into(),
            role,
            parts: vec![MessagePart::Text {
                id: format!("{id}-t"),
                text: text.into(),
            }],
            created_at: ts_ms,
            device_id: "dev-mac".into(),
            status: Some(MessageStatus::Complete),
            continuation_of: None,
            duration_ms: None,
            reactions: Vec::new(),
        }
    }

    fn tool_part(
        id: &str,
        call: ToolCall,
        is_error: bool,
        exit_code: Option<i32>,
        output: Option<&str>,
    ) -> MessagePart {
        MessagePart::Tool {
            id: id.into(),
            call,
            is_error,
            resolved: true,
            output: output.map(str::to_owned),
            diff: None,
            output_ref: None,
            output_bytes: output.map(|o| o.len() as u64),
            diff_ref: None,
            diff_stats: None,
            subagent_ref: None,
            subagent_status: None,
            subagent_tail: None,
            preview_paths: Vec::new(),
            exit_code,
            output_truncated: false,
            output_lines: None,
            review: None,
            threads: Vec::new(),
            privacy_suppressed: false,
            execution_key: None,
        }
    }

    #[test]
    fn compact_mode_achieves_high_compression_and_replaces_media() {
        let base_ts = 1_766_570_400_000i64;
        let huge_output = "log line with verbose stack trace details\n".repeat(400);
        let huge_text = "Detailed reasoning and long analysis payload. ".repeat(200);
        let mut entries = Vec::new();
        for i in 0..120 {
            let mut parts = vec![MessagePart::Text {
                id: format!("t-{i}"),
                text: format!("Message {i}: {huge_text}"),
            }];
            if i == 115 {
                parts.push(MessagePart::Image {
                    id: "img-1".into(),
                    path: "/uploads/shot.png".into(),
                    name: "shot.png".into(),
                    mime_type: "image/png".into(),
                });
                parts.push(MessagePart::Tool {
                    id: "tool-big".into(),
                    call: ToolCall::Exec {
                        command: "cargo test".into(),
                    },
                    is_error: false,
                    resolved: true,
                    output: Some(huge_output.clone()),
                    diff: None,
                    output_ref: Some("chat-1/tool-big".into()),
                    output_bytes: Some(huge_output.len() as u64),
                    diff_ref: Some("chat-1/tool-big.diff".into()),
                    diff_stats: None,
                    subagent_ref: None,
                    subagent_status: None,
                    subagent_tail: None,
                    preview_paths: vec![],
                    exit_code: Some(0),
                    output_truncated: true,
                    output_lines: Some(400),
                    review: None,
                    threads: vec![],
                    privacy_suppressed: false,
                    execution_key: None,
                });
            }
            entries.push(SessionMessageEntry {
                id: format!("m-{i}"),
                role: if i % 2 == 0 {
                    MessageRole::User
                } else {
                    MessageRole::Assistant
                },
                parts,
                created_at: base_ts + i * 1_000,
                device_id: "dev-mac".into(),
                status: Some(MessageStatus::Complete),
                continuation_of: None,
                duration_ms: None,
                reactions: Vec::new(),
            });
        }

        let raw_bytes = serde_json::to_vec(&entries).unwrap().len();
        let res = read_thread_sync(
            sample_header("chat-1"),
            &entries,
            vec![ThreadChildSummary {
                chat_id: "child-1".into(),
                title: Some("Subtask".into()),
                status: "done".into(),
                tree_path: Some("1".into()),
                depth: 1,
            }],
            vec!["reports/plan.md".into()],
            &ReadThreadOptions::default(),
        );
        let compact_bytes = serde_json::to_vec(&res).unwrap().len();

        assert_eq!(res.mode, ReadThreadMode::Compact);
        assert_eq!(res.total_messages, 120);
        assert_eq!(res.returned, 12);
        assert_eq!(res.messages[0].index, 108);
        assert_eq!(res.messages[11].index, 119);
        assert!(res.omitted_chars > 900_000);
        assert_eq!(res.artifact_paths, vec!["reports/plan.md"]);
        assert_eq!(res.children_summary.len(), 1);
        let msg115 = res.messages.iter().find(|m| m.index == 115).unwrap();
        assert!(msg115.media_pointers.iter().any(|p| p.contains("/uploads/shot.png")));
        assert!(msg115.media_pointers.iter().any(|p| p.contains("chat-1/tool-big")));
        assert!(msg115.media_pointers.iter().any(|p| p.contains("chat-1/tool-big.diff")));
        assert!(
            raw_bytes / compact_bytes >= 50,
            "expected >=50x compression, got {}x (raw={raw_bytes}, compact={compact_bytes})",
            raw_bytes / compact_bytes
        );
    }

    #[test]
    fn slice_mode_supports_negative_start_role_glob_and_continuations() {
        let base_ts = 1_766_570_400_000i64;
        let mut cont = text_entry("m-1-cont", MessageRole::Assistant, "second half", base_ts + 1_500);
        cont.continuation_of = Some("m-1".into());
        let entries = vec![
            text_entry("m-0", MessageRole::User, "first user", base_ts),
            text_entry("m-1", MessageRole::Assistant, "first half", base_ts + 1_000),
            cont,
            SessionMessageEntry {
                id: "m-2".into(),
                role: MessageRole::Assistant,
                parts: vec![tool_part(
                    "t-err",
                    ToolCall::Exec {
                        command: "cargo check".into(),
                    },
                    true,
                    Some(101),
                    Some("compile failed"),
                )],
                created_at: base_ts + 2_000,
                device_id: "dev-mac".into(),
                status: Some(MessageStatus::Complete),
                continuation_of: None,
                duration_ms: None,
                reactions: Vec::new(),
            },
            text_entry("m-3", MessageRole::User, "second user", base_ts + 3_000),
        ];

        // Negative start from end.
        let tail = read_thread_sync(
            sample_header("chat-slice"),
            &entries,
            vec![],
            vec![],
            &ReadThreadOptions {
                mode: ReadThreadMode::Slice,
                start: Some(-2),
                limit: Some(2),
                ..Default::default()
            },
        );
        assert_eq!(tail.total_messages, 4);
        assert_eq!(tail.returned, 2);
        assert_eq!(tail.messages[0].id, "m-2");
        assert_eq!(tail.messages[1].id, "m-3");

        // Role glob for error only.
        let errs = read_thread_sync(
            sample_header("chat-slice"),
            &entries,
            vec![],
            vec![],
            &ReadThreadOptions {
                mode: ReadThreadMode::Slice,
                role_glob: Some("error".into()),
                ..Default::default()
            },
        );
        assert_eq!(errs.returned, 1);
        assert_eq!(errs.messages[0].id, "m-2");

        // Continuation folded cleanly.
        let assistant = read_thread_sync(
            sample_header("chat-slice"),
            &entries,
            vec![],
            vec![],
            &ReadThreadOptions {
                mode: ReadThreadMode::Slice,
                role_glob: Some("assistant".into()),
                limit: Some(1),
                ..Default::default()
            },
        );
        assert_eq!(assistant.returned, 1);
        assert_eq!(assistant.messages[0].text, "first half\n\nsecond half");
    }

    #[test]
    fn search_mode_regex_context_window_and_invalid_regex_fallback() {
        let base_ts = 1_766_570_400_000i64;
        let entries = vec![
            text_entry("m-0", MessageRole::User, "setup workspace", base_ts),
            text_entry("m-1", MessageRole::Assistant, "encountered timeout after 30s", base_ts + 1_000),
            text_entry("m-2", MessageRole::User, "bump retry limit", base_ts + 2_000),
        ];

        let res = read_thread_sync(
            sample_header("chat-search"),
            &entries,
            vec![],
            vec![],
            &ReadThreadOptions {
                mode: ReadThreadMode::Search,
                pattern: Some(r"timeout\s+after\s+\d+s".into()),
                ..Default::default()
            },
        );
        assert_eq!(res.returned, 1);
        assert!(res.note.is_none());
        let m = &res.matches[0];
        assert_eq!(m.index, 1);
        assert_eq!(m.matched_lines, vec!["encountered timeout after 30s"]);
        assert_eq!(m.context_before.as_ref().unwrap().index, 0);
        assert_eq!(m.context_after.as_ref().unwrap().index, 2);

        let fallback = read_thread_sync(
            sample_header("chat-search"),
            &entries,
            vec![],
            vec![],
            &ReadThreadOptions {
                mode: ReadThreadMode::Search,
                pattern: Some("[invalid(regex".into()),
                ..Default::default()
            },
        );
        assert_eq!(fallback.returned, 0);
        assert!(fallback.note.as_deref().unwrap_or("").contains("fell back"));
    }


    #[test]
    fn strip_inline_data_uris_handles_multibyte_utf8_at_scan_boundary() {
        // Place a 2-byte UTF-8 char straddling offset mime_start + 64 (63 ASCII bytes + 'é').
        let padding = "a".repeat(63);
        let input = format!("prefix data:{padding}é;base64,ABCDEFGHIJKLMNOPQRSTUVWXYZ012345");
        let (cleaned, _) = strip_inline_data_uris(&input, None);
        assert!(cleaned.contains("é;base64,"));

        // Also test a 3-byte UTF-8 char straddling mime_start + 64.
        let padding2 = "b".repeat(62);
        let input2 = format!("data:{padding2}中;base64,ABCDEFGHIJKLMNOPQRSTUVWXYZ012345");
        let (cleaned2, _) = strip_inline_data_uris(&input2, None);
        assert!(cleaned2.contains("中;base64,"));
    }

    #[test]
    fn fold_continuations_chains_multiple_hops_into_root() {
        let base_ts = 1_766_570_400_000i64;
        let mut m2 = text_entry("m-2", MessageRole::Assistant, "part 2", base_ts + 1_000);
        m2.continuation_of = Some("m-1".into());
        let mut m3 = text_entry("m-3", MessageRole::Assistant, "part 3", base_ts + 2_000);
        m3.continuation_of = Some("m-2".into());
        let entries = vec![
            text_entry("m-1", MessageRole::Assistant, "part 1", base_ts),
            m2,
            m3,
        ];
        let folded = fold_continuations(&entries);
        assert_eq!(folded.len(), 1);
        assert_eq!(folded[0].id, "m-1");
        assert_eq!(folded[0].parts.len(), 3);
    }





    #[test]
    fn fold_continuations_handles_out_of_order_and_cycles() {
        let base_ts = 1_766_570_400_000i64;
        let mut m2 = text_entry("m-2", MessageRole::Assistant, "part 2", base_ts + 1_000);
        m2.continuation_of = Some("m-1".into());
        let mut m3 = text_entry("m-3", MessageRole::Assistant, "part 3", base_ts + 2_000);
        m3.continuation_of = Some("m-2".into());
        let m1 = text_entry("m-1", MessageRole::Assistant, "part 1", base_ts);

        let folded = fold_continuations(&[m3, m2, m1]);
        assert_eq!(folded.len(), 1);
        assert_eq!(folded[0].id, "m-1");
        let joined = collect_plain_text(&folded[0]);
        assert_eq!(joined, "part 1\npart 2\npart 3");

        // Cycle must terminate deterministically without losing entries.
        let mut a = text_entry("a", MessageRole::Assistant, "A", base_ts);
        a.continuation_of = Some("b".into());
        let mut b = text_entry("b", MessageRole::Assistant, "B", base_ts + 1_000);
        b.continuation_of = Some("a".into());
        let cycled = fold_continuations(&[a, b]);
        assert_eq!(cycled.len(), 1);
        assert_eq!(cycled[0].parts.len(), 2);
    }

    #[test]
    fn search_mode_strips_inline_data_uris_before_matching() {
        let base_ts = 1_766_570_400_000i64;
        let payload = "SECRETBASE64PAYLOADXYZ1234567890";
        let entries = vec![text_entry(
            "m-0",
            MessageRole::Assistant,
            &format!("caption before data:image/png;base64,{payload} after"),
            base_ts,
        )];

        let hit_secret = read_thread_sync(
            sample_header("chat-img"),
            &entries,
            vec![],
            vec![],
            &ReadThreadOptions {
                mode: ReadThreadMode::Search,
                pattern: Some("SECRETBASE64PAYLOAD".into()),
                ..Default::default()
            },
        );
        assert_eq!(hit_secret.returned, 0);

        let hit_caption = read_thread_sync(
            sample_header("chat-img"),
            &entries,
            vec![],
            vec![],
            &ReadThreadOptions {
                mode: ReadThreadMode::Search,
                pattern: Some("caption".into()),
                ..Default::default()
            },
        );
        assert_eq!(hit_caption.returned, 1);
        let matched = &hit_caption.matches[0].matched_lines[0];
        assert!(matched.contains("[inline image/png omitted]"));
        assert!(!matched.contains(payload));
    }

    fn chat(texts: &[&str]) -> Vec<SessionMessageEntry> {
        texts
            .iter()
            .enumerate()
            .map(|(i, text)| {
                let role = if i % 2 == 0 { MessageRole::User } else { MessageRole::Assistant };
                text_entry(&format!("m-{i}"), role, text, 1_766_570_400_000 + i as i64 * 60_000)
            })
            .collect()
    }

    #[test]
    fn extract_lists_matches_oldest_first_without_judging_them() {
        let entries = chat(&[
            "Which port should the gateway listen on?",
            "The gateway port is 8080.",
            "Unrelated: rename the logo file.",
            "Done, the logo is renamed.",
            "Moved the gateway to port 9313, 8080 clashed with Jenkins.",
            "Thanks, tests are green.",
        ]);
        let got = extract_structured_evidence(&entries, "What port does the gateway use?");
        let order: Vec<usize> = got.matches.iter().map(|m| m.message_index).collect();
        assert_eq!(order, [0, 1, 4]);
        assert!(got.guidance.contains("1 newer message does not match"), "{}", got.guidance);
        let shown = serde_json::to_string(&got).unwrap().to_lowercase();
        assert!(!shown.contains("authoritative") && !shown.contains("supersede"), "{shown}");
    }

    #[test]
    fn extract_keeps_the_newest_matches_when_older_ones_match_better() {
        let mut texts = vec!["The retry limit for upload jobs is five, retry upload jobs five times"; 20];
        texts.push("Make the retry count seven.");
        let got = extract_structured_evidence(&chat(&texts), "What is the retry limit for upload jobs?");
        assert_eq!(got.matches.last().unwrap().excerpt, "Make the retry count seven.");
        assert!(got.matches.len() <= EXTRACT_BEST_MATCHES + EXTRACT_NEWEST_MATCHES);
    }

    #[test]
    fn extract_flags_a_message_whose_tool_failed_instead_of_dropping_it() {
        let mut entries = chat(&["What queue do we use?", "Switching the job queue to RabbitMQ."]);
        entries[1].parts.push(tool_part(
            "edit",
            ToolCall::EditFile { path: "src/queue.rs".into(), old_string: None, new_string: None },
            true,
            Some(1),
            Some("permission denied"),
        ));
        let got = extract_structured_evidence(&entries, "job queue");
        assert_eq!(got.matches.last().unwrap().failed_tools, 1);
        assert_eq!(got.failed_attempts.len(), 1);
    }

    #[test]
    fn extract_shows_the_part_of_a_long_message_that_answers() {
        let filler = "Checked another module and found nothing worth noting.\n".repeat(60);
        let long = format!("{filler}The signing algorithm is now Ed25519.\n{filler}");
        let got = extract_structured_evidence(&chat(&[&long]), "Which algorithm signs tokens?");
        assert!(got.matches[0].excerpt.contains("Ed25519"), "{}", got.matches[0].excerpt);
        assert!(got.matches[0].excerpt.chars().count() <= EXTRACT_EXCERPT_CHARS + 2);
    }

    #[test]
    fn extract_says_so_when_no_message_uses_the_words() {
        let got = extract_structured_evidence(&chat(&["Hello", "Went with Postgres."]), "storage backend?");
        assert_eq!(got.matches.len(), 2);
        assert!(got.guidance.starts_with("No message uses the question's words"));
    }

    #[test]
    fn extract_ignores_compaction_summaries() {
        let mut entries = chat(&["Compaction summary: the port is 8080.", "The port is 9313."]);
        entries[0].role = MessageRole::System;
        let got = extract_structured_evidence(&entries, "which port");
        assert_eq!(got.matches.len(), 1);
        assert_eq!(got.matches[0].message_index, 1);
    }
}

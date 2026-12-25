//! Compact thread reader, history slicer, regex searcher, and Amp-style `read_thread` v2
//! chronological evidence extractor with supersession & failed-attempt resolution.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::OnceLock;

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

/// System prompt for the `read_thread` v2 specialist extraction backend encoding
/// Amp's three exactness invariants.
pub const READ_THREAD_V2_SYSTEM_PROMPT: &str = "\
You are a precision thread-reading extraction specialist.\n\
Answer the user's question about the conversation strictly following these three exactness invariants:\n\
1. Never stop at the first relevant hit; inspect newer messages that revise, supersede, revert, or contradict earlier statements.\n\
2. Tool calls record attempted actions, not outcomes; check `is_error`, `exit_code`, and actual output before believing an edit or command succeeded.\n\
3. Use compaction summaries only for orientation; inspect original messages for exact code, commands, flags, requirements, chronology, and verification.";

/// Optional async LLM backend used by `ReadThreadMode::Extract` to synthesize prose
/// from the deterministic chronological evidence pre-filter.
#[async_trait::async_trait]
pub trait ThreadExtractorBackend: Send + Sync {
    async fn extract(&self, system_prompt: &str, user_prompt: &str) -> Result<String, String>;
}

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

/// Authoritative evidence snippet extracted from the conversation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceItem {
    pub message_index: usize,
    pub role: String,
    pub created_at_iso: String,
    pub excerpt: String,
    pub score: f64,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub referenced_paths: Vec<String>,
}

/// Earlier statement or attempt marked as superseded, revised, or reverted by a newer message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SupersededEvidence {
    pub message_index: usize,
    pub created_at_iso: String,
    pub excerpt: String,
    pub superseded_by_index: usize,
    pub reason: String,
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

/// Structured output produced by `ReadThreadMode::Extract` (`read_thread` v2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractedThreadAnswer {
    pub answer: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub authoritative_evidence: Vec<EvidenceItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub superseded_or_reverted: Vec<SupersededEvidence>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed_attempts: Vec<FailedAttempt>,
    pub inspected_messages: usize,
    pub total_messages: usize,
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

/// Reads a thread using any of the 4 modes, optionally delegating final prose synthesis
/// in `Extract` mode to a `ThreadExtractorBackend`.
pub async fn read_thread(
    header: ThreadReadHeader,
    entries: &[SessionMessageEntry],
    children_summary: Vec<ThreadChildSummary>,
    artifact_paths: Vec<String>,
    options: &ReadThreadOptions,
    extractor: Option<&dyn ThreadExtractorBackend>,
) -> ReadThreadResult {
    let mut result = read_thread_sync(
        header,
        entries,
        children_summary,
        artifact_paths,
        options,
    );
    if options.mode == ReadThreadMode::Extract
        && let Some(backend) = extractor
        && let Some(extracted) = &mut result.extracted
    {
        let question = options.question.as_deref().unwrap_or("");
        let user_prompt = build_extractor_user_prompt(question, extracted);
        match backend.extract(READ_THREAD_V2_SYSTEM_PROMPT, &user_prompt).await {
            Ok(prose) if !prose.trim().is_empty() => {
                extracted.answer = prose.trim().to_owned();
            }
            Ok(_) => {}
            Err(err) => {
                result.note = Some(format!(
                    "extractor backend unavailable; returned deterministic evidence ({err})"
                ));
            }
        }
    }
    result
}

/// Synchronous entry point supporting `Compact`, `Slice`, `Search`, and deterministic `Extract`.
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
            let returned_chars: usize = extracted.answer.len()
                + extracted
                    .authoritative_evidence
                    .iter()
                    .map(|e| e.excerpt.len())
                    .sum::<usize>();
            result.returned = extracted.authoritative_evidence.len();
            result.omitted_chars = total_raw.saturating_sub(returned_chars);
            result.extracted = Some(extracted);
        }
    }

    result
}

/// Deterministic chronological evidence extraction and supersession/reversion resolver
/// implementing Amp's `read_thread` v2 invariants without requiring an external LLM.
pub fn extract_structured_evidence(
    entries: &[SessionMessageEntry],
    question: &str,
) -> ExtractedThreadAnswer {
    let folded = fold_continuations(entries);
    let total_messages = folded.len();
    let terms = extract_question_terms(question);
    let phrase_lower = {
        let trimmed = question.trim().to_ascii_lowercase();
        (trimmed.len() >= 4 && trimmed.contains(' ')).then_some(trimmed)
    };

    #[derive(Clone)]
    struct Analyzed {
        index: usize,
        role: String,
        created_at_iso: String,
        text: String,
        text_lower: String,
        is_compaction: bool,
        referenced_paths: Vec<String>,
        written_paths: Vec<String>,
        failed_tools: Vec<FailedAttempt>,
        succeeded_writes: Vec<String>,
        is_failed_only: bool,
        has_supersession_marker: bool,
        supersession_hint: Option<String>,
        has_reversion_marker: bool,
        overlap_terms: HashSet<String>,
        score: f64,
    }

    let mut analyzed: Vec<Analyzed> = Vec::with_capacity(total_messages);
    let mut all_failed: Vec<FailedAttempt> = Vec::new();

    for (idx, msg) in folded.iter().enumerate() {
        let text = collect_plain_text(msg);
        let text_lower = text.to_ascii_lowercase();
        let is_compaction = is_compaction_summary(msg.role, &text_lower);
        let mut referenced_paths: Vec<String> = extract_text_paths(&text);
        let mut written_paths: Vec<String> = Vec::new();
        let mut succeeded_writes: Vec<String> = Vec::new();
        let mut has_succeeded_write = false;
        let mut has_failed_write = false;
        let mut has_succeeded_verification = false;
        let mut failed_tools: Vec<FailedAttempt> = Vec::new();

        for part in &msg.parts {
            if let MessagePart::Tool {
                call,
                is_error,
                resolved,
                output,
                exit_code,
                ..
            } = part
            {
                let tool_label = short_tool_name(call);
                let tool_path = tool_call_path(call);
                if let Some(p) = &tool_path {
                    push_unique(&mut referenced_paths, p.clone());
                    if is_write_tool(call) {
                        push_unique(&mut written_paths, p.clone());
                    }
                }
                let failed = *is_error || exit_code.is_some_and(|c| c != 0);
                if failed {
                    if is_write_tool(call) {
                        has_failed_write = true;
                    }
                    let out_excerpt = output
                        .as_deref()
                        .map(|o| clip_chars(o.trim(), 220))
                        .unwrap_or_default();
                    let attempt = FailedAttempt {
                        message_index: idx,
                        tool: tool_label,
                        exit_code: *exit_code,
                        is_error: *is_error,
                        summary: format_tool_line(call, *is_error, *resolved, *exit_code, None).summary,
                        output_excerpt: out_excerpt,
                    };
                    failed_tools.push(attempt.clone());
                    all_failed.push(attempt);
                } else if *resolved && is_write_tool(call) {
                    has_succeeded_write = true;
                    if let Some(p) = tool_path {
                        push_unique(&mut succeeded_writes, p);
                    }
                } else if *resolved && is_verification_tool(call) {
                    has_succeeded_verification = true;
                }
            }
        }
        let is_failed_only = !failed_tools.is_empty()
            && !has_succeeded_write
            && (!has_succeeded_verification || has_failed_write);

        let msg_tokens = extract_topic_terms(&text_lower);
        let overlap_terms: HashSet<String> = if terms.is_empty() {
            msg_tokens.clone()
        } else {
            terms.intersection(&msg_tokens).cloned().collect()
        };

        let mut score = 0.0f64;
        if terms.is_empty() {
            // No specific question: favor substantive recent non-compaction messages.
            if !text.trim().is_empty() {
                score = 1.0 + (idx as f64 / total_messages.max(1) as f64);
            }
        } else {
            score += overlap_terms.len() as f64 * 2.5;
            if let Some(phrase) = &phrase_lower
                && text_lower.contains(phrase.as_str())
            {
                score += 4.0;
            }
            for path in &referenced_paths {
                let p_low = path.to_ascii_lowercase();
                if terms.iter().any(|t| p_low.contains(t.as_str())) {
                    score += 3.0;
                }
            }
        }
        if is_compaction {
            // Invariant 3: compaction summaries are for orientation only.
            score *= 0.25;
        }

        let (has_supersession_marker, supersession_hint) = detect_supersession_marker(&text_lower);
        let has_reversion_marker = detect_reversion_marker(&text_lower);

        analyzed.push(Analyzed {
            index: idx,
            role: role_str(msg.role).to_owned(),
            created_at_iso: iso_ts(msg.created_at),
            text,
            text_lower,
            is_compaction,
            referenced_paths,
            written_paths,
            failed_tools,
            succeeded_writes,
            is_failed_only,
            has_supersession_marker,
            supersession_hint,
            has_reversion_marker,
            overlap_terms,
            score,
        });
    }

    // Track supersession/reversion pairs: earlier index -> (later index, reason).
    let mut superseded_map: BTreeMap<usize, (usize, String)> = BTreeMap::new();

    for j in 0..analyzed.len() {
        let later = &analyzed[j];
        if later.is_compaction || later.is_failed_only {
            // Compaction summaries and failed-only tool messages never supersede earlier valid statements.
            continue;
        }

        for i in 0..j {
            let earlier = &analyzed[i];
            if earlier.is_compaction {
                continue;
            }
            if earlier.score <= 0.0 && earlier.written_paths.is_empty() {
                continue;
            }

            let shared_paths: Vec<&String> = earlier
                .referenced_paths
                .iter()
                .filter(|p| later.referenced_paths.iter().any(|lp| paths_match(p, lp)))
                .collect();
            let shared_written_paths: Vec<&String> = earlier
                .written_paths
                .iter()
                .filter(|p| later.succeeded_writes.iter().any(|lp| paths_match(p, lp)))
                .collect();
            let shared_topic = !earlier.overlap_terms.is_empty()
                && !later.overlap_terms.is_empty()
                && earlier
                    .overlap_terms
                    .intersection(&later.overlap_terms)
                    .next()
                    .is_some();

            let earlier_msg_terms = extract_topic_terms(&earlier.text_lower);
            let later_msg_terms = extract_topic_terms(&later.text_lower);
            let general_overlap = earlier_msg_terms
                .intersection(&later_msg_terms)
                .count();

            let reason = if later.has_reversion_marker
                && (!shared_paths.is_empty() || shared_topic || general_overlap >= 2)
            {
                Some(format!(
                    "reverted by later message #{}",
                    later.index
                ))
            } else if later.has_supersession_marker
                && (!shared_paths.is_empty()
                    || shared_topic
                    || (later.score > 0.0 && general_overlap >= 1))
            {
                let hint = later
                    .supersession_hint
                    .as_deref()
                    .unwrap_or("revision marker");
                Some(format!(
                    "superseded by message #{} ({hint})",
                    later.index
                ))
            } else if !shared_written_paths.is_empty() && earlier.failed_tools.is_empty() {
                Some(format!(
                    "later succeeded edit to {} in message #{}",
                    shared_written_paths[0], later.index
                ))
            } else if !shared_written_paths.is_empty() && !earlier.failed_tools.is_empty() {
                Some(format!(
                    "earlier failed attempt on {} followed by succeeded edit in message #{}",
                    shared_written_paths[0], later.index
                ))
            } else if !earlier.failed_tools.is_empty() && later.score > 0.0 && later.has_supersession_marker {
                Some(format!("earlier failed attempt superseded by message #{}", later.index))
            } else {
                None
            };

            if let Some(reason) = reason {
                superseded_map.insert(i, (j, reason));
            }
        }
    }

    // Also handle the case where a message explicitly says it supersedes an earlier relevant
    // assistant proposal even when exact nouns changed (e.g. "switch to Redis instead of Memcached").
    if !terms.is_empty() {
        let mut last_authoritative_revision: Option<usize> = None;
        for a in analyzed.iter().rev() {
            if !a.is_compaction
                && !a.is_failed_only
                && (a.has_supersession_marker || a.has_reversion_marker)
                && a.score > 0.0
                && !superseded_map.contains_key(&a.index)
            {
                last_authoritative_revision = Some(a.index);
                break;
            }
        }
        if let Some(rev_idx) = last_authoritative_revision {
            for a in &analyzed {
                if a.index < rev_idx
                    && !a.is_compaction
                    && a.score >= 2.0
                    && !superseded_map.contains_key(&a.index)
                    && (a.role == "assistant" || a.role == "user")
                {
                    let hint = analyzed[rev_idx]
                        .supersession_hint
                        .as_deref()
                        .unwrap_or("later revision");
                    superseded_map.insert(
                        a.index,
                        (
                            rev_idx,
                            format!("superseded by later revision in message #{rev_idx} ({hint})"),
                        ),
                    );
                }
            }
        }
    }

    let mut superseded_or_reverted: Vec<SupersededEvidence> = Vec::new();
    for (&earlier_idx, (later_idx, reason)) in &superseded_map {
        let item = &analyzed[earlier_idx];
        let excerpt = build_evidence_excerpt(&item.text, &item.failed_tools, 240);
        superseded_or_reverted.push(SupersededEvidence {
            message_index: earlier_idx,
            created_at_iso: item.created_at_iso.clone(),
            excerpt,
            superseded_by_index: *later_idx,
            reason: reason.clone(),
        });
    }

    const MAX_SUPERSEDED_ITEMS: usize = 20;
    if superseded_or_reverted.len() > MAX_SUPERSEDED_ITEMS {
        let drop_count = superseded_or_reverted.len() - MAX_SUPERSEDED_ITEMS;
        superseded_or_reverted.drain(..drop_count);
    }

    // Build authoritative evidence from non-superseded, non-compaction, non-failed-only messages.
    let mut auth_candidates: Vec<&Analyzed> = analyzed
        .iter()
        .filter(|a| {
            !a.is_compaction
                && !a.is_failed_only
                && !superseded_map.contains_key(&a.index)
                && (a.score > 0.0 || (terms.is_empty() && !a.text.trim().is_empty()))
                && (!a.text.trim().is_empty() || !a.succeeded_writes.is_empty())
        })
        .collect();

    // When a question paraphrases without exact keyword overlap, fall back to the most recent
    // non-compaction, non-superseded original messages so downstream extractors still see the
    // authoritative chronology instead of an empty prompt.
    let used_fallback = auth_candidates.is_empty() && !terms.is_empty();
    if used_fallback {
        auth_candidates = analyzed
            .iter()
            .filter(|a| {
                !a.is_compaction
                    && !a.is_failed_only
                    && !superseded_map.contains_key(&a.index)
                    && (!a.text.trim().is_empty() || !a.succeeded_writes.is_empty())
            })
            .rev()
            .take(6)
            .collect();
    }

    // Sort with recency-weighted authority so the latest authoritative state leads.
    auth_candidates.sort_by(|a, b| {
        let rev_bonus_a = if a.has_supersession_marker || a.has_reversion_marker {
            1.5
        } else {
            0.0
        };
        let rev_bonus_b = if b.has_supersession_marker || b.has_reversion_marker {
            1.5
        } else {
            0.0
        };
        let rec_a = a.index as f64 / total_messages.max(1) as f64;
        let rec_b = b.index as f64 / total_messages.max(1) as f64;
        let sa = a.score + rev_bonus_a + rec_a;
        let sb = b.score + rev_bonus_b + rec_b;
        sb.partial_cmp(&sa)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.index.cmp(&a.index))
    });
    auth_candidates.truncate(6);

    let authoritative_evidence: Vec<EvidenceItem> = auth_candidates
        .into_iter()
        .map(|a| {
            let reason = if a.has_reversion_marker {
                "latest authoritative state (reversion)"
            } else if a.has_supersession_marker {
                "latest authoritative state (supersedes earlier statement)"
            } else if !a.succeeded_writes.is_empty() {
                "verified succeeded edit/write"
            } else if used_fallback {
                "recent original message (no exact keyword match)"
            } else {
                "relevant original message"
            };
            EvidenceItem {
                message_index: a.index,
                role: a.role.clone(),
                created_at_iso: a.created_at_iso.clone(),
                excerpt: build_evidence_excerpt(&a.text, &a.failed_tools, 360),
                score: a.score,
                reason: reason.to_owned(),
                referenced_paths: a.referenced_paths.clone(),
            }
        })
        .collect();

    // Cap failed attempts while keeping question-relevant ones first.
    all_failed.sort_by(|a, b| {
        let rel_a = failed_relevance(a, &terms);
        let rel_b = failed_relevance(b, &terms);
        rel_b
            .cmp(&rel_a)
            .then_with(|| b.message_index.cmp(&a.message_index))
    });
    all_failed.truncate(20);

    let answer = compose_deterministic_answer(
        question,
        &authoritative_evidence,
        &superseded_or_reverted,
        &all_failed,
    );

    ExtractedThreadAnswer {
        answer,
        authoritative_evidence,
        superseded_or_reverted,
        failed_attempts: all_failed,
        inspected_messages: total_messages,
        total_messages,
    }
}

fn compose_deterministic_answer(
    question: &str,
    authoritative: &[EvidenceItem],
    superseded: &[SupersededEvidence],
    failed: &[FailedAttempt],
) -> String {
    let mut lines: Vec<String> = Vec::new();
    if let Some(latest) = authoritative.first() {
        lines.push(format!(
            "Latest authoritative state (message #{} [{}]): {}",
            latest.message_index, latest.role, latest.excerpt
        ));
        for extra in authoritative.iter().skip(1).take(2) {
            lines.push(format!(
                "Supporting evidence (message #{} [{}]): {}",
                extra.message_index, extra.role, extra.excerpt
            ));
        }
    } else if !question.trim().is_empty() {
        lines.push(format!(
            "No authoritative original messages matched `{}`.",
            question.trim()
        ));
    } else {
        lines.push("No substantive messages found in thread.".into());
    }

    if !superseded.is_empty() {
        let notes: Vec<String> = superseded
            .iter()
            .take(5)
            .map(|s| format!("#{} -> #{} ({})", s.message_index, s.superseded_by_index, s.reason))
            .collect();
        lines.push(format!("Superseded/reverted earlier hits: {}", notes.join("; ")));
    }
    if !failed.is_empty() {
        let notes: Vec<String> = failed
            .iter()
            .take(5)
            .map(|f| {
                let code = f
                    .exit_code
                    .map(|c| format!("exit {c}"))
                    .unwrap_or_else(|| "error".into());
                format!("#{} {} ({code})", f.message_index, f.summary)
            })
            .collect();
        lines.push(format!("Failed tool attempts: {}", notes.join("; ")));
    }
    lines.join("\n")
}

fn build_extractor_user_prompt(question: &str, extracted: &ExtractedThreadAnswer) -> String {
    let mut out = String::new();
    out.push_str(&format!("Question: {}\n\n", question.trim()));
    out.push_str("## Authoritative Evidence (latest non-superseded original messages)\n");
    for item in &extracted.authoritative_evidence {
        out.push_str(&format!(
            "- [msg #{} {} {}] ({}): {}\n",
            item.message_index, item.role, item.created_at_iso, item.reason, item.excerpt
        ));
    }
    if !extracted.superseded_or_reverted.is_empty() {
        out.push_str("\n## Superseded or Reverted Earlier Messages\n");
        for item in &extracted.superseded_or_reverted {
            out.push_str(&format!(
                "- [msg #{} -> #{}] ({}): {}\n",
                item.message_index, item.superseded_by_index, item.reason, item.excerpt
            ));
        }
    }
    if !extracted.failed_attempts.is_empty() {
        out.push_str("\n## Failed Tool Attempts\n");
        for item in &extracted.failed_attempts {
            out.push_str(&format!(
                "- [msg #{}] {} (is_error={}, exit_code={:?}): {}\n",
                item.message_index, item.summary, item.is_error, item.exit_code, item.output_excerpt
            ));
        }
    }
    out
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

fn is_write_tool(call: &ToolCall) -> bool {
    matches!(
        call,
        ToolCall::WriteFile { .. } | ToolCall::EditFile { .. } | ToolCall::ApplyPatch { .. }
    )
}

fn split_shell_segments(command: &str) -> Vec<&str> {
    let bytes = command.as_bytes();
    let mut segments = Vec::new();
    let mut start = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if !in_single && b == b'\\' {
            escaped = true;
            i += 1;
            continue;
        }
        if !in_double && b == b'\'' {
            in_single = !in_single;
            i += 1;
            continue;
        }
        if !in_single && b == b'"' {
            in_double = !in_double;
            i += 1;
            continue;
        }
        if !in_single && !in_double {
            if b == b';' || b == b'\n' {
                segments.push(&command[start..i]);
                i += 1;
                start = i;
                continue;
            }
            if b == b'&' || b == b'|' {
                if i + 1 < bytes.len() && bytes[i + 1] == b {
                    segments.push(&command[start..i]);
                    i += 2;
                    start = i;
                    continue;
                }
                if b == b'|' {
                    segments.push(&command[start..i]);
                    i += 1;
                    start = i;
                    continue;
                }
            }
        }
        i += 1;
    }
    if start < bytes.len() {
        segments.push(&command[start..]);
    }
    segments
}

fn is_env_assignment(token: &str) -> bool {
    let Some((key, _)) = token.split_once('=') else {
        return false;
    };
    let mut chars = key.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn command_basename_lower(token: &str) -> String {
    let unquoted = token.trim_matches(|c| c == '"' || c == '\'');
    unquoted
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(unquoted)
        .to_ascii_lowercase()
}

fn is_verification_segment(segment: &str) -> bool {
    let trimmed = segment
        .trim()
        .trim_start_matches(['(', '{'])
        .trim();
    if trimmed.is_empty() {
        return false;
    }
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    let mut i = 0usize;
    while i < tokens.len() {
        let tok = tokens[i];
        if is_env_assignment(tok) {
            i += 1;
            continue;
        }
        let bin = command_basename_lower(tok);
        match bin.as_str() {
            "env" | "nice" | "time" | "sudo" | "npx" | "bunx" => {
                i += 1;
                while i < tokens.len() && (tokens[i].starts_with('-') || is_env_assignment(tokens[i]))
                {
                    i += 1;
                }
                continue;
            }
            "timeout" => {
                i += 1;
                while i < tokens.len() && tokens[i].starts_with('-') {
                    i += 1;
                }
                if i < tokens.len() {
                    i += 1;
                }
                continue;
            }
            "bundle" | "pnpm" if tokens.get(i + 1).is_some_and(|t| t.eq_ignore_ascii_case("exec")) => {
                i += 2;
                continue;
            }
            "poetry" | "uv" if tokens.get(i + 1).is_some_and(|t| t.eq_ignore_ascii_case("run")) => {
                i += 2;
                continue;
            }
            _ => break,
        }
    }
    let Some(&first) = tokens.get(i) else {
        return false;
    };
    let bin = command_basename_lower(first);
    let rest = &tokens[i + 1..];

    if matches!(
        bin.as_str(),
        "pytest"
            | "vitest"
            | "jest"
            | "mocha"
            | "rspec"
            | "tsc"
            | "mypy"
            | "eslint"
            | "rustc"
            | "ctest"
            | "tox"
            | "nox"
            | "phpunit"
            | "cargo-nextest"
            | "cargo-clippy"
    ) {
        return true;
    }

    let next_sub = |slice: &[&str]| -> Option<String> {
        slice
            .first()
            .map(|t| t.trim_matches(|c| c == '"' || c == '\'').to_ascii_lowercase())
    };
    match bin.as_str() {
        "cargo" => {
            let mut j = 0usize;
            if rest.get(j).is_some_and(|t| t.starts_with('+')) {
                j += 1;
            }
            next_sub(&rest[j..]).is_some_and(|sub| {
                matches!(
                    sub.as_str(),
                    "test" | "check" | "build" | "clippy" | "bench" | "doc" | "nextest"
                )
            })
        }
        "npm" | "pnpm" | "yarn" | "bun" => match next_sub(rest).as_deref() {
            Some("test" | "t" | "check" | "build" | "lint" | "typecheck" | "verify") => true,
            Some("run") => next_sub(&rest[1..]).is_some_and(|script| {
                matches!(
                    script.as_str(),
                    "test" | "check" | "build" | "lint" | "typecheck" | "verify"
                ) || script.starts_with("test:")
                    || script.starts_with("check:")
                    || script.starts_with("build:")
                    || script.starts_with("lint:")
            }),
            _ => false,
        },
        "go" => next_sub(rest).is_some_and(|sub| matches!(sub.as_str(), "test" | "build" | "vet" | "check")),
        "make" | "gmake" | "ninja" => {
            next_sub(rest).is_some_and(|sub| {
                matches!(sub.as_str(), "test" | "check" | "build" | "lint" | "verify" | "all")
            })
        }
        "dotnet" => next_sub(rest).is_some_and(|sub| matches!(sub.as_str(), "test" | "build")),
        "mvn" | "mvnw" | "gradle" | "gradlew" => next_sub(rest).is_some_and(|sub| {
            matches!(sub.as_str(), "test" | "check" | "build" | "verify" | "compile")
        }),
        "python" | "python3" => {
            next_sub(rest).as_deref() == Some("-m")
                && next_sub(&rest[1..]).is_some_and(|m| {
                    matches!(m.as_str(), "pytest" | "unittest" | "mypy" | "ruff")
                })
        }
        "ruff" => next_sub(rest).as_deref() == Some("check"),
        "mix" => next_sub(rest).is_some_and(|sub| matches!(sub.as_str(), "test" | "compile")),
        "zig" | "swift" => next_sub(rest).is_some_and(|sub| matches!(sub.as_str(), "test" | "build")),
        "deno" => next_sub(rest).is_some_and(|sub| matches!(sub.as_str(), "test" | "check" | "lint")),
        _ => false,
    }
}

fn is_verification_tool(call: &ToolCall) -> bool {
    let ToolCall::Exec { command } = call else {
        return false;
    };
    split_shell_segments(command)
        .into_iter()
        .any(is_verification_segment)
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

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

fn has_word_boundaries(text: &str, start: usize, end: usize, needle: &str) -> bool {
    let first_is_word = needle.chars().next().is_some_and(is_word_char);
    let last_is_word = needle.chars().next_back().is_some_and(is_word_char);
    let left_ok = !first_is_word || text[..start].chars().next_back().is_none_or(|c| !is_word_char(c));
    let right_ok = !last_is_word || text[end..].chars().next().is_none_or(|c| !is_word_char(c));
    left_ok && right_ok
}

fn is_negated_before(text: &str, match_start: usize) -> bool {
    let before = &text[..match_start];
    let clause = before
        .rsplit(['.', ';', '!', '?', ',', ':', '\n', '(', ')', '[', ']'])
        .next()
        .unwrap_or(before)
        .trim_end();
    if clause.is_empty() {
        return false;
    }

    let words: Vec<String> = clause
        .split_whitespace()
        .rev()
        .take(4)
        .map(|w| {
            w.replace('\u{2019}', "'")
                .trim_matches(|c: char| !c.is_alphanumeric() && c != '\'')
                .to_ascii_lowercase()
        })
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    if words.is_empty() {
        return false;
    }

    if words.last().map(String::as_str) == Some("no") {
        return true;
    }
    if words
        .windows(3)
        .any(|w| w[0] == "no" && w[1] == "need" && w[2] == "to")
    {
        return true;
    }

    const NEGATION_WORDS: &[&str] = &[
        "not",
        "didn't",
        "didnt",
        "haven't",
        "havent",
        "won't",
        "wont",
        "cannot",
        "can't",
        "cant",
        "don't",
        "dont",
        "never",
        "shouldn't",
        "mustn't",
        "wouldn't",
        "couldn't",
        "wasn't",
        "weren't",
        "isn't",
        "aren't",
        "avoid",
        "without",
    ];
    words.iter().any(|w| NEGATION_WORDS.contains(&w.as_str()))
}

fn contains_unnegated_marker(text_lower: &str, needle: &str) -> bool {
    let mut from = 0;
    while let Some(rel) = text_lower[from..].find(needle) {
        let start = from + rel;
        let end = start + needle.len();
        if has_word_boundaries(text_lower, start, end, needle)
            && !is_negated_before(text_lower, start)
        {
            return true;
        }
        let step = text_lower[start..].chars().next().map_or(1, char::len_utf8);
        from = start + step;
    }
    false
}

fn detect_supersession_marker(text_lower: &str) -> (bool, Option<String>) {
    const MARKERS: &[&str] = &[
        "actually",
        "instead",
        "superseded",
        "changed to",
        "switch to",
        "switched to",
        "don't use",
        "do not use",
        "no longer",
        "replaced with",
        "moved to",
        "updated to",
        "ignore earlier",
        "scratch that",
        "correction:",
        "final decision",
        "never mind",
    ];
    for marker in MARKERS {
        if contains_unnegated_marker(text_lower, marker) {
            return (true, Some((*marker).to_owned()));
        }
    }
    (false, None)
}

fn detect_reversion_marker(text_lower: &str) -> bool {
    const REVERT_MARKERS: &[&str] = &[
        "reverted",
        "revert",
        "rolled back",
        "rollback",
        "undid",
        "backed out",
    ];
    REVERT_MARKERS
        .iter()
        .any(|marker| contains_unnegated_marker(text_lower, marker))
}

fn extract_question_terms(question: &str) -> HashSet<String> {
    extract_topic_terms(&question.to_ascii_lowercase())
}

fn extract_topic_terms(text_lower: &str) -> HashSet<String> {
    const STOP: &[&str] = &[
        "the", "and", "for", "with", "that", "this", "from", "what", "when", "where", "which",
        "who", "how", "why", "did", "does", "was", "were", "are", "is", "be", "been", "being",
        "have", "has", "had", "will", "would", "could", "should", "can", "into", "about", "over",
        "after", "before", "then", "than", "also", "just", "only", "still", "our", "your", "their",
        "its", "not", "use", "used", "using", "we", "they", "it", "to", "of", "in", "on", "at",
        "by", "as", "an", "a", "or",
    ];
    let stop_set: HashSet<&str> = STOP.iter().copied().collect();
    text_lower
        .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-' && c != '.' && c != '/')
        .map(|s| s.trim_matches(|c: char| c == '.' || c == '-' || c == '/'))
        .filter(|s| s.len() >= 3 && !stop_set.contains(*s))
        .map(str::to_owned)
        .collect()
}

fn extract_text_paths(text: &str) -> Vec<String> {
    static PATH_RE: OnceLock<Regex> = OnceLock::new();
    let re = PATH_RE
        .get_or_init(|| Regex::new(r"\b(?:[a-zA-Z0-9_.-]+/)+[a-zA-Z0-9_.-]+\.[a-zA-Z0-9]{1,8}\b").unwrap());
    let mut paths = Vec::new();
    for m in re.find_iter(text) {
        push_unique(&mut paths, m.as_str().to_owned());
    }
    paths
}

fn paths_match(a: &str, b: &str) -> bool {
    let al = a.replace('\\', "/").to_ascii_lowercase();
    let bl = b.replace('\\', "/").to_ascii_lowercase();
    al == bl || al.ends_with(&format!("/{bl}")) || bl.ends_with(&format!("/{al}"))
}

fn failed_relevance(attempt: &FailedAttempt, terms: &HashSet<String>) -> usize {
    if terms.is_empty() {
        return 1;
    }
    let hay = format!("{} {}", attempt.summary, attempt.output_excerpt).to_ascii_lowercase();
    terms.iter().filter(|t| hay.contains(t.as_str())).count()
}

fn build_evidence_excerpt(text: &str, failed_tools: &[FailedAttempt], max_chars: usize) -> String {
    let trimmed = text.trim();
    if !trimmed.is_empty() {
        return clip_chars(trimmed, max_chars);
    }
    if let Some(f) = failed_tools.first() {
        return clip_chars(&f.summary, max_chars);
    }
    String::new()
}

fn push_unique(vec: &mut Vec<String>, item: String) {
    if !vec.iter().any(|existing| existing == &item) {
        vec.push(item);
    }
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
    fn extract_mode_resolves_adversarial_revisions_failed_edits_and_reversions() {
        let base_ts = 1_766_570_400_000i64;
        let entries = vec![
            text_entry(
                "m-0",
                MessageRole::System,
                "Compaction summary: Earlier we planned to use Memcached for the session cache.",
                base_ts,
            ),
            text_entry(
                "m-1",
                MessageRole::Assistant,
                "Initial plan: we will use Memcached for session cache in src/cache.rs.",
                base_ts + 1_000,
            ),
            SessionMessageEntry {
                id: "m-2".into(),
                role: MessageRole::Assistant,
                parts: vec![
                    MessagePart::Text {
                        id: "t-2".into(),
                        text: "Attempting to update src/cache.rs to Memcached.".into(),
                    },
                    tool_part(
                        "edit-fail",
                        ToolCall::EditFile {
                            path: "src/cache.rs".into(),
                            old_string: None,
                            new_string: None,
                        },
                        true,
                        Some(1),
                        Some("permission denied writing src/cache.rs"),
                    ),
                ],
                created_at: base_ts + 2_000,
                device_id: "dev-mac".into(),
                status: Some(MessageStatus::Complete),
                continuation_of: None,
                duration_ms: None,
                reactions: Vec::new(),
            },
            text_entry(
                "m-3",
                MessageRole::Assistant,
                "Actually, switch to Redis instead of Memcached for the session cache in src/cache.rs.",
                base_ts + 3_000,
            ),
            SessionMessageEntry {
                id: "m-4".into(),
                role: MessageRole::Assistant,
                parts: vec![
                    MessagePart::Text {
                        id: "t-4".into(),
                        text: "Final decision: reverted the Redis change and updated src/cache.rs to SQLite WAL cache with 60s TTL.".into(),
                    },
                    tool_part(
                        "edit-ok",
                        ToolCall::EditFile {
                            path: "src/cache.rs".into(),
                            old_string: None,
                            new_string: None,
                        },
                        false,
                        Some(0),
                        Some("updated src/cache.rs successfully"),
                    ),
                ],
                created_at: base_ts + 4_000,
                device_id: "dev-mac".into(),
                status: Some(MessageStatus::Complete),
                continuation_of: None,
                duration_ms: None,
                reactions: Vec::new(),
            },
        ];

        let extracted =
            extract_structured_evidence(&entries, "What session cache backend did we decide on for src/cache.rs?");
        assert_eq!(extracted.inspected_messages, 5);
        assert_eq!(extracted.total_messages, 5);

        // Final authoritative decision must be message #4 (SQLite WAL), NOT Memcached or Redis.
        assert!(!extracted.authoritative_evidence.is_empty());
        assert_eq!(extracted.authoritative_evidence[0].message_index, 4);
        assert!(extracted.answer.contains("SQLite WAL"));

        // Earlier plans (m-1 Memcached, m-2 failed edit, m-3 Redis) must be flagged as superseded/reverted.
        let sup_indices: HashSet<usize> = extracted
            .superseded_or_reverted
            .iter()
            .map(|s| s.message_index)
            .collect();
        assert!(sup_indices.contains(&1), "expected m-1 superseded: {:?}", extracted.superseded_or_reverted);
        assert!(sup_indices.contains(&3), "expected m-3 reverted: {:?}", extracted.superseded_or_reverted);

        // Failed tool attempt must be separated explicitly.
        assert_eq!(extracted.failed_attempts.len(), 1);
        assert_eq!(extracted.failed_attempts[0].message_index, 2);
        assert!(extracted.failed_attempts[0].is_error);
        assert_eq!(extracted.failed_attempts[0].exit_code, Some(1));
    }

    struct StubExtractor;

    #[async_trait::async_trait]
    impl ThreadExtractorBackend for StubExtractor {
        async fn extract(&self, system_prompt: &str, user_prompt: &str) -> Result<String, String> {
            assert_eq!(system_prompt, READ_THREAD_V2_SYSTEM_PROMPT);
            assert!(user_prompt.contains("SQLite WAL"));
            Ok("Final backend is SQLite WAL (60s TTL); earlier Memcached/Redis plans were reverted.".into())
        }
    }

    #[tokio::test]
    async fn extract_mode_delegates_to_optional_backend() {
        let base_ts = 1_766_570_400_000i64;
        let entries = vec![
            text_entry("m-0", MessageRole::Assistant, "Plan: use Memcached.", base_ts),
            text_entry(
                "m-1",
                MessageRole::Assistant,
                "Actually, switched to SQLite WAL with 60s TTL.",
                base_ts + 1_000,
            ),
        ];
        let res = read_thread(
            sample_header("chat-ext"),
            &entries,
            vec![],
            vec![],
            &ReadThreadOptions {
                mode: ReadThreadMode::Extract,
                question: Some("Which cache backend?".into()),
                ..Default::default()
            },
            Some(&StubExtractor),
        )
        .await;
        assert_eq!(
            res.extracted.unwrap().answer,
            "Final backend is SQLite WAL (60s TTL); earlier Memcached/Redis plans were reverted."
        );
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
    fn adversarial_failed_tool_and_marker_hardening() {
        let base_ts = 1_766_570_400_000i64;
        let entries = vec![
            // Compaction summary as User role must still be recognized as compaction.
            text_entry(
                "m-0",
                MessageRole::User,
                "Compaction summary: earlier discussion about cache.",
                base_ts,
            ),
            // Valid initial decision.
            text_entry(
                "m-1",
                MessageRole::Assistant,
                "We will use PostgreSQL for the job queue with prefix-based fixed-width IDs.",
                base_ts + 1_000,
            ),
            // Mentions "fixed" (via fixed-width/prefix) and "do not revert" — must NOT supersede/revert m-1.
            text_entry(
                "m-2",
                MessageRole::Assistant,
                "Note: keep fixed-width prefix keys and do not revert the PostgreSQL job queue.",
                base_ts + 2_000,
            ),
            // Failed-only tool call WITH a revision marker — must NOT supersede m-1 or enter authoritative evidence.
            SessionMessageEntry {
                id: "m-3".into(),
                role: MessageRole::Assistant,
                parts: vec![
                    MessagePart::Text {
                        id: "t-3".into(),
                        text: "Actually, switch to RabbitMQ for the job queue instead.".into(),
                    },
                    tool_part(
                        "edit-fail",
                        ToolCall::EditFile {
                            path: "src/queue.rs".into(),
                            old_string: None,
                            new_string: None,
                        },
                        true,
                        Some(1),
                        Some("permission denied for job queue RabbitMQ edit"),
                    ),
                ],
                created_at: base_ts + 3_000,
                device_id: "dev-mac".into(),
                status: Some(MessageStatus::Complete),
                continuation_of: None,
                duration_ms: None,
                reactions: Vec::new(),
            },
        ];

        assert!(is_compaction_summary(
            MessageRole::User,
            "compaction summary: earlier discussion"
        ));
        assert!(!detect_supersession_marker("fixed-width prefix layout").0);
        assert!(!detect_reversion_marker("please do not revert this change"));
        assert!(!detect_reversion_marker("don't revert or never revert"));
        assert!(detect_reversion_marker("we reverted the change"));

        let extracted =
            extract_structured_evidence(&entries, "What backend is used for the job queue?");
        assert!(
            extracted
                .authoritative_evidence
                .iter()
                .all(|e| e.message_index != 3),
            "failed-only message must never be authoritative: {:?}",
            extracted.authoritative_evidence
        );
        assert!(
            extracted
                .superseded_or_reverted
                .iter()
                .all(|s| s.message_index != 1),
            "m-1 must not be superseded by negated revert, 'fixed-width', or failed-only msg: {:?}",
            extracted.superseded_or_reverted
        );
        assert_eq!(extracted.failed_attempts.len(), 1);
        assert_eq!(extracted.failed_attempts[0].message_index, 3);
    }

    #[test]
    fn superseded_or_reverted_is_capped_at_twenty() {
        let base_ts = 1_766_570_400_000i64;
        let mut entries = Vec::new();
        for i in 0..30 {
            entries.push(text_entry(
                &format!("m-{i}"),
                MessageRole::Assistant,
                &format!("Iteration {i}: actually switch cache backend config version {i}"),
                base_ts + i * 1_000,
            ));
        }
        let extracted = extract_structured_evidence(&entries, "cache backend config");
        assert!(extracted.superseded_or_reverted.len() <= 20);
    }

    #[test]
    fn negated_reversion_and_supersession_across_prefix_window() {
        for negated in [
            "this was not reverted",
            "do not plan to revert this",
            "we didn't revert the patch",
            "did not revert anything",
            "haven't reverted yet",
            "won't be reverted",
            "cannot be reverted",
            "can't revert now",
            "no need to revert this change",
            "don't plan to revert",
            "never was reverted",
        ] {
            assert!(
                !detect_reversion_marker(negated),
                "should not flag negated reversion: `{negated}`"
            );
        }
        assert!(detect_reversion_marker("we reverted the patch"));
        assert!(detect_reversion_marker("not ready; reverted the patch"));

        for negated in [
            "we did not switch to redis",
            "didn't actually switch to redis",
            "no need to changed to redis",
            "cannot be replaced with redis",
            "haven't moved to redis",
        ] {
            assert!(
                !detect_supersession_marker(negated).0,
                "should not flag negated supersession: `{negated}`"
            );
        }
        assert!(detect_supersession_marker("do not use memcached").0);
        assert!(detect_supersession_marker("actually, switch to redis").0);
    }

    #[test]
    fn cat_test_txt_does_not_clear_failed_edit() {
        assert!(!is_verification_tool(&ToolCall::Exec {
            command: "cat test.txt".into()
        }));
        assert!(!is_verification_tool(&ToolCall::Exec {
            command: "echo \"foo && cargo test\"".into()
        }));
        assert!(is_verification_tool(&ToolCall::Exec {
            command: "RUST_BACKTRACE=1 cargo test -p pacific-engine".into()
        }));
        assert!(is_verification_tool(&ToolCall::Exec {
            command: "cd web && npm test".into()
        }));
        assert!(is_verification_tool(&ToolCall::Exec {
            command: "pytest tests/".into()
        }));
        assert!(is_verification_tool(&ToolCall::Exec {
            command: "go test ./...".into()
        }));
        assert!(is_verification_tool(&ToolCall::Exec {
            command: "make test".into()
        }));

        let base_ts = 1_766_570_400_000i64;
        let entries = vec![
            text_entry(
                "m-0",
                MessageRole::Assistant,
                "Initial decision: use SQLite for the session cache.",
                base_ts,
            ),
            SessionMessageEntry {
                id: "m-1".into(),
                role: MessageRole::Assistant,
                parts: vec![
                    MessagePart::Text {
                        id: "t-1".into(),
                        text: "Actually, switch session cache to Redis.".into(),
                    },
                    tool_part(
                        "edit-fail",
                        ToolCall::EditFile {
                            path: "src/cache.rs".into(),
                            old_string: None,
                            new_string: None,
                        },
                        true,
                        Some(1),
                        Some("write failed"),
                    ),
                    tool_part(
                        "cat-ok",
                        ToolCall::Exec {
                            command: "cat test.txt".into(),
                        },
                        false,
                        Some(0),
                        Some("file contents"),
                    ),
                ],
                created_at: base_ts + 1_000,
                device_id: "dev-mac".into(),
                status: Some(MessageStatus::Complete),
                continuation_of: None,
                duration_ms: None,
                reactions: Vec::new(),
            },
            SessionMessageEntry {
                id: "m-2".into(),
                role: MessageRole::Assistant,
                parts: vec![
                    MessagePart::Text {
                        id: "t-2".into(),
                        text: "Actually, switch session cache to Valkey.".into(),
                    },
                    tool_part(
                        "edit-fail-2",
                        ToolCall::EditFile {
                            path: "src/cache.rs".into(),
                            old_string: None,
                            new_string: None,
                        },
                        true,
                        Some(1),
                        Some("write failed"),
                    ),
                    tool_part(
                        "cargo-test-ok",
                        ToolCall::Exec {
                            command: "cargo test".into(),
                        },
                        false,
                        Some(0),
                        Some("ok"),
                    ),
                ],
                created_at: base_ts + 2_000,
                device_id: "dev-mac".into(),
                status: Some(MessageStatus::Complete),
                continuation_of: None,
                duration_ms: None,
                reactions: Vec::new(),
            },
        ];

        let extracted =
            extract_structured_evidence(&entries, "What session cache backend is used?");
        assert_eq!(extracted.authoritative_evidence.len(), 1);
        assert_eq!(extracted.authoritative_evidence[0].message_index, 0);
        assert!(extracted.superseded_or_reverted.is_empty());
        assert_eq!(extracted.failed_attempts.len(), 2);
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
}

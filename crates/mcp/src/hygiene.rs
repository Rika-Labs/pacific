//! Tool-calling hygiene and context-protection primitives for Pacific's MCP surface.
//!
//! Provides:
//! - Compact 1-line TypeScript-style signature formatting ([`format_compact_signature`])
//! - BM25 + trigram fuzzy tool search ([`rank_tools`])
//! - Self-correcting JSON Schema argument validation ([`validate_args_with_hints`])
//! - UTF-8-safe atomic disk-spill output truncation ([`spill_large_output`])
//! - Automatic image downscaling for context-window limits ([`prepare_image_for_context`])
//! - Per-session identical-call doom-loop detection ([`ToolDoomLoopGuard`])

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Cursor;
use std::path::{Path, PathBuf};

use image::imageops::FilterType;
use image::{DynamicImage, ImageFormat, ImageReader};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

/// Default maximum bytes kept inline before spilling tool output to disk.
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 16 * 1024;

/// Default maximum lines kept inline before spilling tool output to disk.
pub const DEFAULT_MAX_OUTPUT_LINES: usize = 400;

/// Default maximum image width/height (in pixels) before downscaling.
pub const DEFAULT_MAX_IMAGE_SIDE: u32 = 2048;

/// Default maximum encoded image byte size before re-encoding / downscaling.
pub const DEFAULT_MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024;

/// Hard maximum width or height accepted before decoding (decompression-bomb guard).
pub const MAX_DECODE_SIDE: u32 = 16_384;

/// Hard maximum pixel count (`width * height`) accepted before decoding.
pub const MAX_DECODE_PIXELS: u64 = 64_000_000;

/// Hard maximum decoder memory allocation (256 MiB) passed to `image::Limits`.
pub const MAX_DECODE_ALLOC_BYTES: u64 = 256 * 1024 * 1024;

/// Default consecutive identical calls before triggering a doom-loop nudge.
pub const DEFAULT_DOOM_LOOP_THRESHOLD: usize = 3;

const MAX_INLINE_ENUM_VALUES: usize = 6;
const MAX_INLINE_PARAMS: usize = 4;
const MAX_GROUPED_OPT_PARAMS: usize = 6;

// ---------------------------------------------------------------------------
// 1. Compact 1-Line TypeScript-Style Signature Formatter
// ---------------------------------------------------------------------------

/// Formats a [`crate::ToolDef`] into a compact 1-line TypeScript-style signature.
pub fn format_tool_def_signature(tool: &crate::ToolDef) -> String {
    format_compact_signature(tool.name, &tool.input_schema)
}

/// Formats a JSON Schema `input_schema` into a crisp 1-line TypeScript-style signature:
///
/// Example:
/// `create_thread(prompt?: string, {kind?: "subagent"|"side"|"chat", draft?: boolean, ...})`
pub fn format_compact_signature(name: &str, schema: &Value) -> String {
    let Some(props) = schema.get("properties").and_then(Value::as_object) else {
        return format!("{name}()");
    };
    if props.is_empty() {
        return format!("{name}()");
    }

    let required: HashSet<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();

    let mut req_params = Vec::new();
    let mut opt_params = Vec::new();
    for (key, prop_schema) in props {
        let ty = format_schema_type(prop_schema, 0);
        if required.contains(key.as_str()) {
            req_params.push(format!("{key}: {ty}"));
        } else {
            opt_params.push(format!("{key}?: {ty}"));
        }
    }

    let total = req_params.len() + opt_params.len();
    let mut parts = req_params;

    if !opt_params.is_empty() {
        if total <= MAX_INLINE_PARAMS {
            parts.extend(opt_params);
        } else if !parts.is_empty() {
            let shown_len = opt_params.len().min(MAX_GROUPED_OPT_PARAMS);
            let mut group = opt_params[..shown_len].join(", ");
            if opt_params.len() > shown_len {
                group.push_str(", ...");
            }
            parts.push(format!("{{{group}}}"));
        } else {
            // All optional and > MAX_INLINE_PARAMS: lead with first param, group the rest.
            parts.push(opt_params[0].clone());
            let rest = &opt_params[1..];
            let shown_len = rest.len().min(MAX_GROUPED_OPT_PARAMS);
            let mut group = rest[..shown_len].join(", ");
            if rest.len() > shown_len {
                group.push_str(", ...");
            }
            parts.push(format!("{{{group}}}"));
        }
    }

    sanitize_single_line(&format!("{name}({})", parts.join(", ")))
}

fn format_schema_type(schema: &Value, depth: usize) -> String {
    if let Some(const_val) = schema.get("const") {
        return format_compact_literal(const_val);
    }

    if let Some(enum_vals) = schema.get("enum").and_then(Value::as_array)
        && !enum_vals.is_empty()
    {
        let mut rendered: Vec<String> = enum_vals
            .iter()
            .take(MAX_INLINE_ENUM_VALUES)
            .map(format_compact_literal)
            .collect();
        if enum_vals.len() > MAX_INLINE_ENUM_VALUES {
            rendered.push("...".to_owned());
        }
        return rendered.join("|");
    }

    for union_key in ["oneOf", "anyOf"] {
        if let Some(variants) = schema.get(union_key).and_then(Value::as_array)
            && !variants.is_empty()
        {
            let mut seen = HashSet::new();
            let mut parts = Vec::new();
            for variant in variants {
                let s = format_schema_type(variant, depth + 1);
                if seen.insert(s.clone()) {
                    parts.push(s);
                }
            }
            return parts.join("|");
        }
    }

    if let Some(type_val) = schema.get("type") {
        if let Some(arr) = type_val.as_array() {
            let parts: Vec<String> = arr
                .iter()
                .filter_map(Value::as_str)
                .map(|t| format_primitive_or_compound(t, schema, depth))
                .collect();
            if !parts.is_empty() {
                return parts.join("|");
            }
        }
        if let Some(t) = type_val.as_str() {
            return format_primitive_or_compound(t, schema, depth);
        }
    }

    if schema.get("properties").is_some() {
        return format_object_type(schema, depth);
    }

    "any".to_owned()
}

fn format_primitive_or_compound(ty: &str, schema: &Value, depth: usize) -> String {
    match ty {
        "array" => match schema.get("items") {
            Some(items) => {
                let inner = format_schema_type(items, depth + 1);
                if inner.contains('|') {
                    format!("({inner})[]")
                } else {
                    format!("{inner}[]")
                }
            }
            None => "any[]".to_owned(),
        },
        "object" => format_object_type(schema, depth),
        other => other.to_owned(),
    }
}

fn format_object_type(schema: &Value, depth: usize) -> String {
    if depth >= 2 {
        return "object".to_owned();
    }
    let Some(props) = schema.get("properties").and_then(Value::as_object) else {
        return "object".to_owned();
    };
    if props.is_empty() {
        return "object".to_owned();
    }
    let required: HashSet<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let max_fields = 4;
    let mut fields: Vec<String> = props
        .iter()
        .take(max_fields)
        .map(|(k, v)| {
            let opt = if required.contains(k.as_str()) { "" } else { "?" };
            format!("{k}{opt}: {}", format_schema_type(v, depth + 1))
        })
        .collect();
    if props.len() > max_fields {
        fields.push("...".to_owned());
    }
    format!("{{{}}}", fields.join(", "))
}

fn format_compact_literal(val: &Value) -> String {
    serde_json::to_string(val).unwrap_or_else(|_| "unknown".to_owned())
}

fn sanitize_single_line(s: &str) -> String {
    s.replace(['\r', '\n'], " ")
}

// ---------------------------------------------------------------------------
// 2. BM25 + Trigram Fuzzy Tool Search
// ---------------------------------------------------------------------------

/// Tool descriptor accepted by [`rank_tools`].
#[derive(Debug, Clone)]
pub struct SearchableTool {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

impl SearchableTool {
    pub fn new(name: impl Into<String>, description: impl Into<String>, input_schema: Value) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            input_schema,
        }
    }

    pub fn from_tool_def(def: &crate::ToolDef) -> Self {
        Self {
            name: def.name.to_owned(),
            description: def.description.to_owned(),
            input_schema: def.input_schema.clone(),
        }
    }
}

/// Primary signal that caused a tool to match a search query.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ToolMatchKind {
    Exact,
    Prefix,
    Bm25,
    Trigram,
}

/// Ranked tool search hit returned by [`rank_tools`].
#[derive(Debug, Clone, PartialEq)]
pub struct RankedTool {
    pub index: usize,
    pub name: String,
    pub score: f64,
    pub match_kind: ToolMatchKind,
}

/// Ranks tools against `query` using:
/// `exact name match > prefix match > BM25 token overlap (name + description + param names) > trigram Jaccard similarity`.
pub fn rank_tools(query: &str, items: &[SearchableTool]) -> Vec<RankedTool> {
    let norm_query = query.trim().to_ascii_lowercase();
    if items.is_empty() {
        return Vec::new();
    }
    if norm_query.is_empty() {
        return items
            .iter()
            .enumerate()
            .map(|(index, item)| RankedTool {
                index,
                name: item.name.clone(),
                score: 0.0,
                match_kind: ToolMatchKind::Bm25,
            })
            .collect();
    }

    let query_tokens = tokenize(&norm_query);
    let query_compact = norm_query.replace(['_', '-', ' ', '.'], "");

    // Build weighted token lists per document for BM25.
    let mut doc_term_freqs: Vec<HashMap<String, usize>> = Vec::with_capacity(items.len());
    let mut doc_lengths: Vec<usize> = Vec::with_capacity(items.len());
    let mut doc_freq: HashMap<String, usize> = HashMap::new();

    for item in items {
        let mut tf: HashMap<String, usize> = HashMap::new();
        let mut len = 0usize;

        let name_tokens = tokenize(&item.name);
        for t in &name_tokens {
            *tf.entry(t.clone()).or_insert(0) += 3;
            len += 3;
        }
        let mut param_tokens = Vec::new();
        collect_param_names(&item.input_schema, 0, &mut param_tokens);
        for param in &param_tokens {
            for t in tokenize(param) {
                *tf.entry(t).or_insert(0) += 2;
                len += 2;
            }
        }
        for t in tokenize(&item.description) {
            *tf.entry(t).or_insert(0) += 1;
            len += 1;
        }
        for term in tf.keys() {
            *doc_freq.entry(term.clone()).or_insert(0) += 1;
        }
        doc_term_freqs.push(tf);
        doc_lengths.push(len);
    }

    let n_docs = items.len() as f64;
    let avg_dl = (doc_lengths.iter().sum::<usize>() as f64 / n_docs).max(1.0);
    let k1 = 1.2_f64;
    let b = 0.75_f64;

    let query_trigrams = trigrams(&norm_query);
    let mut hits = Vec::new();

    for (index, item) in items.iter().enumerate() {
        let norm_name = item.name.to_ascii_lowercase();
        let name_compact = norm_name.replace(['_', '-', ' ', '.'], "");

        let is_exact = norm_name == norm_query || name_compact == query_compact;
        let is_prefix = norm_name.starts_with(&norm_query)
            || (!query_compact.is_empty() && name_compact.starts_with(&query_compact));
        let is_substring = norm_name.contains(&norm_query);

        // BM25 over weighted name + params + description tokens.
        let mut bm25 = 0.0_f64;
        let tf_map = &doc_term_freqs[index];
        let dl = doc_lengths[index] as f64;
        for qt in &query_tokens {
            if let Some(&f) = tf_map.get(qt) {
                let df = *doc_freq.get(qt).unwrap_or(&0) as f64;
                let idf = ((n_docs - df + 0.5) / (df + 0.5) + 1.0).ln();
                let f = f as f64;
                bm25 += idf * (f * (k1 + 1.0)) / (f + k1 * (1.0 - b + b * dl / avg_dl));
            }
        }

        // Trigram Jaccard similarity against tool name (handles typos like `fnd_threds` → `find_threads`).
        let name_trigrams = trigrams(&norm_name);
        let mut tri_sim = jaccard(&query_trigrams, &name_trigrams);
        if !query_compact.is_empty() {
            let compact_sim = jaccard(&trigrams(&query_compact), &trigrams(&name_compact));
            if compact_sim > tri_sim {
                tri_sim = compact_sim;
            }
        }
        // Also compare individual query tokens against individual name tokens for multi-word queries.
        if query_tokens.len() == 1 {
            let qt_tri = trigrams(&query_tokens[0]);
            for nt in tokenize(&norm_name) {
                let s = jaccard(&qt_tri, &trigrams(&nt));
                if s > tri_sim {
                    tri_sim = s;
                }
            }
        }

        let match_kind = if is_exact {
            Some(ToolMatchKind::Exact)
        } else if is_prefix {
            Some(ToolMatchKind::Prefix)
        } else if bm25 > 0.0 || is_substring {
            Some(ToolMatchKind::Bm25)
        } else if tri_sim >= 0.15 {
            Some(ToolMatchKind::Trigram)
        } else {
            None
        };

        if let Some(kind) = match_kind {
            let mut score = bm25 * 20.0 + tri_sim * 100.0;
            if is_exact {
                score += 1000.0;
            } else if is_prefix {
                score += 500.0;
            } else if is_substring {
                score += 150.0;
            }
            hits.push(RankedTool {
                index,
                name: item.name.clone(),
                score,
                match_kind: kind,
            });
        }
    }

    hits.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.name.len().cmp(&b.name.len()))
            .then_with(|| a.index.cmp(&b.index))
    });
    hits
}

fn collect_param_names(schema: &Value, depth: usize, out: &mut Vec<String>) {
    if depth > 2 {
        return;
    }
    if let Some(props) = schema.get("properties").and_then(Value::as_object) {
        for (key, val) in props {
            out.push(key.clone());
            collect_param_names(val, depth + 1, out);
        }
    }
}

fn tokenize(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut prev_lower = false;

    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            if ch.is_ascii_uppercase() && prev_lower && !cur.is_empty() {
                tokens.push(cur.to_ascii_lowercase());
                cur.clear();
            }
            prev_lower = ch.is_ascii_lowercase() || ch.is_ascii_digit();
            cur.push(ch);
        } else {
            if !cur.is_empty() {
                tokens.push(cur.to_ascii_lowercase());
                cur.clear();
            }
            prev_lower = false;
        }
    }
    if !cur.is_empty() {
        tokens.push(cur.to_ascii_lowercase());
    }
    tokens
}

fn trigrams(s: &str) -> HashSet<String> {
    let chars: Vec<char> = s.chars().collect();
    if chars.is_empty() {
        return HashSet::new();
    }
    if chars.len() < 3 {
        let mut set = HashSet::new();
        set.insert(s.to_owned());
        return set;
    }
    chars
        .windows(3)
        .map(|w| w.iter().collect::<String>())
        .collect()
}

fn jaccard(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(b).count() as f64;
    let union = a.union(b).count() as f64;
    if union == 0.0 { 0.0 } else { inter / union }
}

fn levenshtein(a: &str, b: &str) -> usize {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    if a_chars.is_empty() {
        return b_chars.len();
    }
    if b_chars.is_empty() {
        return a_chars.len();
    }
    let mut prev: Vec<usize> = (0..=b_chars.len()).collect();
    let mut cur = vec![0usize; b_chars.len() + 1];
    for (i, &ac) in a_chars.iter().enumerate() {
        cur[0] = i + 1;
        for (j, &bc) in b_chars.iter().enumerate() {
            let cost = usize::from(ac != bc);
            cur[j + 1] = (prev[j + 1] + 1).min(cur[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b_chars.len()]
}

fn closest_match<'a>(needle: &str, candidates: &[&'a str]) -> Option<&'a str> {
    let needle_low = needle.to_ascii_lowercase();
    let needle_tri = trigrams(&needle_low);
    let mut best: Option<(&str, f64)> = None;

    for &cand in candidates {
        let cand_low = cand.to_ascii_lowercase();
        let dist = levenshtein(&needle_low, &cand_low);
        let max_len = needle_low.chars().count().max(cand_low.chars().count()).max(1);
        let lev_sim = 1.0 - (dist as f64 / max_len as f64);
        let tri_sim = jaccard(&needle_tri, &trigrams(&cand_low));
        let score = lev_sim * 0.6 + tri_sim * 0.4;
        if score >= 0.35 && best.is_none_or(|(_, s)| score > s) {
            best = Some((cand, score));
        }
    }
    best.map(|(cand, _)| cand)
}

// ---------------------------------------------------------------------------
// 3. Self-Correcting JSON Schema Validator
// ---------------------------------------------------------------------------

/// A single actionable validation issue produced by [`validate_args_with_hints`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SchemaFieldIssue {
    pub field: String,
    pub kind: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<String>,
}

/// Self-correcting validation error report containing exact field diffs and a minimal valid example.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SchemaValidationReport {
    pub tool_name: String,
    pub issues: Vec<SchemaFieldIssue>,
    pub minimal_example: Value,
    pub formatted: String,
}

impl std::fmt::Display for SchemaValidationReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.formatted)
    }
}

impl std::error::Error for SchemaValidationReport {}

/// Validates `args` against JSON Schema `schema` for `tool_name`.
///
/// Checks required fields, unknown fields (with typo suggestions), type mismatches,
/// `enum`/`const` violations, and `minimum`/`maximum` bounds, returning a concise
/// self-correcting error report with a minimal valid JSON example.
pub fn validate_args_with_hints(
    tool_name: &str,
    schema: &Value,
    args: &Value,
) -> Result<(), SchemaValidationReport> {
    let mut issues = Vec::new();
    validate_value("$", schema, args, &mut issues);
    if issues.is_empty() {
        return Ok(());
    }

    // A real call teaches more than the least that validates, which for many tools is `{}`.
    let written = schema.get("examples").and_then(|e| e.get(0)).cloned();
    let label = if written.is_some() { "Example" } else { "Minimal valid example" };
    let minimal_example = written.unwrap_or_else(|| build_minimal_example(schema));
    let example_json =
        serde_json::to_string(&minimal_example).unwrap_or_else(|_| "{}".to_owned());

    let mut formatted = format!("Invalid arguments for tool '{tool_name}':\n");
    for issue in &issues {
        formatted.push_str(&format!("- [{}] {}: {}", issue.kind, issue.field, issue.message));
        if let Some(suggestion) = &issue.suggestion {
            formatted.push_str(&format!(" ({suggestion})"));
        }
        formatted.push('\n');
    }
    formatted.push_str(&format!("{label}: {example_json}"));

    Err(SchemaValidationReport {
        tool_name: tool_name.to_owned(),
        issues,
        minimal_example,
        formatted,
    })
}

fn validate_value(path: &str, schema: &Value, val: &Value, issues: &mut Vec<SchemaFieldIssue>) {
    validate_value_inner(path, schema, val, issues, false);
}

fn validate_value_inner(
    path: &str,
    schema: &Value,
    val: &Value,
    issues: &mut Vec<SchemaFieldIssue>,
    allow_unknown: bool,
) {
    // Respect OpenAPI / JSON Schema `nullable: true`.
    if val.is_null() && schema.get("nullable").and_then(Value::as_bool) == Some(true) {
        return;
    }

    // Check `allOf` (combinator branches allow sibling keys unless explicitly closed).
    if let Some(all_of) = schema.get("allOf").and_then(Value::as_array) {
        for sub in all_of {
            validate_value_inner(path, sub, val, issues, true);
        }
    }

    // Check `anyOf`.
    if let Some(any_of) = schema.get("anyOf").and_then(Value::as_array)
        && !any_of.is_empty()
    {
        let matched = any_of.iter().any(|sub| {
            let mut sub_issues = Vec::new();
            validate_value_inner(path, sub, val, &mut sub_issues, true);
            sub_issues.is_empty()
        });
        if !matched {
            issues.push(SchemaFieldIssue {
                field: path.to_owned(),
                kind: "any_of_mismatch".to_owned(),
                message: format!(
                    "value {} does not match any allowed schema variant",
                    json_type_name(val)
                ),
                suggestion: Some(format!("expected {}", format_schema_type(schema, 0))),
            });
            return;
        }
    }

    // Check `oneOf`.
    if let Some(one_of) = schema.get("oneOf").and_then(Value::as_array)
        && !one_of.is_empty()
    {
        let match_count = one_of
            .iter()
            .filter(|sub| {
                let mut sub_issues = Vec::new();
                validate_value_inner(path, sub, val, &mut sub_issues, true);
                sub_issues.is_empty()
            })
            .count();
        if match_count != 1 {
            let message = if match_count == 0 {
                format!(
                    "value {} does not match any allowed oneOf schema variant",
                    json_type_name(val)
                )
            } else {
                format!(
                    "value {} matched {match_count} oneOf schema variants (expected exactly 1)",
                    json_type_name(val)
                )
            };
            issues.push(SchemaFieldIssue {
                field: path.to_owned(),
                kind: "one_of_mismatch".to_owned(),
                message,
                suggestion: Some(format!("expected {}", format_schema_type(schema, 0))),
            });
            return;
        }
    }

    // Check `const` first.
    if let Some(expected_const) = schema.get("const")
        && val != expected_const
    {
        issues.push(SchemaFieldIssue {
            field: path.to_owned(),
            kind: "const_mismatch".to_owned(),
            message: format!("expected constant value {}", format_compact_literal(expected_const)),
            suggestion: Some(format!("use {}", format_compact_literal(expected_const))),
        });
        return;
    }

    // Check `enum`.
    if let Some(enum_vals) = schema.get("enum").and_then(Value::as_array)
        && !enum_vals.is_empty()
        && !enum_vals.contains(val)
    {
        let allowed: Vec<String> = enum_vals.iter().map(format_compact_literal).collect();
        let allowed_strs: Vec<&str> = enum_vals.iter().filter_map(Value::as_str).collect();
        let hint = val
            .as_str()
            .and_then(|s| closest_match(s, &allowed_strs))
            .map(|m| format!("did you mean \"{m}\"? allowed: {}", allowed.join(", ")))
            .or_else(|| Some(format!("allowed: {}", allowed.join(", "))));
        issues.push(SchemaFieldIssue {
            field: path.to_owned(),
            kind: "enum_mismatch".to_owned(),
            message: format!(
                "invalid value {}; expected one of [{}]",
                format_compact_literal(val),
                allowed.join(", ")
            ),
            suggestion: hint,
        });
        return;
    }

    // Check `type`.
    if let Some(type_val) = schema.get("type") {
        let allowed_types: Vec<&str> = match type_val {
            Value::String(s) => vec![s.as_str()],
            Value::Array(arr) => arr.iter().filter_map(Value::as_str).collect(),
            _ => Vec::new(),
        };
        if !allowed_types.is_empty() && !allowed_types.iter().any(|t| value_matches_type(val, t)) {
            issues.push(SchemaFieldIssue {
                field: path.to_owned(),
                kind: "type_mismatch".to_owned(),
                message: format!(
                    "expected {}, got {}",
                    allowed_types.join("|"),
                    json_type_name(val)
                ),
                suggestion: Some(format!(
                    "provide a {} value",
                    allowed_types.join(" or ")
                )),
            });
            return;
        }
    }

    // Numeric bounds.
    if let Some(n) = val.as_f64() {
        if let Some(min) = schema.get("minimum").and_then(Value::as_f64)
            && n < min
        {
            issues.push(SchemaFieldIssue {
                field: path.to_owned(),
                kind: "below_minimum".to_owned(),
                message: format!("value {n} is below minimum {min}"),
                suggestion: Some(format!("use a value >= {min}")),
            });
        }
        if let Some(max) = schema.get("maximum").and_then(Value::as_f64)
            && n > max
        {
            issues.push(SchemaFieldIssue {
                field: path.to_owned(),
                kind: "above_maximum".to_owned(),
                message: format!("value {n} exceeds maximum {max}"),
                suggestion: Some(format!("use a value <= {max}")),
            });
        }
    }

    // Object validation.
    if let Some(obj) = val.as_object() {
        let props = schema.get("properties").and_then(Value::as_object);
        let required: Vec<&str> = schema
            .get("required")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();

        for req in &required {
            if !obj.contains_key(*req) {
                let field_path = join_path(path, req);
                let hint = props
                    .and_then(|p| p.get(*req))
                    .map(|ps| format!("expected {}", format_schema_type(ps, 0)));
                issues.push(SchemaFieldIssue {
                    field: field_path,
                    kind: "missing_required".to_owned(),
                    message: format!("required field '{req}' is missing"),
                    suggestion: hint,
                });
            }
        }

        let additional = schema.get("additionalProperties");
        if let Some(props) = props {
            let known_keys: Vec<&str> = props.keys().map(String::as_str).collect();

            for (key, field_val) in obj {
                let field_path = join_path(path, key);
                if let Some(prop_schema) = props.get(key) {
                    // Allow explicit `null` for optional (non-required) fields unless `nullable: false`.
                    if field_val.is_null()
                        && !required.contains(&key.as_str())
                        && prop_schema.get("nullable").and_then(Value::as_bool) != Some(false)
                    {
                        continue;
                    }
                    validate_value(&field_path, prop_schema, field_val, issues);
                } else {
                    match additional {
                        Some(Value::Bool(true)) => {}
                        Some(Value::Object(_)) => {
                            if let Some(sub_schema) = additional {
                                validate_value_inner(&field_path, sub_schema, field_val, issues, false);
                            }
                        }
                        Some(Value::Bool(false)) => {
                            let suggestion = closest_match(key, &known_keys)
                                .map(|m| format!("did you mean '{m}'?"))
                                .or_else(|| {
                                    (!known_keys.is_empty()).then(|| {
                                        format!("allowed fields: {}", known_keys.join(", "))
                                    })
                                });
                            issues.push(SchemaFieldIssue {
                                field: field_path,
                                kind: "unknown_field".to_owned(),
                                message: format!("unknown field '{key}'"),
                                suggestion,
                            });
                        }
                        None if allow_unknown => {}
                        None | Some(_) => {
                            let suggestion = closest_match(key, &known_keys)
                                .map(|m| format!("did you mean '{m}'?"))
                                .or_else(|| {
                                    (!known_keys.is_empty()).then(|| {
                                        format!("allowed fields: {}", known_keys.join(", "))
                                    })
                                });
                            issues.push(SchemaFieldIssue {
                                field: field_path,
                                kind: "unknown_field".to_owned(),
                                message: format!("unknown field '{key}'"),
                                suggestion,
                            });
                        }
                    }
                }
            }
        } else if let Some(sub_schema @ Value::Object(_)) = additional {
            for (key, field_val) in obj {
                let field_path = join_path(path, key);
                validate_value(&field_path, sub_schema, field_val, issues);
            }
        }
    } else if schema.get("properties").is_some() && !val.is_object() && schema.get("type").is_none() {
        issues.push(SchemaFieldIssue {
            field: path.to_owned(),
            kind: "type_mismatch".to_owned(),
            message: format!("expected object, got {}", json_type_name(val)),
            suggestion: Some("provide a JSON object".to_owned()),
        });
    }

    // Array items validation.
    if let (Some(arr), Some(item_schema)) = (val.as_array(), schema.get("items")) {
        for (idx, elem) in arr.iter().enumerate() {
            let elem_path = format!("{path}[{idx}]");
            validate_value(&elem_path, item_schema, elem, issues);
        }
    }
}

fn join_path(base: &str, key: &str) -> String {
    if base == "$" {
        key.to_owned()
    } else {
        format!("{base}.{key}")
    }
}

fn value_matches_type(val: &Value, expected: &str) -> bool {
    match expected {
        "string" => val.is_string(),
        "integer" => val.is_i64() || val.is_u64(),
        "number" => val.is_number(),
        "boolean" => val.is_boolean(),
        "array" => val.is_array(),
        "object" => val.is_object(),
        "null" => val.is_null(),
        _ => true,
    }
}

fn json_type_name(val: &Value) -> &'static str {
    match val {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(n) if n.is_i64() || n.is_u64() => "integer",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn build_minimal_example(schema: &Value) -> Value {
    build_minimal_example_with_props(schema, None)
}

fn build_minimal_example_with_props(
    schema: &Value,
    parent_props: Option<&Map<String, Value>>,
) -> Value {
    if let Some(c) = schema.get("const") {
        return c.clone();
    }
    if let Some(d) = schema.get("default") {
        return d.clone();
    }
    if let Some(enum_vals) = schema.get("enum").and_then(Value::as_array)
        && let Some(first) = enum_vals.first()
    {
        return first.clone();
    }

    let own_props = schema.get("properties").and_then(Value::as_object);
    let effective_props = own_props.or(parent_props);
    let own_required = schema.get("required").and_then(Value::as_array);
    let has_own_required = own_required.is_some_and(|r| !r.is_empty());

    if has_own_required || own_props.is_some() {
        let mut obj = Map::new();
        if let Some(required) = own_required {
            for req in required.iter().filter_map(Value::as_str) {
                let prop_schema = own_props
                    .and_then(|p| p.get(req))
                    .or_else(|| parent_props.and_then(|p| p.get(req)))
                    .unwrap_or(&Value::Null);
                obj.insert(req.to_owned(), build_minimal_example(prop_schema));
            }
        }
        if obj.is_empty() {
            for combo_key in ["anyOf", "oneOf"] {
                if let Some(first) = schema
                    .get(combo_key)
                    .and_then(Value::as_array)
                    .and_then(|arr| arr.first())
                {
                    let branch = build_minimal_example_with_props(first, effective_props);
                    match branch {
                        Value::Object(map) if !map.is_empty() => return Value::Object(map),
                        Value::Object(_) | Value::Null => {}
                        other => return other,
                    }
                }
            }
        }
        return Value::Object(obj);
    }

    for combo_key in ["anyOf", "oneOf"] {
        if let Some(first) = schema
            .get(combo_key)
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
        {
            return build_minimal_example_with_props(first, effective_props);
        }
    }

    let ty = schema.get("type").and_then(|t| {
        t.as_str()
            .or_else(|| t.as_array().and_then(|a| a.first()).and_then(Value::as_str))
    });
    match ty {
        Some("string") => Value::String("...".to_owned()),
        Some("integer") => {
            if let Some(min) = schema.get("minimum").and_then(Value::as_i64) {
                Value::from(min)
            } else {
                Value::from(0)
            }
        }
        Some("number") => {
            if let Some(min) = schema.get("minimum").and_then(Value::as_f64) {
                Value::from(min)
            } else {
                Value::from(0.0)
            }
        }
        Some("boolean") => Value::Bool(false),
        Some("array") => Value::Array(Vec::new()),
        Some("object") => Value::Object(Map::new()),
        Some("null") => Value::Null,
        _ => Value::Object(Map::new()),
    }
}

// ---------------------------------------------------------------------------
// 4. Disk-Spill Output Truncator
// ---------------------------------------------------------------------------

/// Result of [`spill_large_output`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpillResult {
    pub text: String,
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spill_path: Option<PathBuf>,
    pub total_bytes: usize,
    pub total_lines: usize,
}

/// Truncates oversized tool output, atomically spilling the full payload to
/// `{blobs_dir}/{sha256_prefix16}.txt` when `payload` exceeds `max_bytes` or `max_lines`.
///
/// Always cuts on valid UTF-8 character boundaries.
pub fn spill_large_output(
    payload: &str,
    blobs_dir: &Path,
    max_bytes: usize,
    max_lines: usize,
) -> SpillResult {
    let total_bytes = payload.len();
    let total_lines = payload.lines().count();

    if total_bytes <= max_bytes && total_lines <= max_lines {
        return SpillResult {
            text: payload.to_owned(),
            truncated: false,
            spill_path: None,
            total_bytes,
            total_lines,
        };
    }

    let spill_path = write_spill_blob_atomic(payload, blobs_dir);
    let path_label = spill_path
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "<unavailable>".to_owned());

    // Split payload into head and tail slices within both byte and line budgets.
    let approx_marker_len = 160 + path_label.len();
    let content_budget = max_bytes.saturating_sub(approx_marker_len);

    let (head, tail) = if total_bytes > max_bytes || content_budget == 0 {
        let head_budget = (content_budget * 3) / 5;
        let tail_budget = content_budget.saturating_sub(head_budget);
        let head_end = floor_char_boundary_prefer_newline(payload, head_budget);
        let tail_start = ceil_char_boundary_prefer_newline(
            payload,
            payload.len().saturating_sub(tail_budget),
        )
        .max(head_end);
        (&payload[..head_end], &payload[tail_start..])
    } else {
        // Only line count exceeded: slice by lines while also enforcing max_bytes & UTF-8 bounds.
        let head_budget = (content_budget * 3) / 5;
        let tail_budget = content_budget.saturating_sub(head_budget);
        let head_lines = ((max_lines * 3) / 5).max(1);
        let tail_lines = (max_lines / 5).max(1);
        let line_ranges: Vec<(usize, usize)> = line_byte_ranges(payload);
        let line_head_end = line_ranges
            .get(head_lines.saturating_sub(1))
            .map(|&(_, end)| end)
            .unwrap_or(payload.len());
        let head_end = floor_char_boundary_prefer_newline(payload, line_head_end.min(head_budget));
        let tail_start_idx = line_ranges.len().saturating_sub(tail_lines);
        let line_tail_start = line_ranges
            .get(tail_start_idx)
            .map(|&(start, _)| start)
            .unwrap_or(payload.len());
        let tail_start = ceil_char_boundary_prefer_newline(
            payload,
            line_tail_start.max(payload.len().saturating_sub(tail_budget)),
        )
        .max(head_end);
        (&payload[..head_end], &payload[tail_start..])
    };

    let kept_bytes = head.len() + tail.len();
    let omitted_bytes = total_bytes.saturating_sub(kept_bytes);
    let kept_lines = head.lines().count() + tail.lines().count();
    let omitted_lines = total_lines.saturating_sub(kept_lines);

    let marker = format!(
        "\n... [truncated {omitted_bytes} bytes / {omitted_lines} lines; full output saved to {path_label} — filter with pacific_exec or read lines] ...\n"
    );

    let mut text = format!("{head}{marker}{tail}");
    if text.len() > max_bytes {
        if marker.len() <= max_bytes {
            let remaining = max_bytes - marker.len();
            let h_end = floor_char_boundary_prefer_newline(head, remaining);
            let t_budget = remaining.saturating_sub(h_end);
            let t_start =
                ceil_char_boundary_prefer_newline(tail, tail.len().saturating_sub(t_budget));
            text = format!("{}{marker}{}", &head[..h_end], &tail[t_start..]);
        }
        if text.len() > max_bytes {
            let mut end = max_bytes;
            while end > 0 && !marker.is_char_boundary(end) {
                end -= 1;
            }
            text = marker[..end].to_owned();
        }
    }

    SpillResult {
        text,
        truncated: true,
        spill_path,
        total_bytes,
        total_lines,
    }
}

fn write_spill_blob_atomic(payload: &str, blobs_dir: &Path) -> Option<PathBuf> {
    let digest = sha256_hex(payload.as_bytes());
    let prefix16 = &digest[..16];
    let final_path = blobs_dir.join(format!("{prefix16}.txt"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(blobs_dir)
            .ok()?;
        std::fs::set_permissions(blobs_dir, std::fs::Permissions::from_mode(0o700)).ok()?;
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(blobs_dir).ok()?;
    }
    if final_path.exists() {
        return Some(final_path);
    }

    let tmp_path = blobs_dir.join(format!(".{prefix16}.{}.tmp", uuid::Uuid::new_v4()));
    let write_res = (|| -> std::io::Result<()> {
        use std::io::Write;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp_path)?;
        file.write_all(payload.as_bytes())?;
        file.sync_all()?;
        Ok(())
    })();
    if write_res.is_err() {
        let _ = std::fs::remove_file(&tmp_path);
        return None;
    }
    if std::fs::rename(&tmp_path, &final_path).is_err() {
        let _ = std::fs::remove_file(&tmp_path);
        // Handle benign race where another writer created the identical content-addressed file.
        if final_path.exists() {
            return Some(final_path);
        }
        return None;
    }
    Some(final_path)
}

fn floor_char_boundary_prefer_newline(s: &str, max_idx: usize) -> usize {
    let mut end = max_idx.min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    if let Some(nl) = s[..end].rfind('\n')
        && nl >= end / 2
    {
        return nl + 1;
    }
    end
}

fn ceil_char_boundary_prefer_newline(s: &str, min_idx: usize) -> usize {
    let mut start = min_idx.min(s.len());
    while start < s.len() && !s.is_char_boundary(start) {
        start += 1;
    }
    if let Some(nl_rel) = s[start..].find('\n')
        && nl_rel <= (s.len() - start) / 2
    {
        return start + nl_rel + 1;
    }
    start
}

fn line_byte_ranges(s: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut offset = 0usize;
    for chunk in s.split_inclusive('\n') {
        let end = offset + chunk.len();
        ranges.push((offset, end));
        offset = end;
    }
    if offset < s.len() {
        ranges.push((offset, s.len()));
    }
    ranges
}

// ---------------------------------------------------------------------------
// 5. Image Auto-Downscaler
// ---------------------------------------------------------------------------

/// Result of [`prepare_image_for_context`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedImage {
    pub bytes: Vec<u8>,
    pub mime_type: String,
    pub width: u32,
    pub height: u32,
    pub original_width: u32,
    pub original_height: u32,
    pub original_bytes: usize,
    pub resized: bool,
}

fn image_decode_limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_DECODE_SIDE);
    limits.max_image_height = Some(MAX_DECODE_SIDE);
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
    limits
}

/// Inspects an encoded image (PNG/JPEG/WebP/GIF) and downscales / re-encodes it if
/// its dimensions exceed `max_side` or its encoded byte size exceeds `max_bytes`.
pub fn prepare_image_for_context(
    bytes: &[u8],
    max_side: u32,
    max_bytes: usize,
) -> anyhow::Result<PreparedImage> {
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| anyhow::anyhow!("failed to inspect image format: {e}"))?;
    reader.limits(image_decode_limits());
    let format = reader.format().unwrap_or(ImageFormat::Png);
    let (orig_w, orig_h) = reader
        .into_dimensions()
        .map_err(|e| anyhow::anyhow!("failed to read image dimensions: {e}"))?;

    if orig_w == 0 || orig_h == 0 {
        anyhow::bail!("image has invalid zero dimensions ({orig_w}x{orig_h})");
    }
    if orig_w > MAX_DECODE_SIDE || orig_h > MAX_DECODE_SIDE {
        anyhow::bail!(
            "image dimensions ({orig_w}x{orig_h}) exceed maximum allowed side ({MAX_DECODE_SIDE}px)"
        );
    }
    let pixels = (orig_w as u64).saturating_mul(orig_h as u64);
    if pixels > MAX_DECODE_PIXELS {
        anyhow::bail!(
            "image pixel count ({orig_w}x{orig_h} = {pixels}) exceeds maximum allowed ({MAX_DECODE_PIXELS})"
        );
    }

    if orig_w <= max_side && orig_h <= max_side && bytes.len() <= max_bytes {
        return Ok(PreparedImage {
            bytes: bytes.to_vec(),
            mime_type: mime_for_format(format).to_owned(),
            width: orig_w,
            height: orig_h,
            original_width: orig_w,
            original_height: orig_h,
            original_bytes: bytes.len(),
            resized: false,
        });
    }

    let mut decode_reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| anyhow::anyhow!("failed to inspect image format: {e}"))?;
    decode_reader.limits(image_decode_limits());
    let img = decode_reader
        .decode()
        .map_err(|e| anyhow::anyhow!("failed to decode image: {e}"))?;

    let filter = if orig_w.max(orig_h) > 4096 {
        FilterType::Triangle
    } else {
        FilterType::Lanczos3
    };

    let (target_w, target_h) = fit_within_max_side(orig_w, orig_h, max_side.max(1));
    let mut working = if target_w != orig_w || target_h != orig_h {
        img.resize_exact(target_w, target_h, filter)
    } else {
        img
    };

    // First attempt: re-encode in original format when supported (PNG/JPEG); GIF/WebP fall back to PNG.
    let preferred_format = match format {
        ImageFormat::Jpeg => ImageFormat::Jpeg,
        ImageFormat::Png | ImageFormat::Gif | ImageFormat::WebP | _ => ImageFormat::Png,
    };
    let mut encoded = encode_image(&working, preferred_format, 85)?;
    let mut out_mime = mime_for_format(preferred_format);

    // If still too large, try JPEG at progressively lower qualities.
    if encoded.len() > max_bytes {
        for quality in [85u8, 70, 55, 40] {
            let candidate = encode_image(&working, ImageFormat::Jpeg, quality)?;
            encoded = candidate;
            out_mime = "image/jpeg";
            if encoded.len() <= max_bytes {
                break;
            }
        }
    }

    // If STILL too large, iteratively shrink dimensions.
    while encoded.len() > max_bytes && working.width().max(working.height()) > 64 {
        let next_w = ((working.width() as f64) * 0.75).round().max(1.0) as u32;
        let next_h = ((working.height() as f64) * 0.75).round().max(1.0) as u32;
        working = working.resize_exact(next_w, next_h, FilterType::Triangle);
        encoded = encode_image(&working, ImageFormat::Jpeg, 70)?;
        out_mime = "image/jpeg";
    }

    let final_w = working.width();
    let final_h = working.height();

    Ok(PreparedImage {
        bytes: encoded,
        mime_type: out_mime.to_owned(),
        width: final_w,
        height: final_h,
        original_width: orig_w,
        original_height: orig_h,
        original_bytes: bytes.len(),
        resized: true,
    })
}

fn fit_within_max_side(w: u32, h: u32, max_side: u32) -> (u32, u32) {
    let longest = w.max(h);
    if longest <= max_side {
        return (w, h);
    }
    let scale = max_side as f64 / longest as f64;
    let new_w = ((w as f64) * scale).round().max(1.0) as u32;
    let new_h = ((h as f64) * scale).round().max(1.0) as u32;
    (new_w.min(max_side), new_h.min(max_side))
}

fn encode_image(img: &DynamicImage, format: ImageFormat, jpeg_quality: u8) -> anyhow::Result<Vec<u8>> {
    let mut buf = Cursor::new(Vec::new());
    match format {
        ImageFormat::Jpeg => {
            let rgb = img.to_rgb8();
            let encoder =
                image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, jpeg_quality);
            rgb.write_with_encoder(encoder)
                .map_err(|e| anyhow::anyhow!("failed to encode jpeg: {e}"))?;
        }
        ImageFormat::Png => {
            img.write_to(&mut buf, ImageFormat::Png)
                .map_err(|e| anyhow::anyhow!("failed to encode png: {e}"))?;
        }
        other => {
            img.write_to(&mut buf, other)
                .map_err(|e| anyhow::anyhow!("failed to encode image: {e}"))?;
        }
    }
    Ok(buf.into_inner())
}

fn mime_for_format(format: ImageFormat) -> &'static str {
    match format {
        ImageFormat::Png => "image/png",
        ImageFormat::Jpeg => "image/jpeg",
        ImageFormat::WebP => "image/webp",
        ImageFormat::Gif => "image/gif",
        _ => "application/octet-stream",
    }
}

// ---------------------------------------------------------------------------
// 6. Tool Call Doom-Loop Guard
// ---------------------------------------------------------------------------

/// Structured warning emitted when a session repeats the exact same tool call too many times.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DoomLoopWarning {
    pub session_id: String,
    pub tool_name: String,
    pub args_sha256: String,
    pub consecutive_count: usize,
    pub threshold: usize,
    pub nudge: String,
}

#[derive(Debug, Clone)]
struct SessionCallStreak {
    tool_name: String,
    args_sha256: String,
    count: usize,
}

/// Tracks consecutive identical `(tool_name, canonical_args_sha256)` calls per session
/// and emits a structured [`DoomLoopWarning`] once the streak reaches `threshold`.
#[derive(Debug, Clone)]
pub struct ToolDoomLoopGuard {
    threshold: usize,
    sessions: HashMap<String, SessionCallStreak>,
}

impl Default for ToolDoomLoopGuard {
    fn default() -> Self {
        Self::new(DEFAULT_DOOM_LOOP_THRESHOLD)
    }
}

impl ToolDoomLoopGuard {
    /// Creates a new guard triggering warnings at `threshold` consecutive identical calls.
    pub fn new(threshold: usize) -> Self {
        Self {
            threshold: threshold.max(1),
            sessions: HashMap::new(),
        }
    }

    /// Returns the configured consecutive-repeat threshold.
    pub fn threshold(&self) -> usize {
        self.threshold
    }

    /// Records a tool call for `session_id` and returns a [`DoomLoopWarning`] once the
    /// consecutive identical call streak reaches `threshold`.
    pub fn record_call(
        &mut self,
        session_id: &str,
        tool_name: &str,
        args: &Value,
    ) -> Option<DoomLoopWarning> {
        let hash = canonical_args_sha256(args);
        let entry = self.sessions.entry(session_id.to_owned()).or_insert_with(|| {
            SessionCallStreak {
                tool_name: String::new(),
                args_sha256: String::new(),
                count: 0,
            }
        });

        if entry.tool_name == tool_name && entry.args_sha256 == hash {
            entry.count += 1;
        } else {
            entry.tool_name = tool_name.to_owned();
            entry.args_sha256 = hash.clone();
            entry.count = 1;
        }

        if entry.count >= self.threshold {
            let nudge = format!(
                "Doom-loop guard: '{tool_name}' was called {} consecutive times with identical arguments. \
                 Stop repeating the same call—inspect the prior output/error, change arguments or strategy, or escalate.",
                entry.count
            );
            Some(DoomLoopWarning {
                session_id: session_id.to_owned(),
                tool_name: tool_name.to_owned(),
                args_sha256: hash,
                consecutive_count: entry.count,
                threshold: self.threshold,
                nudge,
            })
        } else {
            None
        }
    }

    /// Clears the tracked call streak for `session_id`.
    pub fn reset_session(&mut self, session_id: &str) {
        self.sessions.remove(session_id);
    }

    /// Returns the current consecutive `(tool_name, count)` streak for `session_id`.
    pub fn streak(&self, session_id: &str) -> Option<(&str, usize)> {
        self.sessions
            .get(session_id)
            .map(|s| (s.tool_name.as_str(), s.count))
    }
}

/// Computes a deterministic SHA-256 hex digest of `args` with all object keys sorted recursively.
pub fn canonical_args_sha256(args: &Value) -> String {
    let canonical = canonicalize_json(args);
    let encoded = serde_json::to_vec(&canonical).unwrap_or_default();
    sha256_hex(&encoded)
}

fn canonicalize_json(val: &Value) -> Value {
    match val {
        Value::Object(map) => {
            let sorted: BTreeMap<String, Value> = map
                .iter()
                .map(|(k, v)| (k.clone(), canonicalize_json(v)))
                .collect();
            let mut out = Map::new();
            for (k, v) in sorted {
                out.insert(k, v);
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(canonicalize_json).collect()),
        other => other.clone(),
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgba};
    use serde_json::json;

    #[test]
    fn compact_signature_formats_complex_schemas_on_one_line() {
        let schema = json!({
            "type": "object",
            "required": ["prompt"],
            "properties": {
                "prompt": { "type": "string" },
                "kind": { "type": "string", "enum": ["subagent", "side", "chat"] },
                "project": { "type": "string" },
                "isolation": { "type": "string", "enum": ["shared", "worktree", "cloud"] },
                "draft": { "type": "boolean" },
                "tags": { "type": "array", "items": { "type": "string" } }
            }
        });
        let sig = format_compact_signature("create_thread", &schema);
        assert!(!sig.contains('\n'), "signature must be 1-line: {sig}");
        assert!(sig.starts_with("create_thread(prompt: string, {"), "{sig}");
        assert!(sig.contains("kind?: \"subagent\"|\"side\"|\"chat\""), "{sig}");
        assert!(sig.contains("isolation?: \"shared\"|\"worktree\"|\"cloud\""), "{sig}");
        assert!(sig.contains("draft?: boolean"), "{sig}");
        assert!(sig.contains("tags?: string[]"), "{sig}");

        let empty = format_compact_signature("whoami", &json!({ "type": "object", "properties": {} }));
        assert_eq!(empty, "whoami()");
    }

    #[test]
    fn rank_tools_handles_exact_param_match_and_typo_tolerance() {
        let tools = vec![
            SearchableTool::new(
                "find_threads",
                "Search past conversations by keyword, status, or touched file.",
                json!({
                    "type": "object",
                    "properties": {
                        "q": { "type": "string" },
                        "file": { "type": "string" },
                        "isolation": { "type": "string" }
                    }
                }),
            ),
            SearchableTool::new(
                "list_devices",
                "List connected machines in this workspace.",
                json!({ "type": "object", "properties": {} }),
            ),
            SearchableTool::new(
                "create_thread",
                "Spawn a new chat or subagent thread.",
                json!({
                    "type": "object",
                    "properties": {
                        "prompt": { "type": "string" },
                        "stacked_on": { "type": "string" }
                    }
                }),
            ),
        ];

        // Exact name match beats everything.
        let exact = rank_tools("find_threads", &tools);
        assert_eq!(exact[0].name, "find_threads");
        assert_eq!(exact[0].match_kind, ToolMatchKind::Exact);

        // Parameter name match (`stacked_on`) surfaces `create_thread`.
        let param_hit = rank_tools("stacked_on", &tools);
        assert!(!param_hit.is_empty());
        assert_eq!(param_hit[0].name, "create_thread");

        // Typo query (`fnd_threds`) finds `find_threads` via trigram Jaccard similarity.
        let typo = rank_tools("fnd_threds", &tools);
        assert!(!typo.is_empty(), "typo query should match find_threads");
        assert_eq!(typo[0].name, "find_threads");
        assert_eq!(typo[0].match_kind, ToolMatchKind::Trigram);
    }

    #[test]
    fn validate_args_produces_self_correcting_hints() {
        let schema = json!({
            "type": "object",
            "required": ["prompt"],
            "properties": {
                "prompt": { "type": "string" },
                "isolation": { "type": "string", "enum": ["shared", "worktree", "cloud"] },
                "limit": { "type": "integer", "minimum": 1, "maximum": 100 }
            }
        });

        // Valid args pass.
        assert!(
            validate_args_with_hints(
                "create_thread",
                &schema,
                &json!({ "prompt": "hi", "isolation": "worktree", "limit": 10 })
            )
            .is_ok()
        );

        // Missing required + unknown typo field + enum violation + integer mismatch.
        let err = validate_args_with_hints(
            "create_thread",
            &schema,
            &json!({
                "isolaton": "cloud",
                "isolation": "worktre",
                "limit": "ten"
            }),
        )
        .unwrap_err();

        let kinds: Vec<&str> = err.issues.iter().map(|i| i.kind.as_str()).collect();
        assert!(kinds.contains(&"missing_required"), "{kinds:?}");
        assert!(kinds.contains(&"unknown_field"), "{kinds:?}");
        assert!(kinds.contains(&"enum_mismatch"), "{kinds:?}");
        assert!(kinds.contains(&"type_mismatch"), "{kinds:?}");

        let unknown = err.issues.iter().find(|i| i.kind == "unknown_field").unwrap();
        assert!(
            unknown.suggestion.as_deref().unwrap_or("").contains("isolation"),
            "expected typo hint for isolation: {unknown:?}"
        );
        let enum_err = err.issues.iter().find(|i| i.kind == "enum_mismatch").unwrap();
        assert!(
            enum_err.suggestion.as_deref().unwrap_or("").contains("worktree"),
            "expected enum suggestion for worktree: {enum_err:?}"
        );
        assert!(err.formatted.contains("Minimal valid example:"));
        assert_eq!(err.minimal_example, json!({ "prompt": "..." }));
    }

    #[test]
    fn spill_large_output_is_utf8_safe_and_writes_full_file() {
        let tmp = tempfile::tempdir().unwrap();

        // Small output is untouched.
        let small = spill_large_output("hello world", tmp.path(), 1024, 50);
        assert!(!small.truncated);
        assert!(small.spill_path.is_none());
        assert_eq!(small.text, "hello world");

        // Oversized multi-byte UTF-8 output (emoji + CJK) spills atomically.
        let line = "🚀 テスト line output with unicode 日本語 — 1234567890\n";
        let payload = line.repeat(600);
        let res = spill_large_output(&payload, tmp.path(), 1024, 400);

        assert!(res.truncated);
        assert_eq!(res.total_bytes, payload.len());
        assert_eq!(res.total_lines, 600);
        assert!(res.text.contains("truncated"));
        assert!(res.text.contains("pacific_exec"));

        let path = res.spill_path.expect("spill path must be present");
        assert!(path.exists(), "spill file must exist on disk");
        let saved = std::fs::read_to_string(&path).unwrap();
        assert_eq!(saved, payload, "full payload must match byte-for-byte");

        // Output line-limit-only spill also works.
        let many_short_lines = "a\n".repeat(450);
        let line_spill = spill_large_output(&many_short_lines, tmp.path(), 16 * 1024, 400);
        assert!(line_spill.truncated);
        assert!(line_spill.spill_path.is_some());
        assert_eq!(
            std::fs::read_to_string(line_spill.spill_path.unwrap()).unwrap(),
            many_short_lines
        );
    }

    #[test]
    fn prepare_image_downscales_3000x2000_png_under_1024px() {
        let img = ImageBuffer::from_fn(3000, 2000, |x, y| {
            Rgba([
                ((x * 255) / 3000) as u8,
                ((y * 255) / 2000) as u8,
                128,
                255,
            ])
        });
        let mut png_bytes = Cursor::new(Vec::new());
        DynamicImage::ImageRgba8(img)
            .write_to(&mut png_bytes, ImageFormat::Png)
            .unwrap();
        let raw = png_bytes.into_inner();

        // Untouched when already within limits.
        let untouched = prepare_image_for_context(&raw, 4096, raw.len() + 1024).unwrap();
        assert!(!untouched.resized);
        assert_eq!(untouched.width, 3000);
        assert_eq!(untouched.height, 2000);

        // Downscaled when side > 1024.
        let scaled = prepare_image_for_context(&raw, 1024, 5 * 1024 * 1024).unwrap();
        assert!(scaled.resized);
        assert_eq!(scaled.original_width, 3000);
        assert_eq!(scaled.original_height, 2000);
        assert!(scaled.width <= 1024);
        assert!(scaled.height <= 1024);
        // Preserve 3:2 aspect ratio (~1024x683).
        let ratio = scaled.width as f64 / scaled.height as f64;
        assert!((ratio - 1.5).abs() < 0.05, "aspect ratio drifted: {ratio}");
    }

    #[test]
    fn doom_loop_guard_fires_on_three_repeats_and_resets_on_change() {
        let mut guard = ToolDoomLoopGuard::new(3);
        let a = json!({ "b": 2, "a": 1 });
        let a_reordered = json!({ "a": 1, "b": 2 });
        let b = json!({ "a": 99, "b": 2 });

        assert!(guard.record_call("sess-1", "search", &a).is_none());
        assert_eq!(guard.streak("sess-1"), Some(("search", 1)));

        // Reordered keys produce the exact same canonical hash.
        assert!(guard.record_call("sess-1", "search", &a_reordered).is_none());
        assert_eq!(guard.streak("sess-1"), Some(("search", 2)));

        // Third identical call triggers warning.
        let warn = guard
            .record_call("sess-1", "search", &a)
            .expect("3rd repeat must trigger doom-loop warning");
        assert_eq!(warn.consecutive_count, 3);
        assert_eq!(warn.threshold, 3);
        assert!(warn.nudge.contains("search"));

        // Different args reset the streak.
        assert!(guard.record_call("sess-1", "search", &b).is_none());
        assert_eq!(guard.streak("sess-1"), Some(("search", 1)));

        // Separate session tracks independently.
        assert!(guard.record_call("sess-2", "search", &a).is_none());
        assert_eq!(guard.streak("sess-2"), Some(("search", 1)));

        guard.reset_session("sess-1");
        assert_eq!(guard.streak("sess-1"), None);
    }

    #[test]
    fn prepare_image_rejects_oversized_header_before_decoding() {
        // Minimal PNG header claiming 20_000 x 20_000 pixels (decompression bomb).
        let mut fake_png = Vec::new();
        fake_png.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        fake_png.extend_from_slice(&13u32.to_be_bytes()); // IHDR length
        fake_png.extend_from_slice(b"IHDR");
        fake_png.extend_from_slice(&20_000u32.to_be_bytes()); // width
        fake_png.extend_from_slice(&20_000u32.to_be_bytes()); // height
        fake_png.extend_from_slice(&[8, 6, 0, 0, 0]); // bit depth, color type, comp, filter, interlace
        fake_png.extend_from_slice(&0xe3704639u32.to_be_bytes()); // valid CRC-32 of IHDR chunk

        let err = prepare_image_for_context(&fake_png, 2048, 5 * 1024 * 1024).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("exceed") || msg.contains("limit") || msg.contains("20000"),
            "expected dimension limit error, got: {msg}"
        );
    }

    #[test]
    fn validate_args_supports_combinators_nullable_and_additional_properties() {
        // additionalProperties: true allows extra keys.
        let open_schema = json!({
            "type": "object",
            "properties": { "a": { "type": "string" } },
            "additionalProperties": true
        });
        assert!(validate_args_with_hints("t", &open_schema, &json!({ "a": "ok", "extra": 123 })).is_ok());

        // additionalProperties: { type: "string" } validates extra values.
        let map_schema = json!({
            "type": "object",
            "properties": { "a": { "type": "string" } },
            "additionalProperties": { "type": "string" }
        });
        assert!(validate_args_with_hints("t", &map_schema, &json!({ "a": "ok", "extra": "str" })).is_ok());
        assert!(validate_args_with_hints("t", &map_schema, &json!({ "a": "ok", "extra": 42 })).is_err());

        // Optional field accepts explicit null unless nullable: false.
        let opt_schema = json!({
            "type": "object",
            "properties": {
                "opt": { "type": "string" },
                "strict": { "type": "string", "nullable": false }
            }
        });
        assert!(validate_args_with_hints("t", &opt_schema, &json!({ "opt": null })).is_ok());
        assert!(validate_args_with_hints("t", &opt_schema, &json!({ "strict": null })).is_err());

        // anyOf, oneOf, allOf, nullable: true.
        let combo_schema = json!({
            "type": "object",
            "properties": {
                "any_field": { "anyOf": [{ "type": "string" }, { "type": "integer" }] },
                "one_field": { "oneOf": [{ "type": "string" }, { "type": "boolean" }] },
                "all_field": { "allOf": [{ "type": "integer", "minimum": 1 }, { "type": "integer", "maximum": 10 }] },
                "null_ok": { "type": "string", "nullable": true }
            }
        });
        assert!(
            validate_args_with_hints(
                "t",
                &combo_schema,
                &json!({ "any_field": 5, "one_field": true, "all_field": 7, "null_ok": null })
            )
            .is_ok()
        );
        assert!(
            validate_args_with_hints("t", &combo_schema, &json!({ "all_field": 99 })).is_err()
        );
        assert!(
            validate_args_with_hints("t", &combo_schema, &json!({ "any_field": [] })).is_err()
        );
    }

    #[test]
    fn spill_large_output_enforces_max_bytes_on_line_only_truncation() {
        let tmp = tempfile::tempdir().unwrap();
        let line = "abcdefghij\n";
        let payload = line.repeat(500); // 5500 bytes, 500 lines
        let res = spill_large_output(&payload, tmp.path(), 6000, 100);
        assert!(res.truncated);
        assert!(res.text.len() <= 6000, "spilled text exceeded max_bytes: {}", res.text.len());

        // Tiny max_bytes smaller than marker must still stay <= max_bytes and valid UTF-8.
        let tiny = spill_large_output(&payload, tmp.path(), 25, 100);
        assert!(tiny.truncated);
        assert!(tiny.text.len() <= 25, "tiny spill exceeded max_bytes: {}", tiny.text.len());
        let zero = spill_large_output(&payload, tmp.path(), 0, 100);
        assert!(zero.truncated);
        assert_eq!(zero.text.len(), 0);
    }

    #[test]
    fn validate_args_combinators_allow_sibling_keys_and_build_anyof_minimal_example() {
        // anyOf / oneOf / allOf subschemas allow sibling properties unless explicitly closed.
        let merged = json!({
            "type": "object",
            "allOf": [
                { "type": "object", "properties": { "a": { "type": "string" } }, "required": ["a"] },
                { "type": "object", "properties": { "b": { "type": "integer" } }, "required": ["b"] }
            ]
        });
        assert!(
            validate_args_with_hints("t", &merged, &json!({ "a": "ok", "b": 42 })).is_ok()
        );

        // Explicit additionalProperties: false inside a combinator branch still rejects extras.
        let closed = json!({
            "type": "object",
            "anyOf": [
                {
                    "type": "object",
                    "properties": { "a": { "type": "string" } },
                    "required": ["a"],
                    "additionalProperties": false
                }
            ]
        });
        assert!(
            validate_args_with_hints("t", &closed, &json!({ "a": "ok", "extra": 1 })).is_err()
        );

        // Minimal example for refine_rollback-style schema with top-level properties and anyOf required.
        let refine_rollback = json!({
            "type": "object",
            "properties": {
                "id": { "type": "string" },
                "refinement_id": { "type": "string" },
                "reason": { "type": "string" }
            },
            "anyOf": [
                { "required": ["id"] },
                { "required": ["refinement_id"] }
            ]
        });
        let err = validate_args_with_hints("refine_rollback", &refine_rollback, &json!({}))
            .unwrap_err();
        assert_eq!(err.minimal_example, json!({ "id": "..." }));
    }

    #[cfg(unix)]
    #[test]
    fn write_spill_blob_atomic_tightens_blobs_dir_to_0700() {
        use std::os::unix::fs::PermissionsExt;

        let base = tempfile::tempdir().expect("tempdir");
        let blobs_dir = base.path().join("blobs");
        std::fs::create_dir_all(&blobs_dir).expect("mkdir");
        std::fs::set_permissions(&blobs_dir, std::fs::Permissions::from_mode(0o755))
            .expect("chmod");

        let path = write_spill_blob_atomic("sensitive payload", &blobs_dir).expect("write blob");
        let dir_mode = std::fs::metadata(&blobs_dir)
            .expect("stat dir")
            .permissions()
            .mode()
            & 0o777;
        let file_mode = std::fs::metadata(&path)
            .expect("stat blob")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700, "blobs_dir must be tightened to 0o700");
        assert_eq!(file_mode, 0o600, "spill blob must be 0o600");
    }
}

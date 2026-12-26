//! Provider markup in assistant prose. Call on accumulated text, never on an
//! isolated token. A partial marker is held only while the text can still grow.
use std::borrow::Cow;

const OPEN: &str = "<proposed_plan>";
const CLOSE: &str = "</proposed_plan>";
/// The separate Markdown link in the transcript is a UI action. It is
/// intentionally excluded from the plan body, previews, search and copy.
pub const LINK_PART: &str = "reply:drive-plan:";

pub struct Proposal<'a> {
    pub visible: Cow<'a, str>,
    removed: Vec<std::ops::Range<usize>>,
    /// Only a closed proposal can be filed. An unmatched closer in an old
    /// transcript is still hidden, even if its opener was in an earlier part.
    pub body: Option<&'a str>,
}

pub fn parse(text: &str, streaming: bool) -> Proposal<'_> {
    let mut result = Proposal {
        visible: Cow::Borrowed(text),
        removed: Vec::new(),
        body: None,
    };
    let Some(last) = text.rfind('<') else {
        return result;
    };
    let partial =
        streaming && (OPEN.starts_with(&text[last..]) || CLOSE.starts_with(&text[last..]));
    if !partial && !text.contains(OPEN) && !text.contains(CLOSE) {
        return result;
    }
    let mut code = pulldown_cmark::Parser::new(text)
        .into_offset_iter()
        .filter_map(|(event, range)| match event {
            pulldown_cmark::Event::Code(_)
            | pulldown_cmark::Event::Start(pulldown_cmark::Tag::CodeBlock(_)) => Some(range),
            _ => None,
        })
        .peekable();
    let mut start = None;
    let mut visible = String::new();
    let mut keep = 0;
    for (at, rest) in text.match_indices('<').map(|(i, _)| (i, &text[i..])) {
        let len = if rest.starts_with(OPEN) {
            OPEN.len()
        } else if rest.starts_with(CLOSE) {
            CLOSE.len()
        } else if partial && at == last {
            rest.len()
        } else {
            continue;
        };
        while code.peek().is_some_and(|r| r.end <= at) {
            code.next();
        }
        if code.peek().is_some_and(|r| r.contains(&at)) {
            // A closer attached to a closing fence prevents CommonMark
            // from recognizing the fence itself.
            let line = text[..at].rsplit('\n').next().unwrap_or_default().trim();
            let fence = line.len() >= 3
                && (line.bytes().all(|b| b == b'`') || line.bytes().all(|b| b == b'~'));
            if start.is_none() || !fence || !(rest.starts_with(CLOSE) || CLOSE.starts_with(rest)) {
                continue;
            }
        }
        if text[..at].bytes().rev().take_while(|b| *b == b'\\').count() % 2 == 1 {
            continue;
        }
        // CommonMark only reports inline code once the matching backticks
        // arrive. Keep its literal tokens during an append-only replay too.
        if streaming && unfinished_span(text[..at].rsplit('\n').next().unwrap_or_default()) {
            continue;
        }
        let end = at + len;
        if rest.starts_with(OPEN) {
            // A literal mention in prose is not a proposed document.
            start = text[..at]
                .rsplit('\n')
                .next()
                .is_none_or(|s| s.trim().is_empty())
                .then_some(end);
            result.body = None;
        } else if rest.starts_with(CLOSE) {
            if let Some(from) = start.take() {
                result.body = Some(text[from..at].trim()).filter(|s| !s.is_empty());
            }
        }
        // Consume only the marker's own line. Keep Markdown indentation and
        // surrounding paragraph breaks, including a closer glued to a word.
        visible.push_str(&text[keep..at]);
        keep = end;
        if at == 0 || text[..at].ends_with('\n') {
            keep += if text[end..].starts_with("\r\n") {
                2
            } else if text[end..].starts_with('\n') || (streaming && &text[end..] == "\r") {
                1
            } else {
                0
            };
        }
        result.removed.push(at..keep);
    }
    if keep != 0 {
        visible.push_str(&text[keep..]);
        result.visible = Cow::Owned(visible);
    }
    result
}

fn unfinished_span(line: &str) -> bool {
    let mut width = 0;
    let mut rest = line;
    while let Some(at) = rest.find('`') {
        let run = rest[at..].bytes().take_while(|&b| b == b'`').count();
        if width == 0 && !rest[..at].ends_with('\\') {
            width = run;
        } else if width == run {
            width = 0;
        }
        rest = &rest[at + run..];
    }
    width != 0 && !(width >= 3 && line.trim_start().starts_with("```"))
}

/// Plan mode also permits ordinary questions and status reports. Only file
/// unmarked answers with a title and actual steps or sections, never a
/// checklist inside a code sample.
pub fn structured(text: &str) -> Option<&str> {
    use pulldown_cmark::{Event, HeadingLevel, Parser, Tag};
    let mut start = None;
    let (mut items, mut sections) = (0, 0);
    for (event, range) in Parser::new(text).into_offset_iter() {
        match event {
            Event::Start(Tag::Heading {
                level: HeadingLevel::H1,
                ..
            }) if start.is_none() => {
                start = Some(range.start);
            }
            Event::Start(Tag::Heading { .. }) if start.is_some() => sections += 1,
            Event::Start(Tag::Item) if start.is_some() => items += 1,
            _ => {}
        }
    }
    let at = start?;
    (items >= 2 || sections >= 2).then_some(&text[at..])
}

/// The journal is append-only. Recheck marker boundaries against the raw
/// accumulated text before publishing this delta, including held prefixes.
pub fn delta(previous: &str, more: &mut String) {
    if !more.contains('<')
        && !previous
            .bytes()
            .rev()
            .take(CLOSE.len() + 1)
            .any(|c| c == b'<')
    {
        return;
    }
    let raw = [previous, more].concat();
    let visible = parse(&raw, true).visible;
    let before = parse(previous, true).visible;
    if let Some(tail) = visible.strip_prefix(before.as_ref()) {
        *more = tail.to_owned();
    }
}

/// Text can span multiple continuations. Keep their ids and offsets in the
/// underlying document intact, changing just the text in the read model.
pub fn normalize(parts: &mut [&mut String], streaming: bool) {
    if let [one] = parts {
        if let Cow::Owned(clean) = parse(one, streaming).visible {
            **one = clean;
        }
    } else if parts.iter().any(|s| s.contains('<')) {
        let joined: String = parts.iter().map(|s| s.as_str()).collect();
        let parsed = parse(&joined, streaming);
        let mut offset = 0;
        for part in parts {
            let end = offset + part.len();
            for r in parsed
                .removed
                .iter()
                .rev()
                .filter(|r| r.start < end && r.end > offset)
            {
                part.replace_range(
                    r.start.saturating_sub(offset)..(r.end.min(end) - offset),
                    "",
                );
            }
            offset = end;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proposed_plan_hides_every_split_and_attached_closer() {
        let raw = "<proposed_plan>\r\n# Café\n- shipλ</proposed_plan>";
        for (i, _) in raw.char_indices() {
            let partial = parse(&raw[..i], true);
            assert!(!partial.visible.contains('<'), "{i}: {}", partial.visible);
            assert!(partial.body.is_none());
        }
        for (i, _) in raw.char_indices() {
            let mut a = raw[..i].to_owned();
            let mut b = raw[i..].to_owned();
            delta("", &mut a);
            delta(&raw[..i], &mut b);
            assert_eq!(a + &b, "# Café\n- shipλ");
        }
        let p = parse(raw, false);
        assert_eq!(p.visible, "# Café\n- shipλ");
        assert_eq!(p.body, Some("# Café\n- shipλ"));
        assert_eq!(parse("ok</proposed_plan>", false).visible, "ok");
        assert_eq!(parse("a <pro", false).visible, "a <pro");
        assert_eq!(parse("<proposed_plan>incomplete", false).body, None);
        let fenced = "<proposed_plan>\n```rs\nlet a = 2;\n```</proposed_plan>";
        assert_eq!(parse(fenced, false).body, Some("```rs\nlet a = 2;\n```"));
    }

    #[test]
    fn proposed_plan_structure_ignores_examples() {
        assert_eq!(
            structured("Here is a sample\n```md\n# Plan\n- a\n- b\n```"),
            None
        );
        assert_eq!(structured("# Status\n\n```md\n- a\n- b\n```"), None);
        let body = "# Build\n\n1. Compile\n2. Test";
        assert_eq!(structured(&format!("Ready.\n\n{body}")), Some(body));
    }

    #[test]
    fn proposed_plan_keeps_literal_markdown_and_surrounding_prose() {
        for sample in [
            "`<proposed_plan>sample</proposed_plan>`",
            "```xml\n<proposed_plan>one</proposed_plan>\n```",
            "~~~\n<proposed_plan>\n~~~",
            "    <proposed_plan>hello</proposed_plan>",
            r"\<proposed_plan>text\</proposed_plan>",
        ] {
            let p = parse(sample, false);
            assert_eq!(p.visible, sample);
            assert!(p.body.is_none());
            let mut replay = String::new();
            for (i, c) in sample.char_indices() {
                let mut token = c.to_string();
                delta(&sample[..i], &mut token);
                replay.push_str(&token);
            }
            assert_eq!(replay, sample);
        }
        let p = parse(
            "Intro\n<proposed_plan>\n# Plan\nUse `</proposed_plan>`\n</proposed_plan>\nEnd",
            false,
        );
        assert_eq!(p.body, Some("# Plan\nUse `</proposed_plan>`"));
        assert_eq!(p.visible, "Intro\n# Plan\nUse `</proposed_plan>`\nEnd");
    }
}

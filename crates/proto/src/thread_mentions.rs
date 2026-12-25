use std::ops::Range;

use crate::file_mentions::escape_mention_label;

pub const THREAD_MENTION_SCHEME: &str = "pacific-chat:";

pub struct ThreadMentionLink {
    pub range: Range<usize>,
    pub title: String,
    pub thread_id: String,
}

fn valid_thread_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn clean_title(title: &str) -> String {
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    if title.is_empty() {
        "Untitled thread".into()
    } else {
        title
    }
}

pub fn thread_mention_link(thread_id: &str, title: &str) -> Option<String> {
    valid_thread_id(thread_id).then(|| {
        format!(
            "[{}]({THREAD_MENTION_SCHEME}{thread_id})",
            escape_mention_label(&clean_title(title))
        )
    })
}

pub fn thread_mention_links(text: &str) -> Vec<ThreadMentionLink> {
    if !text.contains(THREAD_MENTION_SCHEME) {
        return Vec::new();
    }
    let mut image_depth = 0;
    let mut open: Option<(Range<usize>, String)> = None;
    let mut title = String::new();
    let mut links = Vec::new();
    for (event, range) in pulldown_cmark::Parser::new(text).into_offset_iter() {
        match &event {
            pulldown_cmark::Event::Start(pulldown_cmark::Tag::Image { .. }) => image_depth += 1,
            pulldown_cmark::Event::End(pulldown_cmark::TagEnd::Image) => image_depth -= 1,
            _ => {}
        }
        if image_depth > 0 {
            continue;
        }
        match event {
            pulldown_cmark::Event::Start(pulldown_cmark::Tag::Link { dest_url, .. }) => {
                if let Some(id) = dest_url.strip_prefix(THREAD_MENTION_SCHEME)
                    && valid_thread_id(id)
                {
                    open = Some((range, id.to_owned()));
                    title.clear();
                }
            }
            pulldown_cmark::Event::Text(text) | pulldown_cmark::Event::Code(text)
                if open.is_some() =>
            {
                title.push_str(&text);
            }
            pulldown_cmark::Event::End(pulldown_cmark::TagEnd::Link) => {
                if let Some((range, thread_id)) = open.take()
                    && thread_mention_link(&thread_id, &title).as_deref() == Some(&text[range.clone()])
                {
                    links.push(ThreadMentionLink {
                        range,
                        title: clean_title(&title),
                        thread_id,
                    });
                }
            }
            _ => {}
        }
    }
    links
}

pub fn thread_mention_prompt(text: &str) -> String {
    let mut out = String::new();
    let mut at = 0;
    for link in thread_mention_links(text) {
        out.push_str(&text[at..link.range.start]);
        out.push_str(&format!(
            "the Pacific thread \"{}\" (thread id {}; read it with the Pacific read_thread tool)",
            link.title, link.thread_id
        ));
        at = link.range.end;
    }
    out.push_str(&text[at..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chips_round_trip_and_reach_the_agent_as_a_readable_reference() {
        let link = thread_mention_link("0fd51606-ab", "Brief  Hello\nInteraction").unwrap();
        assert_eq!(link, "[Brief Hello Interaction](pacific-chat:0fd51606-ab)");
        let text = format!("Compare {link} with this one");
        let links = thread_mention_links(&text);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].title, "Brief Hello Interaction");
        assert_eq!(links[0].thread_id, "0fd51606-ab");
        assert_eq!(&text[links[0].range.clone()], link);
        assert_eq!(
            thread_mention_prompt(&text),
            "Compare the Pacific thread \"Brief Hello Interaction\" (thread id 0fd51606-ab; \
             read it with the Pacific read_thread tool) with this one"
        );
        let marked = thread_mention_link("a1", "[x](y) `z`").unwrap();
        assert_eq!(thread_mention_links(&marked)[0].title, "[x](y) `z`");
    }

    #[test]
    fn only_canonical_plain_ids_become_chips() {
        assert!(thread_mention_link("../x", "t").is_none());
        assert!(thread_mention_link("", "t").is_none());
        let link = thread_mention_link("a1", "Title").unwrap();
        for literal in [
            format!("`{link}`"),
            format!("```\n{link}\n```"),
            format!("\\{link}"),
            "[x](pacific-chat:a b)".to_owned(),
            "[x](pacific-chat:a/b)".to_owned(),
        ] {
            assert!(thread_mention_links(&literal).is_empty(), "{literal}");
            assert_eq!(thread_mention_prompt(&literal), literal);
        }
        assert_eq!(thread_mention_links("[](pacific-chat:a1)").len(), 0);
    }
}

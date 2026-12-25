use std::sync::{Arc, Mutex, PoisonError};

use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::{Config, Term};
use alacritty_terminal::vte::ansi::Processor;

#[derive(Clone, Copy)]
struct Size {
    cols: usize,
    rows: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

#[derive(Clone, Default)]
struct Answers(Arc<Mutex<Vec<u8>>>);

impl EventListener for Answers {
    fn send_event(&self, event: Event) {
        if let Event::PtyWrite(text) = event {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend_from_slice(text.as_bytes());
        }
    }
}

pub(super) struct HostReplies {
    term: Term<Answers>,
    parser: Processor,
    answers: Answers,
}

impl HostReplies {
    pub fn new(cols: u16, rows: u16) -> Self {
        let answers = Answers::default();
        let config = Config {
            scrolling_history: 500,
            ..Config::default()
        };
        Self {
            term: Term::new(config, &size(cols, rows), answers.clone()),
            parser: Processor::new(),
            answers,
        }
    }

    pub fn read_screen(&self, max_lines: usize) -> Vec<String> {
        let limit = if max_lines == 0 { 120 } else { max_lines.min(500) };
        let grid = self.term.grid();
        let cols = grid.columns();
        let screen_lines = grid.screen_lines() as i32;
        let history = grid.history_size() as i32;
        let mut lines = Vec::with_capacity(limit.min((history + screen_lines).max(0) as usize));
        for row in -history..screen_lines {
            let line = Line(row);
            let mut text = String::with_capacity(cols);
            for col in 0..cols {
                let cell = &grid[line][Column(col)];
                if cell.flags.contains(alacritty_terminal::term::cell::Flags::WIDE_CHAR_SPACER) {
                    continue;
                }
                text.push(cell.c);
            }
            let trimmed = text.trim_end();
            lines.push(trimmed.to_owned());
        }
        while lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }
        if lines.len() > limit {
            lines.drain(..lines.len() - limit);
        }
        lines
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Vec<u8> {
        self.parser.advance(&mut self.term, bytes);
        if self.parser.sync_timeout().sync_timeout().is_some() {
            self.parser.stop_sync(&mut self.term);
        }
        std::mem::take(
            &mut *self
                .answers
                .0
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        )
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.term.resize(size(cols, rows));
    }
}

fn size(cols: u16, rows: u16) -> Size {
    Size {
        cols: usize::from(cols.max(2)),
        rows: usize::from(rows.max(1)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_queries_are_answered_at_once() {
        let mut host = HostReplies::new(80, 24);
        assert_eq!(host.feed(b"\x1b[c"), b"\x1b[?6c");
        assert_eq!(host.feed(b"hello\x1b[6n"), b"\x1b[1;6R");
        assert!(host.feed(b"just text\r\n").is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_host_answers_in_the_pty_unless_a_self_answering_viewer_is_attached() {
        use base64::Engine as _;
        use std::time::Duration;
        if !std::path::Path::new("/bin/bash").exists() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let terminals = crate::Terminals::new();
        let ask = "stty -echo; printf '\\033[6n'; IFS= read -rsd R -t 2 pos; \
                   printf '%s[%s]\\n' GOT \"${pos#*[}\"; stty echo\n";
        let got =
            |events: &mut tokio::sync::mpsc::UnboundedReceiver<pacific_proto::TerminalEvent>| {
                let mut text = String::new();
                while let Ok(event) = events.try_recv() {
                    if let pacific_proto::TerminalEvent::Data { data, .. } = event {
                        let bytes = base64::engine::general_purpose::STANDARD
                            .decode(data)
                            .unwrap();
                        text.push_str(&String::from_utf8_lossy(&bytes));
                    }
                }
                text
            };
        for (answers_itself, expect_answer) in [(false, true), (true, false)] {
            let session = terminals
                .open_with_shell(dir.path().to_str().unwrap(), 80, 24, Some("/bin/bash"))
                .unwrap();
            let mut events = terminals
                .subscribe_viewer(&session.id, None, answers_itself)
                .unwrap();
            tokio::time::sleep(Duration::from_millis(300)).await;
            terminals.write_bytes(&session.id, ask.as_bytes()).unwrap();
            let mut seen = String::new();
            let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
            while !seen.contains("GOT[") || !seen[seen.find("GOT[").unwrap()..].contains(']') {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "no reply line: {seen:?}"
                );
                tokio::time::sleep(Duration::from_millis(50)).await;
                seen.push_str(&got(&mut events));
            }
            let reply = &seen[seen.find("GOT[").unwrap()..];
            let reply = &reply[..=reply.find(']').unwrap()];
            if expect_answer {
                assert!(reply.contains(';'), "host should answer: {reply:?}");
            } else {
                assert_eq!(reply, "GOT[]", "host must stay silent: {reply:?}");
            }
            terminals.close(&session.id).unwrap();
        }
    }

    #[test]
    fn answers_follow_the_pty_size_and_ignore_synchronized_updates() {
        let mut host = HostReplies::new(80, 24);
        host.resize(100, 30);
        assert_eq!(host.feed(b"\x1b[999;999H\x1b[6n"), b"\x1b[30;100R");
        assert_eq!(host.feed(b"\x1b[?2026h\x1b[1;1H\x1b[6n"), b"\x1b[1;1R");
    }

    #[test]
    fn read_screen_captures_rendered_lines_and_scrollback_limit() {
        let mut host = HostReplies::new(40, 4);
        host.feed(b"line 1\r\nline 2\r\nline 3\r\nline 4\r\nline 5\r\n");
        let all = host.read_screen(120);
        assert_eq!(all, vec!["line 1", "line 2", "line 3", "line 4", "line 5"]);
        let tail = host.read_screen(2);
        assert_eq!(tail, vec!["line 4", "line 5"]);
    }
}

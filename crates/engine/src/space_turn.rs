use pacific_doc::MessagePart;
use pacific_proto::{AgentEvent, delegation};

const NOTE: &str = "note";

/// Only a person or the initial greeting needs a fallback answer. An
/// unrelated or archived sender can still wake the Space and get a reply
/// through coordination without its notes becoming public speech.
pub(crate) fn asks_the_space(prompt: &str) -> bool {
    if let Some((notice, _)) = delegation::wake_notice(prompt) {
        return notice.opening;
    }
    pacific_proto::agent_messages::agent_message_sender(prompt).is_none()
}

pub(crate) struct SpaceTurn {
    asked: bool,
    owed: bool,
    said: bool,
}

impl SpaceTurn {
    pub(crate) fn begin(asked: bool, replied: bool) -> Self {
        Self {
            asked,
            owed: asked && !replied,
            said: replied,
        }
    }

    pub(crate) fn message(&mut self, asked: bool) {
        self.owed |= asked;
        self.asked = self.owed;
    }

    pub(crate) fn goes_on(&mut self) {
        self.owed = self.asked;
    }

    pub(crate) fn fold(&mut self, folded: &mut Vec<MessagePart>, event: &AgentEvent) {
        let (kind, text) = match event {
            AgentEvent::TextDelta { text } => (NOTE, text),
            AgentEvent::ReasoningDelta { text } => ("r", text),
            AgentEvent::Reply { .. } => {
                self.owed = false;
                self.said = true;
                return pacific_doc::fold_event_into_parts(folded, event);
            }
            AgentEvent::React { remove, .. } => {
                if !remove {
                    self.owed = false;
                }
                return;
            }
            AgentEvent::StaySilent { .. } => {
                self.owed = false;
                self.asked = false;
                return;
            }
            _ => return pacific_doc::fold_event_into_parts(folded, event),
        };
        if text.is_empty() {
            return;
        }
        let noting = kind == NOTE;
        if let Some(MessagePart::Reasoning { id, text: tail }) = folded.last_mut()
            && id.starts_with(NOTE) == noting
        {
            tail.push_str(text);
            return;
        }
        folded.push(MessagePart::Reasoning {
            id: format!("{kind}{}", folded.len()),
            text: text.clone(),
        });
    }

    pub(crate) fn end(&mut self, folded: &mut [MessagePart], stopped: bool) -> bool {
        if std::mem::take(&mut self.owed) && !stopped {
            say_the_last_notes(folded);
            self.said = true;
        }
        !std::mem::take(&mut self.said)
    }
}

fn is_note(part: &MessagePart) -> bool {
    matches!(part, MessagePart::Reasoning { id, text } if id.starts_with(NOTE) && !text.trim().is_empty())
}

fn say_the_last_notes(folded: &mut [MessagePart]) {
    let Some(last) = folded.iter().rposition(is_note) else {
        return;
    };
    let first = folded[..last]
        .iter()
        .rposition(|part| matches!(part, MessagePart::Tool { .. } | MessagePart::Input { .. }))
        .map_or(0, |at| at + 1);
    for (at, part) in folded.iter_mut().enumerate().skip(first) {
        if is_note(part)
            && let MessagePart::Reasoning { text, .. } = part
        {
            *part = MessagePart::Text {
                id: format!("{}{at}", delegation::REPLY_PART),
                text: std::mem::take(text),
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pacific_proto::ToolCall;

    fn text(words: &str) -> AgentEvent {
        AgentEvent::TextDelta { text: words.into() }
    }

    fn thought(words: &str) -> AgentEvent {
        AgentEvent::ReasoningDelta { text: words.into() }
    }

    fn reply(id: &str, words: &str) -> AgentEvent {
        AgentEvent::Reply { id: format!("reply:{id}"), text: words.into() }
    }

    fn command(id: &str) -> AgentEvent {
        AgentEvent::ToolCall { id: id.into(), call: ToolCall::Exec { command: "ls".into() } }
    }

    fn shown(folded: &[MessagePart]) -> Vec<(&'static str, String)> {
        folded
            .iter()
            .map(|part| match part {
                MessagePart::Text { text, .. } => ("said", text.clone()),
                MessagePart::Reasoning { id, text } if id.starts_with(NOTE) => ("note", text.clone()),
                MessagePart::Reasoning { text, .. } => ("thought", text.clone()),
                _ => ("tool", String::new()),
            })
            .collect()
    }

    fn play(turn: &mut SpaceTurn, events: &[AgentEvent]) -> Vec<MessagePart> {
        let mut folded = Vec::new();
        for event in events {
            turn.fold(&mut folded, event);
        }
        folded
    }

    #[test]
    fn only_replies_are_said_and_each_stands_in_its_place() {
        let mut turn = SpaceTurn::begin(true, false);
        let mut folded = play(
            &mut turn,
            &[thought("Hm."), text("Look"), text("ing."), command("k"), reply("1", "One."), reply("2", "Two."), text("Bye.")],
        );
        assert!(!turn.end(&mut folded, false));
        let said = |s: &str| s.to_owned();
        assert_eq!(
            shown(&folded),
            [
                ("thought", said("Hm.")),
                ("note", said("Looking.")),
                ("tool", said("")),
                ("said", said("One.")),
                ("said", said("Two.")),
                ("note", said("Bye.")),
            ]
        );
    }

    #[test]
    fn a_person_who_wrote_gets_the_last_words_when_the_tool_was_forgotten() {
        let mut turn = SpaceTurn::begin(true, false);
        let mut folded = play(&mut turn, &[text("Checking."), command("k"), text("It's done."), thought("Good.")]);
        assert!(!turn.end(&mut folded, false));
        assert_eq!(shown(&folded).iter().filter(|(kind, _)| *kind == "said").count(), 1);
        assert_eq!(shown(&folded)[2], ("said", "It's done.".into()));
        assert!(folded[2].id().starts_with(delegation::REPLY_PART));

        let mut turn = SpaceTurn::begin(true, false);
        let mut folded = play(&mut turn, &[text("It's done."), command("k")]);
        turn.end(&mut folded, false);
        assert_eq!(shown(&folded)[0], ("said", "It's done.".into()), "a tool after the answer doesn't lose it");
    }

    #[test]
    fn a_turn_nobody_asked_for_is_quiet_unless_it_replies() {
        let mut turn = SpaceTurn::begin(false, false);
        let mut folded = play(&mut turn, &[text("Nothing to do.")]);
        assert!(turn.end(&mut folded, false));
        assert_eq!(shown(&folded), [("note", "Nothing to do.".into())]);
        play(&mut turn, &[reply("1", "It shipped.")]);
        assert!(!turn.end(&mut [], false));
        assert!(turn.end(&mut [], false), "the next turn starts over");
    }

    #[test]
    fn staying_silent_and_being_stopped_say_nothing() {
        for (events, stopped) in [
            (vec![text("Not for me."), AgentEvent::StaySilent { reason: None }], false),
            (vec![text("Let me look.")], true),
        ] {
            let mut turn = SpaceTurn::begin(true, false);
            let mut folded = play(&mut turn, &events);
            assert!(turn.end(&mut folded, stopped));
            assert!(shown(&folded).iter().all(|(kind, _)| *kind == "note"));
        }
    }

    #[test]
    fn a_question_still_waits_when_a_thread_writes_after_it_or_the_work_goes_on() {
        let mut turn = SpaceTurn::begin(true, false);
        turn.message(false);
        let mut folded = play(&mut turn, &[text("Here it is.")]);
        assert!(!turn.end(&mut folded, false));
        turn.goes_on();
        let mut folded = play(&mut turn, &[text("The tests passed.")]);
        assert!(!turn.end(&mut folded, false), "its own background work goes on with the same question");
        turn.message(false);
        let mut folded = play(&mut turn, &[text("Noted.")]);
        assert!(turn.end(&mut folded, false));

        let mut turn = SpaceTurn::begin(true, false);
        play(&mut turn, &[reply("1", "On it.")]);
        turn.message(false);
        let mut folded = play(&mut turn, &[text("Noted.")]);
        assert!(!turn.end(&mut folded, false), "the turn did say something");
        assert_eq!(shown(&folded), [("note", "Noted.".into())]);
    }

    #[test]
    fn reacting_satisfies_the_person_without_turning_notes_into_a_reply() {
        let mut turn = SpaceTurn::begin(true, false);
        let mut folded = play(
            &mut turn,
            &[
                text("Short acknowledgment, a reaction fits."),
                AgentEvent::React {
                    message_id: "u1".into(),
                    emoji: "🙌".into(),
                    remove: false,
                },
            ],
        );
        assert!(turn.end(&mut folded, false), "reaction alone is quiet and doesn't promote notes");
        assert!(shown(&folded).iter().all(|(kind, _)| *kind == "note"));

        // Reacting early (👀) and then replying still shows the reply normally.
        let mut turn = SpaceTurn::begin(true, false);
        let mut folded = play(
            &mut turn,
            &[
                AgentEvent::React {
                    message_id: "u2".into(),
                    emoji: "👀".into(),
                    remove: false,
                },
                text("Checking."),
                reply("1", "All clear."),
            ],
        );
        assert!(!turn.end(&mut folded, false));
        assert_eq!(shown(&folded), [("note", "Checking.".into()), ("said", "All clear.".into())]);
    }
}

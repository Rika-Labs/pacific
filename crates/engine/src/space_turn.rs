use pacific_doc::MessagePart;
use pacific_proto::AgentEvent;

const NOTE: &str = "note";

pub(crate) struct SpaceTurn {
    said: bool,
}

impl SpaceTurn {
    pub(crate) fn begin(replied: bool) -> Self {
        Self { said: replied }
    }

    pub(crate) fn fold(&mut self, folded: &mut Vec<MessagePart>, event: &AgentEvent) {
        let (kind, text) = match event {
            AgentEvent::TextDelta { text } => (NOTE, text),
            AgentEvent::ReasoningDelta { text } => ("r", text),
            AgentEvent::Reply { .. } => {
                self.said = true;
                return pacific_doc::fold_event_into_parts(folded, event);
            }
            AgentEvent::React { .. } | AgentEvent::StaySilent { .. } => return,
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

    // Only an explicit reply can publish text, even after a wake or a direct question.
    pub(crate) fn finish_quietly(&mut self) -> bool {
        !std::mem::take(&mut self.said)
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
        let mut turn = SpaceTurn::begin(false);
        let folded = play(
            &mut turn,
            &[thought("Hm."), text("Look"), text("ing."), command("k"), reply("1", "One."), reply("2", "Two."), text("Bye.")],
        );
        assert!(!turn.finish_quietly());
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
    fn omitting_reply_leaves_all_notes_private() {
        let mut turn = SpaceTurn::begin(false);
        let folded = play(&mut turn, &[text("Checking."), command("k"), text("It's done."), thought("Good.")]);
        assert!(turn.finish_quietly());
        assert_eq!(shown(&folded)[2], ("note", "It's done.".into()));
        assert!(!folded.iter().any(|part| matches!(part, MessagePart::Text { .. })));
    }

    #[test]
    fn a_turn_nobody_asked_for_is_quiet_unless_it_replies() {
        let mut turn = SpaceTurn::begin(false);
        let folded = play(&mut turn, &[text("Nothing to do.")]);
        assert!(turn.finish_quietly());
        assert_eq!(shown(&folded), [("note", "Nothing to do.".into())]);
        play(&mut turn, &[reply("1", "It shipped.")]);
        assert!(!turn.finish_quietly());
        assert!(turn.finish_quietly(), "the next turn starts over");
    }

    #[test]
    fn a_silent_turn_after_a_resumed_reply_does_not_publish_its_notes() {
        let mut turn = SpaceTurn::begin(true);
        let folded = play(&mut turn, &[text("Noted."), AgentEvent::StaySilent { reason: None }]);
        assert!(!turn.finish_quietly(), "the resumed turn already replied");
        assert_eq!(shown(&folded), [("note", "Noted.".into())]);
        let later = play(&mut turn, &[text("The tests passed.")]);
        assert!(turn.finish_quietly());
        assert_eq!(shown(&later), [("note", "The tests passed.".into())]);
    }

    #[test]
    fn reacting_satisfies_the_person_without_turning_notes_into_a_reply() {
        let mut turn = SpaceTurn::begin(false);
        let folded = play(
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
        assert!(turn.finish_quietly(), "reaction alone is quiet and doesn't promote notes");
        assert!(shown(&folded).iter().all(|(kind, _)| *kind == "note"));

        // Reacting early (👀) and then replying still shows the reply normally.
        let mut turn = SpaceTurn::begin(false);
        let folded = play(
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
        assert!(!turn.finish_quietly());
        assert_eq!(shown(&folded), [("note", "Checking.".into()), ("said", "All clear.".into())]);
    }
}

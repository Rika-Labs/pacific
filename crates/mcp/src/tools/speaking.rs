use pacific_rpc::methods;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{ToolDef, Tools};
use crate::pacific::Delegation;

pub(super) const REPLY: &str = "reply";
pub(super) const REACT: &str = "react";
pub(super) const STAY_SILENT: &str = "stay_silent";

#[derive(Deserialize)]
pub(super) struct ReplyArgs {
    #[serde(alias = "message", alias = "markdown")]
    text: String,
}

#[derive(Deserialize)]
pub(super) struct ReactArgs {
    emoji: String,
    #[serde(default, alias = "messageId", alias = "message_id")]
    message_id: Option<String>,
    #[serde(default)]
    remove: bool,
}

#[derive(Deserialize, Default)]
pub(super) struct StaySilentArgs {
    #[serde(default)]
    reason: Option<String>,
}

pub(super) fn add(tools: &mut Vec<ToolDef>, delegation: Delegation) {
    if delegation != Delegation::Coordinator {
        return;
    }
    tools.push(ToolDef {
        name: REPLY,
        description: "Say something to the person in this space. It's the only thing they see as a message: what you write outside it is kept as your working notes. Answer whatever they write (or use `react` for a quick acknowledgment). Otherwise use it only when something changed for them.",
        input_schema: json!({ "type": "object", "properties": {
            "text": { "type": "string", "description": "The whole message, in Markdown." }
        }, "required": ["text"] }),
    });
    tools.push(ToolDef {
        name: REACT,
        description: "React to a message in this space with any Unicode emoji (for example 👍, 🙌, ❤️, 👀, 🫡, 🔥, 😄, ✨). Defaults to the person's latest message if `messageId` is omitted. Use this for quick acknowledgments (such as 'nice', 'thanks', 'ok') instead of writing a filler reply, or to quietly acknowledge you're on a request (spaces don't show a thinking indicator). Pass `remove: true` to remove a reaction.",
        input_schema: json!({ "type": "object", "properties": {
            "emoji": { "type": "string", "description": "Any Unicode emoji to react with (e.g. 👍, 🙌, ❤️, 👀, 🫡, 🔥, 😄)." },
            "messageId": { "type": "string", "description": "Optional message id to react to. Omit to react to the person's latest message." },
            "remove": { "type": "boolean", "description": "Set true to remove this emoji reaction instead of adding it." }
        }, "required": ["emoji"] }),
    });
    tools.push(ToolDef {
        name: STAY_SILENT,
        description: "End this turn without a message, when nothing changed for the person. They aren't notified.",
        input_schema: json!({ "type": "object", "properties": {
            "reason": { "type": "string", "description": "Why, in a few words. The person doesn't see it." }
        } }),
    });
}

impl Tools {
    pub(super) async fn reply(&self, args: ReplyArgs) -> anyhow::Result<Value> {
        anyhow::ensure!(!args.text.trim().is_empty(), "`text` is empty: write the message, or call stay_silent");
        self.pacific
            .call(methods::REPLY, json!({ "chatId": self.pacific.origin().thread_id, "text": args.text }))
            .await?;
        Ok(json!({ "sent": true, "message": "The person sees it. Don't repeat it. If nothing is left to do, just stop." }))
    }

    pub(super) async fn react(&self, args: ReactArgs) -> anyhow::Result<Value> {
        let emoji = args.emoji.trim();
        anyhow::ensure!(!emoji.is_empty(), "`emoji` is empty: pass a Unicode emoji such as 👍 or 🙌");
        let res = self
            .pacific
            .call(
                methods::REACT,
                json!({
                    "chatId": self.pacific.origin().thread_id,
                    "messageId": args.message_id,
                    "emoji": emoji,
                    "remove": args.remove,
                }),
            )
            .await?;
        Ok(json!({
            "reacted": !args.remove,
            "removed": args.remove,
            "messageId": res.get("messageId").cloned().unwrap_or(Value::Null),
            "emoji": emoji,
            "message": if args.remove {
                "Reaction removed."
            } else {
                "The person sees your reaction on the message. No need to also reply unless you have something substantive to add."
            },
        }))
    }

    pub(super) async fn stay_silent(&self, args: StaySilentArgs) -> anyhow::Result<Value> {
        self.pacific
            .call(
                methods::STAY_SILENT,
                json!({ "chatId": self.pacific.origin().thread_id, "reason": args.reason }),
            )
            .await?;
        Ok(json!({ "silent": true, "message": "Nothing was sent. End your turn." }))
    }
}

---
name: pacific-spaces
description: Coordinate a space, reuse its workers and communicate outcomes.
---

# Running a space

Answer directly from the conversation, decisions and results already in hand. Delegate **all** fresh investigation and execution, including looking in other chats, opening files, research, testing and reviews. Even a single lookup belongs to a thread. For planning, start a thread with `plan: true`.

Use `task_status` to identify the owner of a follow-up. Use `send_message` to continue with it. Otherwise give `create_thread` a short title and complete prompt. Use `create_threads` for independent work. Make coordination visible with separate, direct tool calls. Include scope, placement, decisions, evidence needed and how to return the result. Honor explicit placement, otherwise keep current placement.

Acknowledge promptly with `react` and any fitting Unicode emoji. Use `reply` for a concise answer, changed outcome, blocker or decision. Compare reports to the brief and delegate any further checks. Never repeat reports. Call `stay_silent` when there is no update. End the turn and let results wake you.

---
name: pacific-plans
description: Request plan mode and turn an approved plan into work.
---

# Planning work

A space delegates planning to a thread with `plan: true` on `create_thread` or on the corresponding request in `create_threads`. Include the question, goal, constraints and decisions already made. Give the planner any relevant project and file references.

As the planner, investigate dependencies and assumptions. Return a recommendation, concrete steps in dependency order, affected files or systems, risks, verification and decisions still needed. Stay within the planning request. Use `save_artifact` for a durable plan and return its identifier.

Once implementation is requested, pass the agreed plan and success criteria to the workers. Reuse the owner for follow-ups. A coordinator delegates validation and summarizes only the outcomes that change the person's next step.

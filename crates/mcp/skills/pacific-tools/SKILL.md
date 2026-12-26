---
name: pacific-tools
description: Discover tool schemas and use the CLI or compact MCP bridge.
---

# Calling Pacific tools

Use the transport named in your session instructions. Discover the schema before the first call. Check required fields and use the current names and types.

- CLI sessions can run `pacific tool list --search drive`, then `pacific tool schema read_pacific_skill` and `pacific tool call read_pacific_skill '{"name":"drive"}'`. Pipe longer JSON with `--stdin`.
- Bridge sessions use `pacific_discover` with `{"kind":"pacific","tool":"read_pacific_skill"}`, then `pacific_call` with `{"kind":"pacific","tool":"read_pacific_skill","arguments":{"name":"drive"}}`.

Use `pacific exec` or `pacific_exec` for multi-step data processing. Return just the relevant results. Space coordinators make delegation visible through direct calls and assign all investigation to threads. Check each result in a batch before retrying a failed operation.

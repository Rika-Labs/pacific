---
name: pacific-files
description: Work with local files, worktrees and cross-device transfers.
---

# Files

Resolve file references against the thread's actual working directory on its host. Use `get_thread` if the directory or branch is uncertain. Inspect existing changes before editing, preserve the user's work, and check the result in the same checkout.

A path from another device may point to a different file here. Use a worker on the owning device for inspection. To share a deliverable across devices use `write_drive_file` and return the private Drive path. On the receiving side use `read_drive_file` and verify the content before replacing anything.

Use `save_artifact` for a document the person should revisit and `show_image` to display a local image. Include a useful location and verification result in your final answer.

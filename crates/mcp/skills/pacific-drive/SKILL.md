---
name: pacific-drive
description: Store private files, artifacts and handoffs in Pacific Drive.
---

# Pacific Drive

Drive is private. Use it for durable deliverables and handoffs across devices. Follow the current scope and use the actual project and space identifiers returned by Pacific.

- Space documents live under `Projects/{project}/spaces/{space}/`. Its threads use `Projects/{project}/spaces/{space}/threads/`.
- Other project threads use `Projects/{project}/threads/`.
- Projectless threads use `Threads/`.

For a document such as a plan or report, use `save_artifact`. Keep the returned identifier for revisions and use `read_artifact` to reopen it. For files, use `list_drive_files` or `search_drive` to locate the item and `read_drive_file` to inspect it.

Create folders with `create_drive_folder` and write with `write_drive_file`. Check the destination before `move_drive_file` or overwriting. Use `delete_drive_file` only for the intended item. Report the saved path or identifier. A Drive path does not imply a public link or a local filesystem path.

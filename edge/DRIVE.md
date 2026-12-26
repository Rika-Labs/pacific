# Private Drive integration

Send a JSON object by `POST /drive/{orgId}/{action}` with the user or Cloud runner's
`Authorization: Bearer …` header. The org must match the token. Cloud requests
also require a current enrollment for that user, account and session device.
Devices using the same user and workspace see the same files.
There is no public object URL or caller-supplied owner.

An entry has `id`, `path`, `name`, `dir` (boolean), `size` (bytes),
`rev` (integer) and `updatedAt` (epoch milliseconds). Optional `mime`,
`threadId`, `artifactId` and `title` survive moves and edits that omit them.
The thread and artifact fields record provenance only.

- `list` accepts `{path}` and returns `{entries}` with immediate children.
- `search` accepts `{query,path?}` and returns `{entries}` from the subtree.
  It matches literal, case-insensitive substrings of relative paths and titles.
- `read` accepts either `{id}` or `{path}`. It returns the file entry plus
  `text` or standard `base64`, matching the write format.
- `write` accepts `{path,text|base64,mime?,rev?,requestId?,threadId?,artifactId?,title?}`.
  The response is the saved entry. Omit `rev` for creation and send the
  latest `rev` for replacement. Use a fresh `requestId` per logical write and reuse it for identical retries.
  A retry returns the original entry, even after a later change. Read by ID
  for the current state.
- `mkdir` accepts `{path}` and returns the directory entry, including when
  it already exists. Write, mkdir and move create missing parents.
- `move` accepts `{path,to,rev?}`. Supply a full destination path. The
  returned entry retains its ID. Descendant IDs also survive and revisions
  change throughout the moved subtree.
- `delete` accepts `{path,rev?}` and returns `{ok:true}` for files and empty
  directories. A directory revision describes the directory itself.

Paths are case-sensitive, relative to `""` (root), with slash separators.
No absolute paths, backslashes, control characters, empty segments, `.` or
`..`. A trailing slash is optional. Paths can have up to 1,024 Unicode code
points and each segment up to 255. Clients select the default parent for
new files using the following conventions.

- Space files use `Projects/{project}/spaces/{space}/`.
- Threads delegated by a Space append `threads/` to that path.
- Ordinary project threads use `Projects/{project}/threads/`.
- Projectless threads use `Threads/`.

Surface HTTP 409 conflicts to the user. These include a missing or stale
overwrite guard, a reused request ID with different input, a blocked path,
a move collision and a nonempty directory deletion. Refresh before retrying
an edit. A deleted account returns 410. The JSON request limit is 8 MiB
including encoding overhead (413). Search and list are unpaginated.

## Edge wiring

`DRIVE_ROOMS` binds SQLite `DriveRoom` at migration **v9**, before automation
v10. Both Wrangler configs and the workerd fixture register the class.
The existing `BLOBS` binding stores immutable uploads under
`drive/{userId}/{orgId}/{uuid}`. One object named `drive1/{userId}` scopes
paths, IDs, revision counters and request receipts by org. A write publishes
its R2 key and receipt in one SQLite transaction. An alarm retries cleanup
of unpublished or superseded keys. Only the latest content is retained.
Write receipts keep the original entry metadata until account purge.
The account purge workflow wipes the object, leaves the purge marker and
deletes the entire user prefix, including former organizations.

Run `npm run typecheck` and
`npm run test:workerd -- test/workerd/drive.workerd.test.ts test/workerd/account-purge.workerd.test.ts`
from `edge/` with the existing dependencies.

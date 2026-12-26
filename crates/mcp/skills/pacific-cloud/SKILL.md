---
name: pacific-cloud
description: Place work on a dedicated cloud machine and hand off results.
---

# Cloud placement

Follow explicit placement. Otherwise keep the current placement. Local work runs natively on the chosen device. Each cloud thread has its own dedicated machine, including new threads started from cloud. To continue with a particular checkout or running process, reuse the owning thread.

When creating a thread for cloud work, check the live `create_thread` schema and specify cloud placement. Include the project, starting revision and required setup. Verify the actual device and checkout there before running commands. Never assume another machine has local uncommitted edits, environment variables or services.

For handoff, report a reachable commit or save the result in private Drive. A path on a cloud machine alone will not transfer the file.

---
name: pacific-devices
description: Select an online device and run or track commands there.
---

# Devices

Honor the requested placement. Otherwise use the current device. Local threads run natively and each cloud thread gets a dedicated machine. Use `whoami` and `list_devices` to resolve ambiguous names. Check `device_stats` for capacity and `list_harnesses` or `list_models` for available agents.

Use your local shell for local work. For remote work, give `run_command` the target device and a working directory on that machine. Check the exit code and timeout. A missing response from an offline device leaves the outcome unknown.

For a long-running service use background mode and keep the returned id. Inspect with `list_commands` and `command_output`, then clean up with `stop_command` when appropriate. A coordinator sends this work to a thread.

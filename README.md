# Pacific

Control your coding agents (Claude Code, Codex, Cursor, OpenCode, Devin, Grok, Hermes, Pi, Oh My Pi, Antigravity, Muse Code, fx) locally by default, with optional multi-device sync.

*English | [简体中文](README.zh-CN.md) | [한국어](README.ko.md) | [日本語](README.ja.md) | [Español](README.es.md)*

![Pacific desktop app](docs/media/readme/app-screenshot.jpg)

## Desktop app

Download the latest release for your platform from [GitHub Releases](https://github.com/rika-labs/pacific/releases/latest):

- **macOS** (Apple silicon, macOS 13+) — `pacific-<version>-macos-arm64.dmg`
- **Windows** — `pacific-<version>-windows-x86_64-setup.exe`
- **Linux** — `pacific-<version>-linux-<arch>.tar.gz`, then run its `install.sh`

No account or network connection is needed; sessions stay on your device. The desktop app is built on [zgx](https://zgx.zeron.sh) (native Rust with a hot-reloading Luau UI supporting plugins, templates, and themes) and updates itself.

## Headless (CLI)

For servers and other machines without a display, such as a VPS that keeps agents running after you close your laptop. Linux only:

```bash
curl -fsSL https://pacific.rikalabs.sh/install.sh | sh
pacific status
```

The installer starts the engine as a background service that survives reboots.

```bash
pacific status      # local/synced mode and engine status
pacific update      # update to the latest release
pacific daemon start|stop|restart|status
```

## Multi-device sync (optional)

Sign in to start an agent on one device and follow or drive it from another:

```bash
pacific daemon stop
pacific login        # or: pacific logout to return to local-only
pacific daemon start
```

Devices signed in to the same account can read and write each other's workspace files, so only sign in devices you trust. Existing local sessions are never uploaded.

## Built on Zeron

Pacific is a fork of [Zeron](https://github.com/zeronsh/zeron), the open source workspace by Wing and its contributors.

---

Developing or curious how it works? [Ask DeepWiki](https://deepwiki.com/rika-labs/pacific), read [ARCHITECTURE.md](ARCHITECTURE.md), or see [CONTRIBUTORS.md](CONTRIBUTORS.md) and [apps/zgx/README.md](apps/zgx/README.md).

Licensed under the [MIT License](LICENSE).

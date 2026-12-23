#!/usr/bin/env python3
"""Put Pacific's name where people read it. Safe to run again: do so after merging upstream.

Only the words shown in the apps change. Code names (crates, binaries, `ZERON_*` settings, the
`zeron` command and MCP server, template and theme ids) stay upstream's, so merges stay small.
"""
import re
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
NAME = "Pacific"

# "Zeron v2" / "Zeron v3" are upstream's interface templates, by name; "Zeron Engine" is a binary.
WORD = re.compile(r"\bZeron\b(?! v\d| Engine|\.app|\.icon|\.entitlements|\\)")
STRING = re.compile(r'"(?:[^"\\]|\\.)*"|`[^`]*`')

SHOWN = [
    "apps/zgx/ui/locales/*.json",
    "apps/zgx/ui/screens/*.luau",
    "apps/zgx/ui/ds/locale_en.luau",
    "apps/zgx/ui/ds/look.luau",
    "apps/zgx/ui/tests/*.luau",
    "apps/zgx/ui/*_fixture.luau",
    "apps/zgx/src/appshots/*.rs",
    "apps/zgx/src/composer_atoms_tests.rs",
    "apps/zgx/src/dictation.rs",
    "apps/zgx/src/engine_update.rs",
    "apps/zgx/src/files.rs",
    "apps/zgx/src/github.rs",
    "apps/zgx/src/main.rs",
    "apps/zgx/src/plugins/consent.rs",
    "apps/zgx/src/plugins/host_bar.rs",
    "apps/zgx/src/shell_tests.rs",
    "apps/ios/Zeron/*.swift",
    "apps/ios/ZeronLiveActivity/*.swift",
]
# Its "Zeron" is a web page in a made-up history.
LEFT = {"apps/zgx/ui/tests/browser_settings.test.luau"}
# Notes to developers, not words on screen.
SKIP_LINE = re.compile(r"^\s*(--|//)|eprintln!|ui\.raw\(|https?://")


def main():
    files = subprocess.run(["git", "ls-files", "--", *SHOWN], cwd=ROOT, capture_output=True, text=True, check=True)
    changed = 0
    for rel in files.stdout.split("\n"):
        if not rel or rel in LEFT:
            continue
        path = ROOT / rel
        before = path.read_text(encoding="utf-8")
        after = "".join(
            line if SKIP_LINE.search(line) else STRING.sub(lambda m: WORD.sub(NAME, m[0]), line)
            for line in before.splitlines(keepends=True)
        )
        if after != before:
            path.write_text(after, encoding="utf-8")
            changed += 1
    print(f"{changed} files renamed to {NAME}")


if __name__ == "__main__":
    main()

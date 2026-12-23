#!/usr/bin/env python3
"""Turn upstream's Zeron into Pacific: every word, file, folder, crate, setting and command.

Safe to run again. After merging upstream, take its side of a conflict and run this:
    scripts/pacific/rename.py && cargo metadata --format-version 1 >/dev/null
"""
import os
import re
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]

# What these files say stays: they speak of upstream itself, or must stay as they were.
LEFT = re.compile(
    r"^scripts/pacific/"
    r"|^crates/proto/src/upstream_names\.rs$"  # reads chats saved before the rename
    r"|^edge/((?:vault/)?src/upstream-names|test/(?:unit|workerd)/upstream-names[.\w]*\.test|vault/test/workerd/agents\.workerd\.test)\.ts$"  # and Cloud machines made then
    r"|^edge/migrations/"  # already applied to the database
    r"|^\.github/FUNDING\.yml$"
    r"|^LICENSE|LICENSE\.txt$|^THIRD_PARTY_NOTICES\.md$"
    r"|^apps/landing/src/pages/(terms|privacy)\.astro$"  # the legal terms of upstream's company
)

# Addresses that are really upstream's.
KEEP = re.compile(
    r"zeronsh/(?:zgx|zui|gpui-component|zeron-zgx)\b"
    r"|zeronsh/comet/blob"
    r"|zgx\.zeron\.sh"
    r"|sponsors/zeronsh"
    r'|alias = "zeron\w*"'  # settings and chats saved before the rename
    r"|## [^\n]*Zeron[^\n]*\n\n[^\n]*\[Zeron\]\(https://github\.com/zeronsh/zeron\)[^\n]*"  # the README's credit
    r'|"owner\\":\\"zeronsh'  # a test's pull request of zgx's
)

SWAPS = [
    (r'const X_SITE = "@zeron";\n\n', ""),  # an account on X that isn't ours
    (r"\{ site: X_SITE \}", "{}"),
    # Where code counted the old name's letters.
    (r'1, 6\) == "zeron:"', '1, 8) == "pacific:"'),
    (r"wrapped\.data, string\.sub\(event, 7\)", "wrapped.data, string.sub(event, 9)"),
    (r'1, 11\) == "zeron-file:"', '1, 13) == "pacific-file:"'),
    (r'M\.relative\("", string\.sub\(target, 12\)\)', 'M.relative("", string.sub(target, 14))'),
    (r'(starts_with\("zeron_"\)[\s\S]{0,120}?)name\[6\.\.\]', r'\1name[8..]'),
    # Where it counted on the old name sorting last.
    (r'\[FILE, "zeron-template\.json"\]', '["pacific-template.json", FILE]'),
    # Its lookalikes, in the tests that refuse them.
    (r"zer0n", "pac1fic"),
    (r"Zer0n", "Pac1fic"),
    (r"zer_on", "pac_ific"),
    (r"Ζеrοn", "Расific"),
    (r'"(  )?ZER( )?"', r'"\1PAC\2"'),
    (r"3920131753", "1892623571"),  # the card's hash of the name
    (r"\d+\+zeronsh\[bot\]", "368352825+pacific-by-rika-labs[bot]"),
    (r"zeronsh(\[bot\]|%5Bbot%5D)", r"pacific-by-rika-labs\1"),
    (r"(?i)zeronsh/(?:zeron|comet)\b", "rika-labs/pacific"),
    (r"(?i)zeronsh", "rika-labs"),
    (r"sh\.zeron\b", "sh.rikalabs.pacific"),
    (r"sh/zeron\b", "sh/rikalabs/pacific"),
    (r"sh_zeron_", "sh_rikalabs_pacific_"),
    (r"zeron(\\+)\.sh\b", r"pacific\1.rikalabs\1.sh"),  # in a pattern
    (r"zeron\.sh\b", "pacific.rikalabs.sh"),
    (r"ZERON\.SH\b", "PACIFIC.RIKALABS.SH"),
    (r"zeron", "pacific"),
    (r"Zeron", "Pacific"),
    (r"ZERON", "PACIFIC"),
]
SWAPS = [(re.compile(a), b) for a, b in SWAPS]


def renamed(text):
    out, at = [], 0
    for kept in KEEP.finditer(text):
        out += [swap(text[at:kept.start()]), kept[0]]
        at = kept.end()
    return "".join(out + [swap(text[at:])])


def swap(text):
    for pattern, to in SWAPS:
        text = pattern.sub(to, text)
    return text


def main():
    listed = subprocess.run(["git", "ls-files", "-z"], cwd=ROOT, capture_output=True, check=True)
    files = [f for f in listed.stdout.decode().split("\0") if f]
    changed = moved = 0
    for rel in files:
        path = ROOT / rel
        if LEFT.search(rel):
            continue
        if path.is_symlink():
            to = renamed(os.readlink(path))
            if to != os.readlink(path):
                path.unlink()
                path.symlink_to(to)
            continue
        if not path.is_file():
            continue
        try:
            before = path.read_bytes().decode("utf-8")
        except UnicodeDecodeError:
            continue
        after = renamed(before)
        if after != before:
            path.write_bytes(after.encode("utf-8"))
            changed += 1
    for rel in files:
        to = renamed(rel)
        if to != rel and (ROOT / rel).exists():
            (ROOT / to).parent.mkdir(parents=True, exist_ok=True)
            os.replace(ROOT / rel, ROOT / to)
            moved += 1
            folder = (ROOT / rel).parent
            while folder != ROOT and not any(folder.iterdir()):
                folder.rmdir()
                folder = folder.parent
    print(f"{changed} files changed, {moved} moved")


if __name__ == "__main__":
    main()

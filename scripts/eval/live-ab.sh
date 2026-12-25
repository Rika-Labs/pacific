#!/bin/sh
# Compares two Pacific builds on the same live-LLM tasks. Makes real, billed model calls.
#   live-ab.sh <old pacific-ab binary> <new pacific-ab binary> <results.jsonl> [seeds] [harnesses] [tasks]
# AB_MODEL picks a model (each harness's default otherwise); AB_TIMEOUT is seconds per trial.
# Harnesses run side by side; within one, the arms alternate and swap who goes first per seed,
# so load and rate limits fall on both alike.
set -eu
old=$1; new=$2; out=$3
seeds=${4:-"1 2 3"}
harnesses=${5:-"claude-code codex antigravity"}
tasks=${6:-"find decision aggregate delegate"}
timeout=${AB_TIMEOUT:-300}
base="$HOME/.pacific/.eval-tmp"   # short, so the engine's socket path fits macOS's limit
mkdir -p "$base"

trial() { # arm binary harness task seed
  dir=$(mktemp -d "$base/a-XXXXXX")
  mkdir "$dir/t"
  # A clean environment: a Pacific or Claude session's own variables must not reach the trial.
  if line=$(env -i HOME="$HOME" USER="$USER" LOGNAME="$USER" SHELL="${SHELL:-/bin/sh}" LANG=en_US.UTF-8 \
      PATH="$HOME/.local/bin:/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin" TMPDIR="$dir/t" \
      "$2" "$1" "$3" "$4" "$5" "$timeout" "$dir" ${AB_MODEL:+"$AB_MODEL"} 2>"$dir/err" | tail -n 1) && [ -n "$line" ]; then
    printf '%s\n' "$line" >>"$out"
  else
    printf '{"arm":"%s","harness":"%s","task":"%s","seed":%s,"passed":false,"crashed":true}\n' "$1" "$3" "$4" "$5" >>"$out"
    tail -n 5 "$dir/err" >&2
  fi
  # Children asked to work alone leave worktrees of the trial's project behind.
  for wt in "$HOME/.pacific/worktrees/repo"/*; do
    if grep -qs "$dir/repo/" "$wt/.git"; then rm -rf "$wt"; fi
  done
  rm -rf "$dir"
}

for h in $harnesses; do
  (
    for s in $seeds; do
      for t in $tasks; do
        if [ $((s % 2)) -eq 1 ]; then
          trial old "$old" "$h" "$t" "$s"; trial new "$new" "$h" "$t" "$s"
        else
          trial new "$new" "$h" "$t" "$s"; trial old "$old" "$h" "$t" "$s"
        fi
      done
    done
  ) &
done
wait

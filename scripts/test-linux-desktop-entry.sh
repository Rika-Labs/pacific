#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
VERSION=9.9.9
fail() { echo "FAIL: $*" >&2; exit 1; }

ENGINE_VERSION=9.9.8
PKG="pacific-$VERSION-linux-x86_64"
mkdir -p "$WORK/site/releases" "$WORK/pkg/$PKG/ui/ds" "$WORK/shim"
cat >"$WORK/pkg/$PKG/pacific" <<'SHIM'
#!/bin/sh
dir="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
case "${1:-}" in
  --version) echo "pacific 9.9.9"; exit 0 ;;
  --verify-package)
    [ -f "$dir/package-manifest.json" ] \
      && [ -f "$dir/ui/ds/transcript.luau" ] \
      && [ -f "$dir/pacific-engine" ] \
      && [ ! -L "$dir/pacific-engine" ] \
      && [ -x "$dir/pacific-engine" ] \
      && [ -s "$dir/pacific-engine" ] \
      || { echo "missing packaged desktop file or engine helper" >&2; exit 1; }
    want_eng="$(sed -n 's/.*"engine_version"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$dir/package-manifest.json")"
    [ -n "$want_eng" ] || { echo "missing engine_version in package-manifest.json" >&2; exit 1; }
    eng_ver="$("$dir/pacific-engine" --version)" || exit 1
    [ "$eng_ver" = "pacific-engine $want_eng" ] || {
      echo "mismatched pacific-engine --version output: got '$eng_ver', expected 'pacific-engine $want_eng'" >&2
      exit 1
    }
    exit 0
    ;;
  *) exit 0 ;;
esac
SHIM
chmod 755 "$WORK/pkg/$PKG/pacific"
printf '#!/bin/sh\necho "pacific-engine %s"\n' "$ENGINE_VERSION" >"$WORK/pkg/$PKG/pacific-engine"
chmod 755 "$WORK/pkg/$PKG/pacific-engine"
cp "$ROOT/dist/pacific.desktop" "$WORK/pkg/$PKG/pacific.desktop"
printf 'not-really-a-png' >"$WORK/pkg/$PKG/pacific.png"
printf 'return "ok"\n' >"$WORK/pkg/$PKG/ui/ds/transcript.luau"
printf '{"version":"%s","engine_version":"%s","os":"linux","ui":["ds/transcript.luau"]}\n' "$VERSION" "$ENGINE_VERSION" >"$WORK/pkg/$PKG/package-manifest.json"
echo "$VERSION" >"$WORK/site/releases/latest.txt"
tar -czf "$WORK/site/releases/$PKG.tar.gz" -C "$WORK/pkg" "$PKG"
printf '#!/bin/sh\ncase "$1" in -s) echo Linux ;; -m) echo x86_64 ;; *) exec /usr/bin/uname "$@" ;; esac\n' >"$WORK/shim/uname"
chmod 755 "$WORK/shim/uname"

sed -n "/<<'INSTALL'/,/^INSTALL\$/p" "$ROOT/scripts/package-linux.sh" | sed '1d;$d' \
  | sed "s/__VERSION__/$VERSION/" >"$WORK/pkg/$PKG/install.sh"
chmod 755 "$WORK/pkg/$PKG/install.sh"

# Damaged desktop package: passes --version, fails --verify-package (missing UI module).
mkdir -p "$WORK/bad-site/releases" "$WORK/bad-pkg"
cp -R "$WORK/pkg/$PKG" "$WORK/bad-pkg/$PKG"
rm -f "$WORK/bad-pkg/$PKG/ui/ds/transcript.luau"
echo "$VERSION" >"$WORK/bad-site/releases/latest.txt"
tar -czf "$WORK/bad-site/releases/$PKG.tar.gz" -C "$WORK/bad-pkg" "$PKG"

# Damaged desktop package missing ONLY sibling pacific-engine helper.
mkdir -p "$WORK/no-engine-site/releases" "$WORK/no-engine-pkg"
cp -R "$WORK/pkg/$PKG" "$WORK/no-engine-pkg/$PKG"
rm -f "$WORK/no-engine-pkg/$PKG/pacific-engine"
echo "$VERSION" >"$WORK/no-engine-site/releases/latest.txt"
tar -czf "$WORK/no-engine-site/releases/$PKG.tar.gz" -C "$WORK/no-engine-pkg" "$PKG"

# Desktop package whose pacific-engine helper exists & is executable but fails to start (missing shared lib).
mkdir -p "$WORK/broken-engine-site/releases" "$WORK/broken-engine-pkg"
cp -R "$WORK/pkg/$PKG" "$WORK/broken-engine-pkg/$PKG"
cat >"$WORK/broken-engine-pkg/$PKG/pacific-engine" <<'SHIM'
#!/bin/sh
echo "pacific-engine: error while loading shared libraries: libmissing.so.1: cannot open shared object file" >&2
exit 127
SHIM
chmod 755 "$WORK/broken-engine-pkg/$PKG/pacific-engine"
echo "$VERSION" >"$WORK/broken-engine-site/releases/latest.txt"
tar -czf "$WORK/broken-engine-site/releases/$PKG.tar.gz" -C "$WORK/broken-engine-pkg" "$PKG"

# Desktop package whose pacific-engine starts cleanly but reports a mismatched engine version.
mkdir -p "$WORK/mismatch-engine-site/releases" "$WORK/mismatch-engine-pkg"
cp -R "$WORK/pkg/$PKG" "$WORK/mismatch-engine-pkg/$PKG"
printf '#!/bin/sh\necho "pacific-engine 9.9.7"\n' >"$WORK/mismatch-engine-pkg/$PKG/pacific-engine"
chmod 755 "$WORK/mismatch-engine-pkg/$PKG/pacific-engine"
echo "$VERSION" >"$WORK/mismatch-engine-site/releases/latest.txt"
tar -czf "$WORK/mismatch-engine-site/releases/$PKG.tar.gz" -C "$WORK/mismatch-engine-pkg" "$PKG"

# Pre-PR legacy desktop archive: ships ui/intro.luau, plugins-builtin/, and pacific-engine,
# WITHOUT package-manifest.json, zgx-package, or verifier flag support.
mkdir -p "$WORK/prepr-site/releases" "$WORK/prepr-pkg/$PKG/ui" "$WORK/prepr-pkg/$PKG/plugins-builtin/sample"
cat >"$WORK/prepr-pkg/$PKG/pacific" <<'SHIM'
#!/bin/sh
case "${1:-}" in
  --version) echo "pacific 9.9.9"; exit 0 ;;
  *) echo "unexpected argument $1" >&2; exit 2 ;;
esac
SHIM
chmod 755 "$WORK/prepr-pkg/$PKG/pacific"
printf '#!/bin/sh\necho "pacific-engine 9.9.9"\n' >"$WORK/prepr-pkg/$PKG/pacific-engine"
chmod 755 "$WORK/prepr-pkg/$PKG/pacific-engine"
cp "$ROOT/dist/pacific.desktop" "$WORK/prepr-pkg/$PKG/pacific.desktop"
printf 'not-really-a-png' >"$WORK/prepr-pkg/$PKG/pacific.png"
printf 'return "intro"\n' >"$WORK/prepr-pkg/$PKG/ui/intro.luau"
printf 'return "builtin"\n' >"$WORK/prepr-pkg/$PKG/plugins-builtin/sample/init.luau"
cp "$WORK/pkg/$PKG/install.sh" "$WORK/prepr-pkg/$PKG/install.sh"
echo "$VERSION" >"$WORK/prepr-site/releases/latest.txt"
tar -czf "$WORK/prepr-site/releases/$PKG.tar.gz" -C "$WORK/prepr-pkg" "$PKG"

# Damaged pre-PR legacy desktop archive missing pacific-engine.
mkdir -p "$WORK/prepr-bad-site/releases" "$WORK/prepr-bad-pkg"
cp -R "$WORK/prepr-pkg/$PKG" "$WORK/prepr-bad-pkg/$PKG"
rm -f "$WORK/prepr-bad-pkg/$PKG/pacific-engine"
echo "$VERSION" >"$WORK/prepr-bad-site/releases/latest.txt"
tar -czf "$WORK/prepr-bad-site/releases/$PKG.tar.gz" -C "$WORK/prepr-bad-pkg" "$PKG"

# Pre-PR legacy desktop archive whose pacific-engine exists & is executable but fails to start.
mkdir -p "$WORK/prepr-broken-eng-site/releases" "$WORK/prepr-broken-eng-pkg"
cp -R "$WORK/prepr-pkg/$PKG" "$WORK/prepr-broken-eng-pkg/$PKG"
cat >"$WORK/prepr-broken-eng-pkg/$PKG/pacific-engine" <<'SHIM'
#!/bin/sh
echo "pacific-engine: error while loading shared libraries: liblegacy.so.1: cannot open shared object file" >&2
exit 127
SHIM
chmod 755 "$WORK/prepr-broken-eng-pkg/$PKG/pacific-engine"
echo "$VERSION" >"$WORK/prepr-broken-eng-site/releases/latest.txt"
tar -czf "$WORK/prepr-broken-eng-site/releases/$PKG.tar.gz" -C "$WORK/prepr-broken-eng-pkg" "$PKG"

# Legacy CLI-only package: no desktop markers, rejects unknown flags.
mkdir -p "$WORK/legacy-site/releases" "$WORK/legacy-pkg/$PKG"
cat >"$WORK/legacy-pkg/$PKG/pacific" <<'SHIM'
#!/bin/sh
case "${1:-}" in
  --version) echo "pacific 9.9.9"; exit 0 ;;
  *) echo "unexpected argument $1" >&2; exit 2 ;;
esac
SHIM
chmod 755 "$WORK/legacy-pkg/$PKG/pacific"
cp "$ROOT/dist/pacific.desktop" "$WORK/legacy-pkg/$PKG/pacific.desktop"
printf 'not-really-a-png' >"$WORK/legacy-pkg/$PKG/pacific.png"
cp "$WORK/pkg/$PKG/install.sh" "$WORK/legacy-pkg/$PKG/install.sh"
echo "$VERSION" >"$WORK/legacy-site/releases/latest.txt"
tar -czf "$WORK/legacy-site/releases/$PKG.tar.gz" -C "$WORK/legacy-pkg" "$PKG"

# PATH without flock to test single-lock-protocol enforcement.
mkdir -p "$WORK/no-flock-bin"
for tool in sh bash curl tar mktemp mkdir rm mv ln cp cd cat grep sed tr uname readlink dirname basename chmod; do
  tpath="$(command -v "$tool" || true)"
  [ -n "$tpath" ] && ln -sf "$tpath" "$WORK/no-flock-bin/$tool"
done
ln -sf "$WORK/shim/uname" "$WORK/no-flock-bin/uname"

# mv shim that sends SIGTERM to its parent shell immediately AFTER replacing app/current,
# reproducing the publication-boundary signal window before published=1 runs.
mkdir -p "$WORK/sigterm-shim"
REAL_MV="$(command -v mv)"
cat >"$WORK/sigterm-shim/mv" <<SHIM
#!/bin/sh
"$REAL_MV" "\$@"
rc=\$?
if [ "\$rc" -eq 0 ]; then
  case "\$*" in
    *"/.pacific/app/current") kill -TERM "\$PPID" ;;
  esac
fi
exit "\$rc"
SHIM
chmod 755 "$WORK/sigterm-shim/mv"

fn_body() { sed -n '/^install_desktop_entry() {$/,/^}$/p' "$1"; }
[ -n "$(fn_body "$ROOT/edge/src/install.sh")" ] || fail "install_desktop_entry not found"
[ "$(fn_body "$ROOT/edge/src/install.sh")" = "$(fn_body "$ROOT/scripts/package-linux.sh")" ] \
  || fail "install_desktop_entry differs between edge/src/install.sh and scripts/package-linux.sh"

mkdir -p "$WORK/tmp"
run_curl() {
  local home="$1"; shift
  env -i HOME="$home" USER=tester PATH="$WORK/shim:/usr/bin:/bin" TMPDIR="$WORK/tmp" \
    PACIFIC_BASE_URL="file://$WORK/site" "$@" \
    sh "$ROOT/edge/src/install.sh" >"$WORK/out.log" 2>&1 \
    || { cat "$WORK/out.log" >&2; fail "curl installer exited non-zero"; }
  [ -z "$(ls -A "$WORK/tmp")" ] || fail "curl installer left files in TMPDIR: $(ls -A "$WORK/tmp")"
}
run_tarball() {
  local home="$1"; shift
  env -i HOME="$home" USER=tester PATH="/usr/bin:/bin" TMPDIR="$WORK/tmp" "$@" \
    bash "$WORK/pkg/$PKG/install.sh" >"$WORK/out.log" 2>&1 \
    || { cat "$WORK/out.log" >&2; fail "tarball installer exited non-zero"; }
  [ -z "$(ls -A "$WORK/tmp")" ] || fail "tarball installer left files in TMPDIR: $(ls -A "$WORK/tmp")"
}
run_curl_from() {
  local site="$1" home="$2"; shift 2
  env -i HOME="$home" USER=tester PATH="$WORK/shim:/usr/bin:/bin" TMPDIR="$WORK/tmp" \
    PACIFIC_BASE_URL="file://$site" "$@" \
    sh "$ROOT/edge/src/install.sh"
}
run_tarball_from() {
  local pkg_dir="$1" home="$2"; shift 2
  env -i HOME="$home" USER=tester PATH="/usr/bin:/bin" TMPDIR="$WORK/tmp" "$@" \
    bash "$pkg_dir/install.sh"
}

check() {
  local home="$1" data="$2" entry="$2/applications/pacific.desktop"
  [ -f "$entry" ] || fail "missing $entry"
  [ -f "$data/icons/hicolor/1024x1024/apps/pacific.png" ] || fail "missing hicolor icon"
  grep -qxF "TryExec=$home/.pacific/app/current/pacific" "$entry" || fail "TryExec: $(grep '^TryExec' "$entry")"
  grep -qxF "Icon=$home/.pacific/app/current/pacific.png" "$entry" || fail "Icon: $(grep '^Icon' "$entry")"
  grep -qxF "StartupWMClass=pacific" "$entry" || fail "StartupWMClass changed"
  [ "$(grep -c '^\[Desktop Entry\]' "$entry")" = 1 ] || fail "duplicated entry"
  [ "$(grep -c '^Exec=' "$entry")" = 1 ] || fail "Exec lines"
  [ -z "$(find "$data" -name '.pacific*')" ] || fail "temp files left behind"
  [ ! -e "$data/icons/hicolor/icon-theme.cache" ] || fail "created a hicolor icon cache"
  if command -v desktop-file-validate >/dev/null 2>&1; then
    desktop-file-validate "$entry" || fail "desktop-file-validate"
  fi
}

check_clean_app_root() {
  local home="$1" label="$2"
  [ -L "$home/.pacific/app/current" ] || fail "$label: current is not a symlink"
  [ "$(basename "$(readlink "$home/.pacific/app/current")")" = "$VERSION" ] \
    || fail "$label: current target basename is not $VERSION ($(readlink "$home/.pacific/app/current"))"
  [ "$(readlink "$home/.local/bin/pacific")" = "$home/.pacific/app/current/pacific" ] \
    || fail "$label: ~/.local/bin/pacific does not point to current/pacific"
  local gen_count
  gen_count="$(find "$home/.pacific/app/.releases" -mindepth 1 -maxdepth 1 -type d | wc -l | tr -d '[:space:]')"
  [ "$gen_count" = "1" ] || fail "$label: expected 1 generation in .releases, got $gen_count"
  [ -z "$(find "$home/.pacific/app" -maxdepth 1 -name '.*' ! -name '.releases')" ] \
    || fail "$label: left hidden temp dirs/files in $home/.pacific/app"
  [ -z "$(find "$home/.pacific/app/current" -maxdepth 1 -name '.install-*' -o -name '*.gen-*')" ] \
    || fail "$label: found nested staging dir inside active generation"
}

for installer in curl tarball; do
  run() { "run_$installer" "$@"; }

  home="$WORK/$installer-a/home"; mkdir -p "$home"
  run "$home"
  check "$home" "$home/.local/share"
  check_clean_app_root "$home" "$installer-initial"
  grep -qxF "Exec=$home/.pacific/app/current/pacific %u" "$home/.local/share/applications/pacific.desktop" \
    || fail "$installer: Exec line"
  before="$(cat "$home/.local/share/applications/pacific.desktop")"

  # 1. Remove a listed UI module while keeping the pacific binary executable, then
  #    rerun the same-version installer and confirm the missing module is restored.
  [ -f "$home/.pacific/app/current/ui/ds/transcript.luau" ] \
    || fail "$installer: initial install missing ui/ds/transcript.luau"
  rm -f "$home/.pacific/app/current/ui/ds/transcript.luau"
  [ -x "$home/.pacific/app/current/pacific" ] \
    || fail "$installer: pacific executable missing before repair test"
  run "$home"
  check "$home" "$home/.local/share"
  check_clean_app_root "$home" "$installer-repair"
  [ -f "$home/.pacific/app/current/ui/ds/transcript.luau" ] \
    || fail "$installer: same-version reinstall did not restore removed ui/ds/transcript.luau"
  grep -qxF 'return "ok"' "$home/.pacific/app/current/ui/ds/transcript.luau" \
    || fail "$installer: restored ui/ds/transcript.luau had unexpected contents"
  [ "$before" = "$(cat "$home/.local/share/applications/pacific.desktop")" ] || fail "$installer: re-run changed the entry"

  # 2. Staged damaged desktop package (passes --version, fails --verify-package)
  #    must be rejected BEFORE modifying the healthy installation.
  healthy_target="$(readlink "$home/.pacific/app/current")"
  if [ "$installer" = "curl" ]; then
    if run_curl_from "$WORK/bad-site" "$home" >"$WORK/bad.log" 2>&1; then
      fail "$installer: damaged staged desktop package unexpectedly succeeded"
    fi
  else
    if run_tarball_from "$WORK/bad-pkg/$PKG" "$home" >"$WORK/bad.log" 2>&1; then
      fail "$installer: damaged staged desktop package unexpectedly succeeded"
    fi
  fi
  [ "$(readlink "$home/.pacific/app/current")" = "$healthy_target" ] \
    || fail "$installer: damaged staged package altered current symlink"
  [ -f "$home/.pacific/app/current/ui/ds/transcript.luau" ] \
    || fail "$installer: damaged staged package damaged existing ui/ds/transcript.luau"
  check_clean_app_root "$home" "$installer-after-bad-stage"

  # 2b. Staged desktop package missing ONLY sibling pacific-engine helper must be rejected
  #     BEFORE modifying the healthy installation.
  if [ "$installer" = "curl" ]; then
    if run_curl_from "$WORK/no-engine-site" "$home" >"$WORK/no-engine.log" 2>&1; then
      fail "$installer: staged desktop package missing pacific-engine unexpectedly succeeded"
    fi
  else
    if run_tarball_from "$WORK/no-engine-pkg/$PKG" "$home" >"$WORK/no-engine.log" 2>&1; then
      fail "$installer: staged desktop package missing pacific-engine unexpectedly succeeded"
    fi
  fi
  [ "$(readlink "$home/.pacific/app/current")" = "$healthy_target" ] \
    || fail "$installer: package missing pacific-engine altered current symlink"
  [ -x "$home/.pacific/app/current/pacific-engine" ] \
    || fail "$installer: package missing pacific-engine damaged existing pacific-engine"
  check_clean_app_root "$home" "$installer-after-no-engine"

  # 2b2. Staged desktop package whose sibling pacific-engine fails to start (loader error)
  #      must be rejected BEFORE modifying the healthy installation and surface the error.
  if [ "$installer" = "curl" ]; then
    if run_curl_from "$WORK/broken-engine-site" "$home" >"$WORK/broken-engine.log" 2>&1; then
      fail "$installer: staged desktop package with unstartable pacific-engine unexpectedly succeeded"
    fi
  else
    if run_tarball_from "$WORK/broken-engine-pkg/$PKG" "$home" >"$WORK/broken-engine.log" 2>&1; then
      fail "$installer: staged desktop package with unstartable pacific-engine unexpectedly succeeded"
    fi
  fi
  grep -q "libmissing.so.1" "$WORK/broken-engine.log" \
    || fail "$installer: loader error from pacific-engine was not surfaced"
  [ "$(readlink "$home/.pacific/app/current")" = "$healthy_target" ] \
    || fail "$installer: package with unstartable pacific-engine altered current symlink"
  check_clean_app_root "$home" "$installer-after-broken-engine"

  # 2b3. Staged desktop package whose pacific-engine starts cleanly but reports a mismatched
  #      engine version (different from package-manifest.json) must be rejected.
  if [ "$installer" = "curl" ]; then
    if run_curl_from "$WORK/mismatch-engine-site" "$home" >"$WORK/mismatch-engine.log" 2>&1; then
      fail "$installer: staged desktop package with mismatched pacific-engine version unexpectedly succeeded"
    fi
  else
    if run_tarball_from "$WORK/mismatch-engine-pkg/$PKG" "$home" >"$WORK/mismatch-engine.log" 2>&1; then
      fail "$installer: staged desktop package with mismatched pacific-engine version unexpectedly succeeded"
    fi
  fi
  [ "$(readlink "$home/.pacific/app/current")" = "$healthy_target" ] \
    || fail "$installer: package with mismatched pacific-engine altered current symlink"
  check_clean_app_root "$home" "$installer-after-mismatch-engine"

  # 2c. Running desktop/engine process in previous generation preserves that generation's
  #     files during a same-version reinstall, then cleans up once the process exits.
  SLEEP_BIN="$(command -v sleep)"
  home_busy="$WORK/$installer-busy/home"; mkdir -p "$home_busy"
  run "$home_busy"
  busy_old="$(readlink "$home_busy/.pacific/app/current")"
  cp "$SLEEP_BIN" "$busy_old/pacific-engine"
  chmod 755 "$busy_old/pacific-engine"
  "$busy_old/pacific-engine" 30 &
  busy_pid=$!
  run "$home_busy"
  busy_new="$(readlink "$home_busy/.pacific/app/current")"
  [ "$busy_new" != "$busy_old" ] || { kill "$busy_pid" 2>/dev/null || true; wait "$busy_pid" 2>/dev/null || true; fail "$installer: current did not switch to new generation"; }
  [ -f "$busy_old/ui/ds/transcript.luau" ] || { kill "$busy_pid" 2>/dev/null || true; wait "$busy_pid" 2>/dev/null || true; fail "$installer: deleted running generation's ui/ds/transcript.luau"; }
  kill "$busy_pid" 2>/dev/null || true
  wait "$busy_pid" 2>/dev/null || true
  run "$home_busy"
  [ ! -e "$(dirname "$busy_old")" ] || fail "$installer: did not clean up superseded generation after process exited"
  check_clean_app_root "$home_busy" "$installer-after-busy-exit"

  # 2d. Same running-process preservation for a legacy $app_root/$VERSION directory.
  home_leg_busy="$WORK/$installer-legacy-busy/home"
  mkdir -p "$home_leg_busy/.pacific/app/$VERSION"
  cp -R "$WORK/pkg/$PKG/." "$home_leg_busy/.pacific/app/$VERSION/"
  ln -s "$home_leg_busy/.pacific/app/$VERSION" "$home_leg_busy/.pacific/app/current"
  cp "$SLEEP_BIN" "$home_leg_busy/.pacific/app/$VERSION/pacific-engine"
  chmod 755 "$home_leg_busy/.pacific/app/$VERSION/pacific-engine"
  "$home_leg_busy/.pacific/app/$VERSION/pacific-engine" 30 &
  leg_busy_pid=$!
  run "$home_leg_busy"
  [ -f "$home_leg_busy/.pacific/app/$VERSION/ui/ds/transcript.luau" ] || { kill "$leg_busy_pid" 2>/dev/null || true; wait "$leg_busy_pid" 2>/dev/null || true; fail "$installer: deleted running legacy version directory"; }
  kill "$leg_busy_pid" 2>/dev/null || true
  wait "$leg_busy_pid" 2>/dev/null || true
  run "$home_leg_busy"
  [ ! -e "$home_leg_busy/.pacific/app/$VERSION" ] || fail "$installer: did not clean up legacy directory after process exited"
  check_clean_app_root "$home_leg_busy" "$installer-after-legacy-busy-exit"

  # 3. Concurrent overlapping same-version installers must serialize cleanly,
  #    never drop the live current/pacific path, and never nest generations.
  stop_probe="$WORK/$installer-stop-probe"
  probe_fail="$WORK/$installer-probe-fail"
  rm -f "$stop_probe" "$probe_fail"
  (
    while [ ! -f "$stop_probe" ]; do
      if [ ! -x "$home/.pacific/app/current/pacific" ] || [ ! -f "$home/.pacific/app/current/ui/ds/transcript.luau" ]; then
        echo "missing live path during reinstall" >"$probe_fail"
        exit 1
      fi
    done
  ) &
  probe_pid=$!
  if [ "$installer" = "curl" ]; then
    run_curl_from "$WORK/site" "$home" >"$WORK/conc1.log" 2>&1 &
    p1=$!
    run_curl_from "$WORK/site" "$home" >"$WORK/conc2.log" 2>&1 &
    p2=$!
  else
    run_tarball_from "$WORK/pkg/$PKG" "$home" >"$WORK/conc1.log" 2>&1 &
    p1=$!
    run_tarball_from "$WORK/pkg/$PKG" "$home" >"$WORK/conc2.log" 2>&1 &
    p2=$!
  fi
  wait "$p1" || { cat "$WORK/conc1.log" >&2; touch "$stop_probe"; wait "$probe_pid" || true; fail "$installer: concurrent installer 1 failed"; }
  wait "$p2" || { cat "$WORK/conc2.log" >&2; touch "$stop_probe"; wait "$probe_pid" || true; fail "$installer: concurrent installer 2 failed"; }
  touch "$stop_probe"
  wait "$probe_pid" || true
  [ ! -f "$probe_fail" ] || fail "$installer: live current path disappeared during same-version reinstall"
  check_clean_app_root "$home" "$installer-concurrent"

  # 4. Legacy $app_root/$VERSION damaged install is replaced cleanly via atomic current switch.
  home_leg="$WORK/$installer-legacy-migrate/home"
  mkdir -p "$home_leg/.pacific/app/$VERSION"
  cp -R "$WORK/bad-pkg/$PKG/." "$home_leg/.pacific/app/$VERSION/"
  ln -s "$home_leg/.pacific/app/$VERSION" "$home_leg/.pacific/app/current"
  run "$home_leg"
  check "$home_leg" "$home_leg/.local/share"
  check_clean_app_root "$home_leg" "$installer-legacy-migrate"
  [ -f "$home_leg/.pacific/app/current/ui/ds/transcript.luau" ] \
    || fail "$installer: legacy migration did not repair ui/ds/transcript.luau"
  [ ! -e "$home_leg/.pacific/app/$VERSION" ] \
    || fail "$installer: legacy $VERSION directory was not cleaned up after atomic switch"

  # 5. Publication failure when ~/.local/bin/pacific cannot be updated leaves previous generation intact.
  home_fail="$WORK/$installer-bin-fail/home"; mkdir -p "$home_fail"
  run "$home_fail"
  prev_target="$(readlink "$home_fail/.pacific/app/current")"
  rm -f "$home_fail/.local/bin/pacific"
  mkdir -p "$home_fail/.local/bin/pacific"
  if [ "$installer" = "curl" ]; then
    if run_curl_from "$WORK/site" "$home_fail" >"$WORK/binfail.log" 2>&1; then
      fail "$installer: expected failure when ~/.local/bin/pacific is a directory"
    fi
  else
    if run_tarball_from "$WORK/pkg/$PKG" "$home_fail" >"$WORK/binfail.log" 2>&1; then
      fail "$installer: expected failure when ~/.local/bin/pacific is a directory"
    fi
  fi
  [ -d "$prev_target" ] && [ -f "$prev_target/ui/ds/transcript.luau" ] \
    || fail "$installer: failed publication deleted previous generation $prev_target"
  [ -f "$home_fail/.pacific/app/current/ui/ds/transcript.luau" ] \
    || fail "$installer: current symlink broken after ~/.local/bin/pacific failure"

  # 5b. Non-symlink $app_root/current is refused cleanly without removing it or leaving staged dirs.
  home_curdir="$WORK/$installer-curdir/home"
  mkdir -p "$home_curdir/.pacific/app/current"
  printf 'keep\n' >"$home_curdir/.pacific/app/current/sentinel"
  if [ "$installer" = "curl" ]; then
    if run_curl_from "$WORK/site" "$home_curdir" >"$WORK/curdir.log" 2>&1; then
      fail "$installer: expected failure when current is a real directory"
    fi
  else
    if run_tarball_from "$WORK/pkg/$PKG" "$home_curdir" >"$WORK/curdir.log" 2>&1; then
      fail "$installer: expected failure when current is a real directory"
    fi
  fi
  [ -f "$home_curdir/.pacific/app/current/sentinel" ] \
    || fail "$installer: non-symlink current directory was modified"
  [ -z "$(find "$home_curdir/.pacific/app/.releases" -mindepth 1 -maxdepth 1 2>/dev/null)" ] \
    || fail "$installer: left staged generation behind after current refusal"

  # 6. Legacy CLI-only package (no desktop markers) succeeds with --version only.
  home_cli="$WORK/$installer-cli/home"; mkdir -p "$home_cli"
  if [ "$installer" = "curl" ]; then
    run_curl_from "$WORK/legacy-site" "$home_cli" >"$WORK/cli.log" 2>&1 \
      || { cat "$WORK/cli.log" >&2; fail "$installer: legacy CLI-only package failed"; }
  else
    run_tarball_from "$WORK/legacy-pkg/$PKG" "$home_cli" >"$WORK/cli.log" 2>&1 \
      || { cat "$WORK/cli.log" >&2; fail "$installer: legacy CLI-only package failed"; }
  fi
  check_clean_app_root "$home_cli" "$installer-legacy-cli"

  # 6b. Pre-PR legacy desktop archive (ui/ + plugins-builtin/ + pacific-engine, no --verify-package)
  #     succeeds when complete and fails without modifying existing install when damaged.
  home_prepr="$WORK/$installer-prepr/home"; mkdir -p "$home_prepr"
  if [ "$installer" = "curl" ]; then
    run_curl_from "$WORK/prepr-site" "$home_prepr" >"$WORK/prepr.log" 2>&1 \
      || { cat "$WORK/prepr.log" >&2; fail "$installer: complete pre-PR desktop archive failed"; }
  else
    run_tarball_from "$WORK/prepr-pkg/$PKG" "$home_prepr" >"$WORK/prepr.log" 2>&1 \
      || { cat "$WORK/prepr.log" >&2; fail "$installer: complete pre-PR desktop archive failed"; }
  fi
  check_clean_app_root "$home_prepr" "$installer-prepr-ok"
  prepr_target="$(readlink "$home_prepr/.pacific/app/current")"
  if [ "$installer" = "curl" ]; then
    if run_curl_from "$WORK/prepr-bad-site" "$home_prepr" >"$WORK/prepr-bad.log" 2>&1; then
      fail "$installer: damaged pre-PR desktop archive unexpectedly succeeded"
    fi
  else
    if run_tarball_from "$WORK/prepr-bad-pkg/$PKG" "$home_prepr" >"$WORK/prepr-bad.log" 2>&1; then
      fail "$installer: damaged pre-PR desktop archive unexpectedly succeeded"
    fi
  fi
  [ "$(readlink "$home_prepr/.pacific/app/current")" = "$prepr_target" ] \
    || fail "$installer: damaged pre-PR desktop archive altered current symlink"
  if [ "$installer" = "curl" ]; then
    if run_curl_from "$WORK/prepr-broken-eng-site" "$home_prepr" >"$WORK/prepr-broken.log" 2>&1; then
      fail "$installer: pre-PR desktop archive with unstartable pacific-engine unexpectedly succeeded"
    fi
  else
    if run_tarball_from "$WORK/prepr-broken-eng-pkg/$PKG" "$home_prepr" >"$WORK/prepr-broken.log" 2>&1; then
      fail "$installer: pre-PR desktop archive with unstartable pacific-engine unexpectedly succeeded"
    fi
  fi
  [ "$(readlink "$home_prepr/.pacific/app/current")" = "$prepr_target" ] \
    || fail "$installer: pre-PR desktop archive with unstartable pacific-engine altered current symlink"
  check_clean_app_root "$home_prepr" "$installer-prepr-after-bad"

  # 6c. Missing flock fails cleanly before modifying an existing installation.
  home_noflock="$WORK/$installer-noflock/home"; mkdir -p "$home_noflock"
  run "$home_noflock"
  noflock_target="$(readlink "$home_noflock/.pacific/app/current")"
  if [ "$installer" = "curl" ]; then
    if env -i HOME="$home_noflock" USER=tester PATH="$WORK/no-flock-bin" TMPDIR="$WORK/tmp" \
      PACIFIC_BASE_URL="file://$WORK/site" sh "$ROOT/edge/src/install.sh" >"$WORK/noflock.log" 2>&1; then
      fail "$installer: installer unexpectedly succeeded without flock"
    fi
  else
    if env -i HOME="$home_noflock" USER=tester PATH="$WORK/no-flock-bin" TMPDIR="$WORK/tmp" \
      bash "$WORK/pkg/$PKG/install.sh" >"$WORK/noflock.log" 2>&1; then
      fail "$installer: installer unexpectedly succeeded without flock"
    fi
  fi
  [ "$(readlink "$home_noflock/.pacific/app/current")" = "$noflock_target" ] \
    || fail "$installer: missing-flock run modified existing installation"
  check_clean_app_root "$home_noflock" "$installer-noflock"

  # 6d. SIGTERM delivered right after mv -Tf replaces app/current (before published=1)
  #     must NOT delete the newly published live generation during EXIT cleanup.
  home_sig="$WORK/$installer-sigterm/home"; mkdir -p "$home_sig"
  run "$home_sig"
  sig_before="$(readlink "$home_sig/.pacific/app/current")"
  if [ "$installer" = "curl" ]; then
    if env -i HOME="$home_sig" USER=tester PATH="$WORK/sigterm-shim:$WORK/shim:/usr/bin:/bin" TMPDIR="$WORK/tmp" \
      PACIFIC_BASE_URL="file://$WORK/site" sh "$ROOT/edge/src/install.sh" >"$WORK/sig.log" 2>&1; then
      fail "$installer: SIGTERM test unexpectedly exited zero"
    fi
  else
    if env -i HOME="$home_sig" USER=tester PATH="$WORK/sigterm-shim:/usr/bin:/bin" TMPDIR="$WORK/tmp" \
      bash "$WORK/pkg/$PKG/install.sh" >"$WORK/sig.log" 2>&1; then
      fail "$installer: SIGTERM test unexpectedly exited zero"
    fi
  fi
  sig_after="$(readlink "$home_sig/.pacific/app/current")"
  [ "$sig_after" != "$sig_before" ] \
    || fail "$installer: SIGTERM shim did not trigger after current swap"
  [ -x "$home_sig/.pacific/app/current/pacific" ] \
    && [ -f "$home_sig/.pacific/app/current/ui/ds/transcript.luau" ] \
    && [ -x "$home_sig/.pacific/app/current/pacific-engine" ] \
    || fail "$installer: EXIT cleanup deleted the live published generation after SIGTERM ($sig_after)"

  if [ "$installer" = "tarball" ]; then
    # 7. Running install.sh directly from active current directory verifies in place.
    run_tarball_from "$home/.pacific/app/current" "$home" >"$WORK/inplace-ok.log" 2>&1 \
      || { cat "$WORK/inplace-ok.log" >&2; fail "tarball: in-place healthy install.sh failed"; }
    rm -f "$home/.pacific/app/current/ui/ds/transcript.luau"
    if run_tarball_from "$home/.pacific/app/current" "$home" >"$WORK/inplace-bad.log" 2>&1; then
      fail "tarball: in-place damaged install.sh unexpectedly succeeded"
    fi
  fi

  home="$WORK/$installer-b/home"; mkdir -p "$home"
  run "$home" XDG_DATA_HOME="$WORK/$installer-b/xdg"
  check "$home" "$WORK/$installer-b/xdg"
  [ ! -e "$home/.local/share/applications" ] || fail "$installer: wrote outside XDG_DATA_HOME"
  home="$WORK/$installer-c/home"; mkdir -p "$home"
  run "$home" XDG_DATA_HOME=relative/dir
  check "$home" "$home/.local/share"

  home="$WORK/$installer-d/h o\$me\"x%y"; mkdir -p "$home"
  run "$home"
  check "$home" "$home/.local/share"
  want="Exec=\"$WORK/$installer-d/"'h o\\$me\\"x%%y'"/.pacific/app/current/pacific\" %u"
  grep -qxF "$want" "$home/.local/share/applications/pacific.desktop" \
    || fail "$installer: Exec quoting: $(grep '^Exec=' "$home/.local/share/applications/pacific.desktop")"
  echo "ok: $installer installer"
done

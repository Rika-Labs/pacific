import { execFileSync } from "node:child_process";
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readlinkSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir, userInfo } from "node:os";
import { join } from "node:path";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import {
  BOAT_PRE_STOP_SCRIPT,
  BOATIGNORE_END,
  BOATIGNORE_START,
  CLOUD_BOOT_UNIT,
  CLOUD_INSTALL_SCRIPT,
  DEFAULT_PLAYBOOK_JSON,
  DEFAULT_PLAYBOOK_PATHS,
  MANAGED_BOATIGNORE_BLOCK,
  QUIESCE_ABORT_PARK_COMMAND,
  QUIESCE_PARK_COMMAND,
  REPAIR_ENGINE_SCRIPT,
  START_ENGINE_COMMAND,
  STOP_ENGINE_COMMAND,
  WAKE_OR_START_COMMAND,
  installCommand,
  isBranch,
  isSnapshotRepoUrl,
  type SessionEnv
} from "../../src/cloud/install-script";

const session = (enroll: string, edge = "https://edge.test", overrides: Partial<SessionEnv> = {}): SessionEnv => ({
  PACIFIC_RUNNER_ENROLL: enroll,
  PACIFIC_EDGE_URL: edge,
  PACIFIC_DEVICE_NAME: "Cloud session",
  PACIFIC_DEVICE_PLATFORM: "cloud",
  PACIFIC_CLOUD_ACCOUNT: "cloud-account-1",
  PACIFIC_CLOUD_CHAT: "thread-1",
  PACIFIC_CLOUD_REPO: "https://github.com/acme/app.git",
  PACIFIC_CLOUD_PATH: "/home/user/app",
  PACIFIC_CLOUD_BRANCH: "main",
  ...overrides
});

let root: string;

const stub = (bin: string, name: string, body: string) => {
  const path = join(bin, name);
  writeFileSync(path, `#!/bin/sh\n${body}\n`);
  chmodSync(path, 0o755);
};

const setup = () => {
  root = mkdtempSync(join(tmpdir(), "pacific-cloud-install-"));
  const bin = join(root, "bin");
  const home = join(root, "home");
  const units = join(root, "units");
  const release = join(root, "release");
  for (const dir of [bin, home, units, join(release, "pacific-1.2.3-linux-x86_64")]) mkdirSync(dir, { recursive: true });
  const fakePacific = join(release, "pacific-1.2.3-linux-x86_64", "pacific");
  writeFileSync(fakePacific, "#!/bin/sh\necho pacific 1.2.3\n");
  chmodSync(fakePacific, 0o755);
  writeFileSync(join(release, "pacific-1.2.3-linux-x86_64", "pacific-engine"), "#!/bin/sh\nexit 1\n");
  execFileSync("tar", ["-czf", join(release, "pacific.tar.gz"), "-C", release, "pacific-1.2.3-linux-x86_64"]);
  const log = join(root, "calls.log");
  writeFileSync(log, "");
  stub(bin, "curl", `echo "curl $*" >> "${log}"
out=""; url=""
while [ $# -gt 0 ]; do case "$1" in -o) out="$2"; shift 2;; -*) shift;; *) url="$1"; shift;; esac; done
case "$url" in
  */releases/latest.txt) echo "1.2.3" ;;
  */releases/pacific-1.2.3-linux-x86_64.tar.gz) cp "${join(release, "pacific.tar.gz")}" "$out" ;;
  *) exit 22 ;;
esac`);
  stub(bin, "sudo", `"$@"`);
  stub(bin, "systemctl", `echo "systemctl $*" >> "${log}"`);
  stub(bin, "sync", `echo "sync" >> "${log}"`);
  stub(bin, "flock", "exit 0");
  stub(bin, "uname", `[ "$1" = "-m" ] && echo x86_64 || /usr/bin/uname "$@"`);
  const script = join(root, "install.sh");
  writeFileSync(script, CLOUD_INSTALL_SCRIPT);
  const run = (enroll: string) =>
    execFileSync("sh", [script], {
      env: {
        PATH: `${bin}:/usr/bin:/bin`,
        ...session(enroll),
        PACIFIC_CLOUD_HOME: home,
        PACIFIC_CLOUD_UNIT_DIR: units
      },
      encoding: "utf8"
    });
  const calls = () => readFileSync(log, "utf8").trim().split("\n").filter(Boolean);
  const clearCalls = () => writeFileSync(log, "");
  return { home, units, run, calls, clearCalls };
};

beforeEach(() => {
  root = "";
});
afterEach(() => {
  if (root) rmSync(root, { recursive: true, force: true });
});

describe("cloud install script", { timeout: 60_000 }, () => {
  it("is ASCII (it travels base64-encoded via btoa) and carries its idempotency guards", () => {
    expect(/^[\x00-\x7f]*$/.test(CLOUD_INSTALL_SCRIPT)).toBe(true);
    for (const marker of ["#!/bin/sh", "set -eu", "umask 077", "flock 9", 'if [ -x "$dest/pacific" ]', "ln -sfn", "chmod 600", "cmp -s", "systemctl enable", "EnvironmentFile="]) {
      expect(CLOUD_INSTALL_SCRIPT).toContain(marker);
    }
  });

  it("installs once, converges on re-run, and restarts only on change", () => {
    const { home, units, run, calls, clearCalls } = setup();
    run("org.user.cloud-1.codeA");

    const data = join(home, ".pacific");
    expect(readlinkSync(join(data, "app", "current"))).toBe(join(data, "app", "1.2.3"));
    expect(existsSync(join(data, "app", "1.2.3", "pacific"))).toBe(true);
    expect(existsSync(join(data, "app", "1.2.3", "pacific-engine"))).toBe(true);
    expect(statSync(join(data, "repair-engine")).mode & 0o777).toBe(0o700);
    expect(readFileSync(join(data, "repair-engine"), "utf8")).toBe(REPAIR_ENGINE_SCRIPT);
    expect(readFileSync(join(units, "pacific-cloud.service.d", "repair-engine.conf"), "utf8")).toBe(
      `[Service]\nExecStartPre=-${join(data, "repair-engine")}\n`
    );
    expect(readFileSync(join(units, "pacific-cloud.service"), "utf8")).toContain("\nOOMPolicy=continue\n");
    expect(readFileSync(join(home, ".boatignore"), "utf8")).toBe(MANAGED_BOATIGNORE_BLOCK);
    expect(DEFAULT_PLAYBOOK_PATHS).toContain(".pacific/docs.sqlite3");
    expect(DEFAULT_PLAYBOOK_PATHS).toContain(".pacific/docs.sqlite3-wal");
    expect(DEFAULT_PLAYBOOK_PATHS).not.toContain(".pacific/docs.sqlite");
    expect(readFileSync(join(home, ".boat", "pre-stop"), "utf8")).toBe(BOAT_PRE_STOP_SCRIPT);
    expect(statSync(join(home, ".boat", "pre-stop")).mode & 0o777).toBe(0o755);
    expect(readFileSync(join(home, ".ascii", "playbook.json"), "utf8")).toBe(DEFAULT_PLAYBOOK_JSON);
    const envFile = join(data, "env");
    expect(statSync(envFile).mode & 0o777).toBe(0o600);
    expect(readFileSync(envFile, "utf8")).toBe(
      [
        "PACIFIC_RUNNER_ENROLL=org.user.cloud-1.codeA",
        "PACIFIC_EDGE_URL=https://edge.test",
        'PACIFIC_DEVICE_NAME="Cloud session"',
        "PACIFIC_DEVICE_PLATFORM=cloud",
        "PACIFIC_CLOUD_ACCOUNT=cloud-account-1",
        "PACIFIC_CLOUD_CHAT=thread-1",
        "PACIFIC_CLOUD_REPO=https://github.com/acme/app.git",
        "PACIFIC_CLOUD_PATH=/home/user/app",
        "PACIFIC_CLOUD_BRANCH=main",
        "PACIFIC_AUTO_UPDATE=1",
        `HOME=${home}`,
        ""
      ].join("\n")
    );
    const unit = readFileSync(join(units, "pacific-cloud.service"), "utf8");
    expect(statSync(join(units, "pacific-cloud.service")).mode & 0o777).toBe(0o644);
    expect(unit).toContain(`User=${userInfo().username}`);
    expect(unit).toContain(`WorkingDirectory=${home}`);
    expect(unit).toContain(`EnvironmentFile=${envFile}`);
    expect(unit).toContain(`ExecStart=${join(data, "app", "current", "pacific")} headless`);
    expect(unit).toContain("Restart=always");
    expect(unit).toContain("RestartPreventExitStatus=78");
    expect(unit).toContain("ExecStartPre=+/bin/sh -c 'tok=\"${PACIFIC_FORK_PENDING_SCRUB:-}\";");
    expect(unit).toContain(`.pacific-fork-scrubbed`);
    expect(unit).not.toContain("[Install]");
    expect(unit).not.toContain("WantedBy=multi-user.target");
    expect(calls().filter((c) => c.startsWith("curl"))).toHaveLength(2);
    expect(calls().find((c) => c.includes(".tar.gz"))).toMatch(/--retry 3 .*--speed-limit \d+ --speed-time \d+/);
    expect(calls()).toContain("systemctl restart pacific-cloud.service");

    clearCalls();
    writeFileSync(join(home, ".boatignore"), `my-custom-dir/\n${BOATIGNORE_START}\nold-managed/\n${BOATIGNORE_END}\nmy-footer/\n`);
    writeFileSync(join(home, ".ascii", "playbook.json"), '{"paths":["learned.file"]}\n');
    run("org.user.cloud-1.codeA");
    expect(readFileSync(join(home, ".boatignore"), "utf8")).toBe(`my-custom-dir/\nmy-footer/\n${MANAGED_BOATIGNORE_BLOCK}`);
    expect(readFileSync(join(home, ".ascii", "playbook.json"), "utf8")).toBe('{"paths":["learned.file"]}\n');
    expect(calls().filter((c) => c.startsWith("curl"))).toHaveLength(1);
    expect(calls()).toContain("systemctl start pacific-cloud.service");
    expect(calls()).not.toContain("systemctl restart pacific-cloud.service");
    expect(calls()).toContain("systemctl disable pacific-cloud.service");
    expect(calls()).toContain("systemctl enable pacific-cloud-boot.service");
    expect(calls()).not.toContain("systemctl enable pacific-cloud.service pacific-cloud-boot.service");
    expect(calls()).toContain("systemctl start pacific-cloud-boot.service");

    clearCalls();
    run("org.user.cloud-1.codeB");
    expect(readFileSync(envFile, "utf8")).toContain("PACIFIC_RUNNER_ENROLL=org.user.cloud-1.codeB\n");
    expect(statSync(envFile).mode & 0o777).toBe(0o600);
    expect(calls()).toContain("systemctl restart pacific-cloud.service");
  });

  it("downloads again a version installed without its pacific-engine", () => {
    const { home, run, calls, clearCalls } = setup();
    run("org.user.cloud-1.codeA");
    const engine = join(home, ".pacific", "app", "1.2.3", "pacific-engine");
    rmSync(engine);
    clearCalls();
    run("org.user.cloud-1.codeA");
    expect(existsSync(engine)).toBe(true);
    expect(calls().filter((c) => c.includes(".tar.gz"))).toHaveLength(1);
  });

  it("puts back a pacific-engine an update left out, and does nothing once it's there", () => {
    const { home, run, calls, clearCalls } = setup();
    run("org.user.cloud-1.codeA");
    const data = join(home, ".pacific");
    const engine = join(data, "app", "1.2.3", "pacific-engine");
    const repair = () =>
      execFileSync("sh", [join(data, "repair-engine")], {
        env: { PATH: `${join(root, "bin")}:/usr/bin:/bin`, PACIFIC_CLOUD_HOME: home, PACIFIC_EDGE_URL: "https://edge.test" },
        encoding: "utf8"
      });
    rmSync(engine);
    clearCalls();
    expect(repair()).toContain("put back pacific-engine for 1.2.3");
    expect(existsSync(engine)).toBe(true);
    expect(statSync(engine).mode & 0o111).not.toBe(0);
    expect(calls().filter((c) => c.includes("/releases/pacific-1.2.3-linux-x86_64.tar.gz"))).toHaveLength(1);
    clearCalls();
    repair();
    expect(calls().filter((c) => c.startsWith("curl"))).toHaveLength(0);
    rmSync(engine);
    writeFileSync(join(root, "bin", "curl"), "#!/bin/sh\nexit 22\n");
    chmodSync(join(root, "bin", "curl"), 0o755);
    expect(() => repair()).not.toThrow();
    expect(existsSync(engine)).toBe(false);
  });

  it("doesn't wait for the network to start the engine, and starts it on boot without being asked", () => {
    const { units, run } = setup();
    run("org.user.cloud-1.codeA");
    const unit = readFileSync(join(units, "pacific-cloud.service"), "utf8");
    expect(unit).not.toContain("network-online");
    expect(unit).toContain("RestartSec=1\n");
    expect(unit).toContain("StartLimitIntervalSec=0\n");
    const boot = readFileSync(join(units, "pacific-cloud-boot.service"), "utf8");
    expect(boot).toBe(CLOUD_BOOT_UNIT);
    expect(boot).toContain("RemainAfterExit=yes\n");
    expect(boot).toContain("PACIFIC_FORK_PENDING_SCRUB");
    expect(boot).toContain("/etc/systemd/system/.pacific-fork-scrubbed");
    expect(boot).toContain("/proc/1/environ");
    expect(boot).toContain("exec /bin/systemctl start --no-block pacific-cloud.service");
    expect(boot).toContain("WantedBy=multi-user.target\n");
  });

  it("blocks ExecStartPre on forked tokens until install writes the matching clearance marker", () => {
    const { home, units, run } = setup();
    run("org.user.cloud-1.codeA");
    const unit = readFileSync(join(units, "pacific-cloud.service"), "utf8");
    const match = unit.match(/ExecStartPre=\+\/bin\/sh -c '([^']+)'/);
    expect(match).not.toBeNull();
    // Simulate systemd unescaping \\ -> \ before passing to /bin/sh -c.
    const guardCmd = match![1].replace(/\\\\/g, "\\");
    // Unscrubbed fork token must exit 78.
    let code = 0;
    try {
      execFileSync("/bin/sh", ["-c", guardCmd], { env: { PATH: "/usr/bin:/bin", PACIFIC_FORK_PENDING_SCRUB: "cloud-child-g1" } });
    } catch (err) {
      code = (err as { status?: number }).status ?? -1;
    }
    expect(code).toBe(78);

    // Running install with that fork token writes the matching clearance marker so ExecStartPre exits 0.
    execFileSync("sh", [join(root, "install.sh")], {
      env: {
        PATH: `${join(root, "bin")}:/usr/bin:/bin`,
        ...session("org.user.cloud-child.codeChild"),
        PACIFIC_CLOUD_HOME: home,
        PACIFIC_CLOUD_UNIT_DIR: units,
        PACIFIC_FORK_PENDING_SCRUB: "cloud-child-g1"
      },
      encoding: "utf8"
    });
    expect(readFileSync(join(units, ".pacific-fork-scrubbed"), "utf8").trim()).toBe("cloud-child-g1");
    expect(() =>
      execFileSync("/bin/sh", ["-c", guardCmd], { env: { PATH: "/usr/bin:/bin", PACIFIC_FORK_PENDING_SCRUB: "cloud-child-g1" } })
    ).not.toThrow();

    // A grandchild fork with a new token is blocked again (exits 78).
    let grandchildCode = 0;
    try {
      execFileSync("/bin/sh", ["-c", guardCmd], { env: { PATH: "/usr/bin:/bin", PACIFIC_FORK_PENDING_SCRUB: "cloud-grandchild-g1" } });
    } catch (err) {
      grandchildCode = (err as { status?: number }).status ?? -1;
    }
    expect(grandchildCode).toBe(78);
  });

  describe("the sleep's stop command", () => {
    const stop = (env: Record<string, string>) =>
      execFileSync("sh", ["-c", STOP_ENGINE_COMMAND], {
        env: { PATH: `${join(root, "bin")}:/usr/bin:/bin`, ...env },
        encoding: "utf8"
      });

    it("stops the engine directly without unit rewriting, daemon-reload, or sync overhead", () => {
      const { units, run, calls, clearCalls } = setup();
      run("org.user.cloud-1.codeA");
      clearCalls();

      stop({ PACIFIC_CLOUD_UNIT_DIR: units });
      expect(calls()).toEqual(["systemctl stop pacific-cloud.service"]);
      expect(STOP_ENGINE_COMMAND).not.toContain("awk");
      expect(STOP_ENGINE_COMMAND).not.toContain("daemon-reload");
    });

    it("propagates the stop exit status", () => {
      const { units, calls, clearCalls } = setup();
      writeFileSync(join(root, "bin", "systemctl"), `#!/bin/sh\necho "systemctl $*" >> "${join(root, "calls.log")}"\ncase "$1" in stop) exit 3;; *) exit 0;; esac\n`);
      clearCalls();
      expect(() => stop({ PACIFIC_CLOUD_UNIT_DIR: units })).toThrow();
      expect(calls()).toEqual(["systemctl stop pacific-cloud.service"]);
    });
  });

  it("starts the engine on the hot path without repair overhead, and reloads once if needed", () => {
    const { home, units, calls, clearCalls } = setup();
    mkdirSync(join(home, ".pacific"), { recursive: true });
    const start = () =>
      execFileSync("sh", ["-c", START_ENGINE_COMMAND], {
        env: { PATH: `${join(root, "bin")}:/usr/bin:/bin`, PACIFIC_CLOUD_HOME: home, PACIFIC_CLOUD_UNIT_DIR: units },
        encoding: "utf8"
      });
    expect(START_ENGINE_COMMAND).not.toContain("base64 -d");
    expect(WAKE_OR_START_COMMAND).not.toContain("base64 -d");
    expect(WAKE_OR_START_COMMAND).toContain("wake");
    expect(QUIESCE_PARK_COMMAND).toContain("quiesce --park");
    expect(QUIESCE_ABORT_PARK_COMMAND).toContain("wake --abort-sleep");
    expect(QUIESCE_ABORT_PARK_COMMAND).not.toContain("|| true");
    expect(QUIESCE_ABORT_PARK_COMMAND).toContain("then true; else");

    clearCalls();
    start();
    expect(calls()).toEqual(["systemctl start --no-block pacific-cloud.service"]);
    expect(existsSync(join(home, ".pacific", "repair-engine"))).toBe(false);

    writeFileSync(
      join(root, "bin", "systemctl"),
      `#!/bin/sh\necho "systemctl $*" >> "${join(root, "calls.log")}"\ncase "$1" in\n  daemon-reload) touch "${join(root, "reloaded")}";;\n  start) [ -f "${join(root, "reloaded")}" ] || exit 5;;\nesac\n`
    );
    clearCalls();
    start();
    expect(calls()).toEqual([
      "systemctl start --no-block pacific-cloud.service",
      "systemctl daemon-reload",
      "systemctl start --no-block pacific-cloud.service"
    ]);
  });

  it("builds a quote-safe command and refuses values that could break out", () => {
    const command = installCommand(
      session("org_1.user_1.cloud-abc.Zm9v-_x", "https://edge.pacific.rikalabs.sh", {
        PACIFIC_CLOUD_SNAPSHOT_SHA: "abc1234deadbeef",
        PACIFIC_CLOUD_HANDOFF_EPOCH: "42"
      })
    );
    expect(command).toContain("PACIFIC_RUNNER_ENROLL='org_1.user_1.cloud-abc.Zm9v-_x'");
    expect(command).toContain("PACIFIC_EDGE_URL='https://edge.pacific.rikalabs.sh'");
    expect(command).toContain("PACIFIC_CLOUD_REPO='https://github.com/acme/app.git'");
    expect(command).toContain("PACIFIC_CLOUD_SNAPSHOT_SHA='abc1234deadbeef'");
    expect(command).toContain("PACIFIC_CLOUD_HANDOFF_EPOCH='42'");
    expect(() => installCommand(session("org.user.dev.co'de", "https://edge.pacific.rikalabs.sh"))).toThrow();
    expect(() => installCommand(session("org.user.dev.code", "https://edge.pacific.rikalabs.sh/x'; rm -rf /"))).toThrow();
    expect(() => installCommand(session("org.user.dev.code", "https://edge.test", { PACIFIC_CLOUD_REPO: "https://github.com/a/b'; id" }))).toThrow();
    expect(() => installCommand(session("org.user.dev.code", "https://edge.test", { PACIFIC_CLOUD_PATH: "/home/user/../../etc" }))).toThrow();
    expect(() => installCommand(session("org.user.dev.code", "https://edge.test", { PACIFIC_CLOUD_BRANCH: "main; reboot" }))).toThrow();
    expect(() => installCommand(session("org.user.dev.code", "https://edge.test", { PACIFIC_CLOUD_SNAPSHOT_SHA: "bad;sha" }))).toThrow();
    expect(() => installCommand(session("org.user.dev.code", "https://edge.test", { PACIFIC_CLOUD_HANDOFF_EPOCH: "not-a-num" }))).toThrow();
  });

  it("runs end to end through the command wrapper", () => {
    const { home, units } = setup();
    const command = installCommand(session("org.user.cloud-1.codeC"));
    execFileSync("sh", ["-c", command], {
      env: {
        PATH: `${join(root, "bin")}:/usr/bin:/bin`,
        PACIFIC_CLOUD_HOME: home,
        PACIFIC_CLOUD_UNIT_DIR: units
      },
      encoding: "utf8"
    });
    expect(readFileSync(join(home, ".pacific", "env"), "utf8")).toContain("PACIFIC_RUNNER_ENROLL=org.user.cloud-1.codeC\n");
  });

  it("rejects dangerous git branch names and non-GitHub/SSRF snapshot cloneUrls", () => {
    expect(isBranch("main")).toBe(true);
    expect(isBranch("feat/cloud-v2")).toBe(true);
    expect(isBranch("-evil")).toBe(false);
    expect(isBranch("/main")).toBe(false);
    expect(isBranch("main/")).toBe(false);
    expect(isBranch("feat//x")).toBe(false);
    expect(isBranch("refs/heads/main.lock")).toBe(false);
    expect(isBranch("a..b")).toBe(false);

    expect(isSnapshotRepoUrl("https://github.com/acme/app.git")).toBe(true);
    expect(isSnapshotRepoUrl("https://github.com/acme/app")).toBe(true);
    expect(isSnapshotRepoUrl("https://localhost/acme/app.git")).toBe(false);
    expect(isSnapshotRepoUrl("https://127.0.0.1/acme/app.git")).toBe(false);
    expect(isSnapshotRepoUrl("https://169.254.169.254/latest/meta-data")).toBe(false);
    expect(isSnapshotRepoUrl("https://10.0.0.1/acme/app.git")).toBe(false);
    expect(isSnapshotRepoUrl("https://2130706433/acme/app.git")).toBe(false);
    expect(isSnapshotRepoUrl("https://[::1]/acme/app.git")).toBe(false);
    expect(isSnapshotRepoUrl("https://evil.example/acme/app.git")).toBe(false);
    expect(isSnapshotRepoUrl("http://github.com/acme/app.git")).toBe(false);
    expect(isSnapshotRepoUrl("https://user:pass@github.com/acme/app.git")).toBe(false);
    expect(isSnapshotRepoUrl("https://github.com/acme/app.git/extra")).toBe(false);
  });
});

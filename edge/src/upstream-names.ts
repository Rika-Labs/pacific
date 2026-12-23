/**
 * The names from before Pacific was Pacific. Cloud machines made then keep their folder
 * (`~/.zeron`), service and engine for as long as they live: what talks to them takes both names.
 * Once none is left, this file and its uses can go.
 */

/** `x-zeron-…` headers from an engine of then, read as today's. */
export const withTodaysHeaders = (request: Request): Request => {
  const old = [...request.headers].filter(([name]) => name.startsWith("x-zeron-"));
  if (old.length === 0) return request;
  const headers = new Headers(request.headers);
  for (const [name, value] of old) {
    const today = name.replace("x-zeron-", "x-pacific-");
    if (!headers.has(today)) headers.set(today, value);
    headers.delete(name);
  }
  return new Request(request, { headers });
};

export const OLD_DEVICE_LINK_PREFIX = "zeron-device-link:v1:";
export const OLD_PLUGIN_KEY_PREFIX = "zeron-plugin-key:v1:";
/** What an engine of then signs, for what one signs today. */
export const oldSigned = (message: string): string => message.replace(/^pacific-/, "zeron-");
export const OLD_RUNNER_ISSUER = "zeron-edge";
export const OLD_BLOB_PREFIX = "ZERON-BLOB-V1\n";
export const OLD_MCP_ONLY_FIELD = "zeronMcpOnly";
export const OLD_CALLER_DEVICE_HEADER = "x-zeron-caller-device";
export const OLD_PREVIEW_OWNED = "zeronOwned";

const UNIT = "zeron-cloud.service";
const ON_OLD_MACHINE = `[ -f "\${PACIFIC_CLOUD_UNIT_DIR:-/etc/systemd/system}/${UNIT}" ]`;

const either = (old: string, today: string): string => `if ${ON_OLD_MACHINE}; then ${old}; else ${today}; fi`;

export const startOnEither = (today: string): string => either(`sudo systemctl start --no-block ${UNIT}`, today);
export const restartOnEither = (today: string): string => either(`sudo systemctl restart ${UNIT}`, today);
export const stopOnEither = (today: string): string =>
  either(`sudo systemctl stop ${UNIT}; s=$?; sync; exit $s`, today);
export const quiesceOnEither = (today: string): string =>
  either(`"$HOME/.zeron/app/current/zeron" quiesce`, today);
/** An install retried on a machine that already runs: its own engine is the one to start. */
export const installOnEither = (today: string): string => either(`sudo systemctl start ${UNIT}`, today);

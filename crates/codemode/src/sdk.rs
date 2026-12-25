/// All host operations exposed through the sandboxed `pacific` JS SDK.
pub const SUPPORTED_OPS: &[&str] = &[
    "spaces.discover",
    "threads.find",
    "threads.get",
    "threads.read",
    "threads.spawn",
    "threads.spawnMany",
    "threads.collect",
    "threads.send",
    "threads.verify",
    "threads.progressNote",
    "threads.startDrafts",
    "board.post",
    "board.read",
    "board.claim",
    "board.release",
    "board.vote",
    "board.tally",
    "artifacts.read",
    "artifacts.write",
    "artifacts.patch",
    "artifacts.list",
    "artifacts.copy",
    "inbox.read",
    "inbox.count",
    "memory.list",
    "memory.search",
    "memory.upsert",
    "memory.delete",
    "mcp.servers",
    "mcp.search",
    "mcp.schema",
    "mcp.call",
    "tool.call",
];

/// Returns `true` if `op` is in the SDK allowlist.
pub fn is_supported_op(op: &str) -> bool {
    SUPPORTED_OPS.contains(&op)
}

/// JavaScript bootstrap installing `pacific`, `tools`, and bounded `console` onto `globalThis`.
///
/// Relies on private host functions injected beforehand:
/// - `__pacific_invoke(op, argsJson) -> Promise<string>` (JSON `{ok, valueJson?, error?}`)
/// - `__pacific_log(level, text) -> void`
/// - `__pacific_wf_lookup(key, inputJson) -> string` (JSON `{hit, valueJson?, inputSha256}`)
/// - `__pacific_wf_store(key, inputSha256, valueJson) -> void`
pub fn bootstrap_js() -> &'static str {
    r#"(function () {
  "use strict";
  const _invoke = globalThis.__pacific_invoke;
  const _log = globalThis.__pacific_log;
  const _wfLookup = globalThis.__pacific_wf_lookup;
  const _wfStore = globalThis.__pacific_wf_store;

  delete globalThis.__pacific_invoke;
  delete globalThis.__pacific_log;
  delete globalThis.__pacific_wf_lookup;
  delete globalThis.__pacific_wf_store;

  const _jsonParse = JSON.parse;
  const _jsonStringify = JSON.stringify;
  const _Error = Error;
  const _TypeError = TypeError;
  const _Promise = Promise;
  const _promiseThen = Promise.prototype.then;
  const _objectCreate = Object.create;
  const _objectDefineProperty = Object.defineProperty;
  const _objectAssign = Object.assign;
  const _objectFreeze = Object.freeze;
  const _hasOwn = Object.prototype.hasOwnProperty;
  const _arrayIsArray = Array.isArray;

  function _toJson(v) {
    if (v === undefined) return "null";
    const s = _jsonStringify(v);
    return s === undefined ? "null" : s;
  }

  function _formatArg(arg) {
    if (typeof arg === "string") return arg;
    if (arg === undefined) return "undefined";
    if (arg === null) return "null";
    if (arg instanceof _Error) return arg.stack || (arg.name + ": " + arg.message);
    if (typeof arg === "bigint") return arg.toString();
    try {
      const s = _jsonStringify(arg);
      return s === undefined ? String(arg) : s;
    } catch (_e) {
      return String(arg);
    }
  }

  function _emitLog(level, args) {
    const parts = [];
    for (let i = 0; i < args.length; i++) {
      parts.push(_formatArg(args[i]));
    }
    _log(level, parts.join(" "));
  }

  const _console = _objectCreate(null);
  _console.log = function () { _emitLog("log", arguments); };
  _console.info = function () { _emitLog("log", arguments); };
  _console.warn = function () { _emitLog("warn", arguments); };
  _console.error = function () { _emitLog("error", arguments); };
  _console.debug = function () { _emitLog("log", arguments); };
  _objectFreeze(_console);

  _objectDefineProperty(globalThis, "console", {
    value: _console,
    writable: false,
    configurable: false,
    enumerable: true,
  });

  const _hostErrors = new WeakMap();
  const _wmGet = WeakMap.prototype.get.bind(_hostErrors);
  const _wmSet = WeakMap.prototype.set.bind(_hostErrors);

  function _own(obj, key) {
    return obj !== null && obj !== undefined && _hasOwn.call(obj, key);
  }

  function _nullObj(props) {
    const o = _objectCreate(null);
    if (props) _objectAssign(o, props);
    return o;
  }

  function callHost(op, args) {
    return new _Promise((resolve, reject) => {
      _promiseThen.call(
        _invoke(op, _toJson(args)),
        (envelopeJson) => {
          try {
            const envelope = _jsonParse(envelopeJson);
            if (!_own(envelope, "ok") || envelope.ok !== true) {
              const msg = (_own(envelope, "error") && envelope.error) || ("Host call failed: " + op);
              const err = new _Error(msg);
              err.op = op;
              if (
                _own(envelope, "hostError") &&
                envelope.hostError === true &&
                _own(envelope, "hostErrorToken") &&
                typeof envelope.hostErrorToken === "string"
              ) {
                const info = _objectCreate(null);
                info.token = envelope.hostErrorToken;
                _wmSet(err, info);
              }
              reject(err);
              return;
            }
            if (!_own(envelope, "valueJson") || envelope.valueJson === undefined || envelope.valueJson === null) {
              resolve(null);
              return;
            }
            resolve(_jsonParse(envelope.valueJson));
          } catch (e) {
            reject(e);
          }
        },
        reject
      );
    });
  }

  function mergeId(idOrObj, opts) {
    if (idOrObj && typeof idOrObj === "object" && !_arrayIsArray(idOrObj)) {
      return _nullObj(idOrObj);
    }
    const o = _nullObj();
    o.id = idOrObj;
    if (opts) _objectAssign(o, opts);
    return o;
  }

  function mergeKey(keyOrObj, opts) {
    if (keyOrObj && typeof keyOrObj === "object" && !_arrayIsArray(keyOrObj)) {
      return _nullObj(keyOrObj);
    }
    const o = _nullObj();
    o.key = keyOrObj;
    if (opts) _objectAssign(o, opts);
    return o;
  }

  const spaces = _objectCreate(null);
  spaces.discover = (args) => callHost("spaces.discover", args || _objectCreate(null));
  _objectFreeze(spaces);

  const threads = _objectCreate(null);
  threads.find = (args) => callHost("threads.find", args || _objectCreate(null));
  threads.get = (idOrObj) => callHost("threads.get", mergeId(idOrObj));
  threads.read = (idOrObj, opts) => callHost("threads.read", mergeId(idOrObj, opts));
  threads.spawn = (spec) => callHost("threads.spawn", spec || _objectCreate(null));
  threads.spawnMany = (specsOrObj, opts) => {
    if (_arrayIsArray(specsOrObj)) {
      const o = _nullObj();
      o.specs = specsOrObj;
      if (opts) _objectAssign(o, opts);
      return callHost("threads.spawnMany", o);
    }
    return callHost("threads.spawnMany", specsOrObj || _objectCreate(null));
  };
  threads.collect = (idsOrObj, opts) => {
    if (_arrayIsArray(idsOrObj)) {
      const o = _nullObj();
      o.ids = idsOrObj;
      if (opts) _objectAssign(o, opts);
      return callHost("threads.collect", o);
    }
    if (typeof idsOrObj === "string") {
      const o = _nullObj();
      o.ids = [idsOrObj];
      if (opts) _objectAssign(o, opts);
      return callHost("threads.collect", o);
    }
    return callHost("threads.collect", idsOrObj || _objectCreate(null));
  };
  threads.send = (idOrObj, text, opts) => {
    if (idOrObj && typeof idOrObj === "object" && !_arrayIsArray(idOrObj)) {
      return callHost("threads.send", _nullObj(idOrObj));
    }
    const o = _nullObj();
    o.id = idOrObj;
    o.text = text;
    if (opts) _objectAssign(o, opts);
    return callHost("threads.send", o);
  };
  threads.verify = (idOrObj, opts) => callHost("threads.verify", mergeId(idOrObj, opts));
  threads.progressNote = (messageOrObj, opts) => {
    if (messageOrObj && typeof messageOrObj === "object" && !_arrayIsArray(messageOrObj)) {
      return callHost("threads.progressNote", _nullObj(messageOrObj));
    }
    const o = _nullObj();
    o.message = messageOrObj;
    if (opts) _objectAssign(o, opts);
    return callHost("threads.progressNote", o);
  };
  threads.startDrafts = (idsOrObj) => {
    if (_arrayIsArray(idsOrObj)) {
      const o = _nullObj();
      o.ids = idsOrObj;
      return callHost("threads.startDrafts", o);
    }
    return callHost("threads.startDrafts", idsOrObj || _objectCreate(null));
  };
  _objectFreeze(threads);

  const board = _objectCreate(null);
  board.post = (topicOrObj, message, opts) => {
    if (topicOrObj && typeof topicOrObj === "object" && !_arrayIsArray(topicOrObj)) {
      return callHost("board.post", _nullObj(topicOrObj));
    }
    const o = _nullObj();
    o.topic = topicOrObj;
    o.message = message;
    if (opts) _objectAssign(o, opts);
    return callHost("board.post", o);
  };
  board.read = (args) => callHost("board.read", args || _objectCreate(null));
  board.claim = (keyOrObj, opts) => callHost("board.claim", mergeKey(keyOrObj, opts));
  board.release = (keyOrObj) => callHost("board.release", mergeKey(keyOrObj));
  board.vote = (args) => callHost("board.vote", args || _objectCreate(null));
  board.tally = (proposalIdOrObj, opts) => {
    if (proposalIdOrObj && typeof proposalIdOrObj === "object" && !_arrayIsArray(proposalIdOrObj)) {
      return callHost("board.tally", _nullObj(proposalIdOrObj));
    }
    const o = _nullObj();
    o.proposalId = proposalIdOrObj;
    if (opts) _objectAssign(o, opts);
    return callHost("board.tally", o);
  };
  _objectFreeze(board);

  const artifacts = _objectCreate(null);
  artifacts.read = (pathOrObj, opts) => {
    if (pathOrObj && typeof pathOrObj === "object" && !_arrayIsArray(pathOrObj)) {
      return callHost("artifacts.read", _nullObj(pathOrObj));
    }
    const o = _nullObj();
    o.path = pathOrObj;
    if (opts) _objectAssign(o, opts);
    return callHost("artifacts.read", o);
  };
  artifacts.write = (pathOrObj, content, opts) => {
    if (pathOrObj && typeof pathOrObj === "object" && !_arrayIsArray(pathOrObj)) {
      return callHost("artifacts.write", _nullObj(pathOrObj));
    }
    const o = _nullObj();
    o.path = pathOrObj;
    o.content = content;
    if (opts) _objectAssign(o, opts);
    return callHost("artifacts.write", o);
  };
  artifacts.patch = (args) => callHost("artifacts.patch", args || _objectCreate(null));
  artifacts.list = (args) => callHost("artifacts.list", args || _objectCreate(null));
  artifacts.copy = (args) => callHost("artifacts.copy", args || _objectCreate(null));
  _objectFreeze(artifacts);

  const inbox = _objectCreate(null);
  inbox.read = (args) => callHost("inbox.read", args || _objectCreate(null));
  inbox.count = (args) => callHost("inbox.count", args || _objectCreate(null));
  _objectFreeze(inbox);

  const memory = _objectCreate(null);
  memory.list = (args) => callHost("memory.list", args || _objectCreate(null));
  memory.search = (queryOrObj, opts) => {
    if (queryOrObj && typeof queryOrObj === "object" && !_arrayIsArray(queryOrObj)) {
      return callHost("memory.search", _nullObj(queryOrObj));
    }
    const o = _nullObj();
    o.query = queryOrObj;
    if (opts) _objectAssign(o, opts);
    return callHost("memory.search", o);
  };
  memory.upsert = (args) => callHost("memory.upsert", args || _objectCreate(null));
  memory.delete = (idOrObj) => callHost("memory.delete", mergeId(idOrObj));
  _objectFreeze(memory);

  const mcp = _objectCreate(null);
  mcp.servers = (args) => callHost("mcp.servers", args || _objectCreate(null));
  mcp.search = (queryOrObj, opts) => {
    if (queryOrObj && typeof queryOrObj === "object" && !_arrayIsArray(queryOrObj)) {
      return callHost("mcp.search", _nullObj(queryOrObj));
    }
    const o = _nullObj();
    o.query = queryOrObj;
    if (opts) _objectAssign(o, opts);
    return callHost("mcp.search", o);
  };
  mcp.schema = (serverOrObj, tool) => {
    if (serverOrObj && typeof serverOrObj === "object" && !_arrayIsArray(serverOrObj)) {
      return callHost("mcp.schema", _nullObj(serverOrObj));
    }
    const o = _nullObj();
    o.server = serverOrObj;
    o.tool = tool;
    return callHost("mcp.schema", o);
  };
  mcp.call = (serverOrObj, tool, args) => {
    if (serverOrObj && typeof serverOrObj === "object" && !_arrayIsArray(serverOrObj)) {
      return callHost("mcp.call", _nullObj(serverOrObj));
    }
    const o = _nullObj();
    o.server = serverOrObj;
    o.tool = tool;
    o.args = args || _objectCreate(null);
    return callHost("mcp.call", o);
  };
  _objectFreeze(mcp);

  const tool = _objectCreate(null);
  tool.call = (nameOrObj, args) => {
    if (nameOrObj && typeof nameOrObj === "object" && !_arrayIsArray(nameOrObj)) {
      return callHost("tool.call", _nullObj(nameOrObj));
    }
    const o = _nullObj();
    o.name = nameOrObj;
    o.args = args || _objectCreate(null);
    return callHost("tool.call", o);
  };
  _objectFreeze(tool);

  const workflow = _objectCreate(null);
  workflow.step = async (key, input, asyncFn) => {
    if (typeof key !== "string" || key.length === 0) {
      throw new _TypeError("pacific.workflow.step requires a non-empty string key");
    }
    if (typeof asyncFn !== "function") {
      throw new _TypeError("pacific.workflow.step requires a callback function as its 3rd argument");
    }
    const lookup = _jsonParse(_wfLookup(key, _toJson(input)));
    if (_own(lookup, "error") && lookup.error) {
      throw new _Error(lookup.error);
    }
    if (_own(lookup, "hit") && lookup.hit) {
      return _jsonParse(lookup.valueJson);
    }
    const result = await asyncFn(input);
    const storeRes = _jsonParse(_wfStore(key, lookup.inputSha256, _toJson(result)));
    if (_own(storeRes, "error") && storeRes.error) {
      throw new _Error(storeRes.error);
    }
    return result === undefined ? null : result;
  };
  _objectFreeze(workflow);

  const pacific = _objectCreate(null);
  pacific.spaces = spaces;
  pacific.threads = threads;
  pacific.board = board;
  pacific.artifacts = artifacts;
  pacific.inbox = inbox;
  pacific.memory = memory;
  pacific.mcp = mcp;
  pacific.tool = tool;
  pacific.workflow = workflow;

  // The CLI's tool names, for agents who know those: the call each makes, the argument a bare
  // string stands for, and the arguments the call has another name for.
  const _cli = {
    discover_spaces: ["spaces.discover", "query"],
    find_threads: ["threads.find", "query", { q: "query" }],
    get_thread: ["threads.get", "id", { thread: "id", chat: "id" }],
    read_thread: ["threads.read", "id", { thread: "id", chat: "id" }],
    create_thread: ["threads.spawn", "prompt"],
    create_threads: ["threads.spawnMany", null, { requests: "specs" }],
    send_message: ["threads.send", "id", { thread: "id", chat: "id", message: "text" }],
    verify_thread: ["threads.verify", "id", { thread: "id", chat: "id" }],
    progress_note: ["threads.progressNote", "message"],
    start_draft_threads: ["threads.startDrafts", null, { threadIds: "ids", chatIds: "ids" }],
    board_post: ["board.post", "topic"],
    board_read: ["board.read", "topic"],
    board_claim: ["board.claim", "key"],
    board_release: ["board.release", "key"],
    board_vote: ["board.vote", null],
    board_tally: ["board.tally", "proposalId"],
    artifact_read: ["artifacts.read", "path"],
    artifact_write: ["artifacts.write", "path"],
    artifact_patch: ["artifacts.patch", null],
    artifact_list: ["artifacts.list", "prefix"],
    artifact_copy: ["artifacts.copy", null],
    inbox_read: ["inbox.read", null],
    inbox_count: ["inbox.count", null],
    memory_list: ["memory.list", null],
    memory_search: ["memory.search", "query"],
    memory_upsert: ["memory.upsert", null],
    memory_delete: ["memory.delete", "id"],
    mcp_call: ["mcp.call", null, { arguments: "args" }],
  };
  const _keys = Object.keys;
  const _snake = /_([a-z])/g;

  function _camel(args, renames) {
    const o = _nullObj();
    for (const key of _keys(args)) {
      const name = key.replace(_snake, (_, c) => c.toUpperCase());
      o[renames && _own(renames, name) ? renames[name] : name] = args[key];
    }
    return o;
  }

  for (const name of _keys(_cli)) {
    const [op, main, renames] = _cli[name];
    pacific[name] = (first, second) => {
      let args = first;
      if (typeof first === "string" && main) {
        args = _nullObj(second && typeof second === "object" ? second : null);
        args[main] = first;
        if (op === "threads.send" && typeof second === "string") args.text = second;
      }
      const sent = _camel(args || {}, renames);
      if (_arrayIsArray(sent.specs)) sent.specs = sent.specs.map((spec) => _camel(spec || {}));
      return callHost(op, sent);
    };
    _objectFreeze(pacific[name]);
  }

  // A name that doesn't exist says what does, in place of "not a function".
  const _calls = [];
  for (const group of _keys(pacific)) {
    if (typeof pacific[group] === "function") _calls.push(group);
    else for (const method of _keys(pacific[group])) _calls.push(group + "." + method);
  }
  const _words = (name) => name.replace(/([A-Z])/g, "_$1").toLowerCase().split(/[_.]/)
    .map((w) => w.replace(/s$/, "")).filter((w) => w);
  function _guard(target, prefix) {
    return new Proxy(target, _nullObj({
      get(t, key) {
        if (typeof key !== "string" || key in t) return t[key];
        if (key === "then" || key === "toJSON" || key === "constructor" || key === "toString" || key === "valueOf") {
          return undefined;
        }
        const asked = _words(prefix + key);
        const near = _calls
          .map((name) => [name, _words(name).filter((w) => asked.includes(w)).length])
          .filter((pair) => pair[1] > 0)
          .sort((a, b) => b[1] - a[1])
          .slice(0, 3)
          .map((pair) => "pacific." + pair[0]);
        throw new _TypeError(
          "pacific." + prefix + key + " does not exist. " +
          (near.length ? "Did you mean " + near.join(" or ") + "?" : "There is: " + _keys(pacific).join(", ") + ".")
        );
      },
    }));
  }
  for (const group of _keys(pacific)) {
    if (typeof pacific[group] === "object") pacific[group] = _guard(pacific[group], group + ".");
  }
  _objectFreeze(pacific);
  const _pacific = _guard(pacific, "");

  _objectDefineProperty(globalThis, "pacific", {
    value: _pacific,
    writable: false,
    configurable: false,
    enumerable: true,
  });
  _objectDefineProperty(globalThis, "tools", {
    value: _pacific,
    writable: false,
    configurable: false,
    enumerable: true,
  });

  // Returned directly to the Rust host (never exposed on globalThis) so user code
  // cannot forge host-originated errors; Rust resolves the token against SharedState.
  return function _lookupHostError(val) {
    if (val && (typeof val === "object" || typeof val === "function")) {
      const info = _wmGet(val);
      if (info && typeof info.token === "string") {
        return info.token;
      }
    }
    return null;
  };
})();
"#
}

/// Compact TypeScript declarations for the `pacific` Code Mode SDK (~450 tokens).
///
/// Intended to be embedded directly in LLM prompts alongside `pacific_exec`.
pub fn sdk_type_definitions() -> &'static str {
    r#"declare const pacific: {
  spaces: {
    discover(args?: { query?: string; device?: string; includeWorktrees?: boolean }): Promise<{ spaces: Array<{ id: string; name: string; path: string; deviceId: string; activeThreadCount: number; totalThreadCount: number }> }>;
  };
  threads: {
    find(args?: { query?: string; file?: string; tree?: string; status?: string; limit?: number }): Promise<{ hits: Array<{ chatId: string; threadId?: string; title?: string; status: string; labels: string[]; depth: number; matchSnippet?: string; missingWords?: string[] }> }>;
    get(id: string | { id: string }): Promise<any>;
    read(id: string | { id: string; [k: string]: any }, opts?: { mode?: "compact" | "slice" | "search" | "extract"; question?: string; pattern?: string; start?: number; limit?: number }): Promise<any>;
    spawn(spec: { prompt: string; title?: string; harness?: string; model?: string; isolation?: "shared" | "worktree" | "cloud"; stackedOn?: string; draft?: boolean; wake?: "each" | "any" | "all" | "tree" }): Promise<any>;
    spawnMany(specs: any[] | { specs: any[]; maxConcurrency?: number }, opts?: any): Promise<any>;
    collect(ids?: string[] | string | { ids?: string[]; timeoutMs?: number; waitAny?: boolean }, opts?: any): Promise<any>;
    send(id: string | { id: string; text: string; [k: string]: any }, text?: string, opts?: { delivery?: "steer" | "followup" | "inject"; noReply?: boolean; peer?: boolean }): Promise<any>;
    verify(id: string | { id: string; [k: string]: any }, opts?: { spec?: string; harness?: string; model?: string }): Promise<any>;
    progressNote(message: string | { message: string; [k: string]: any }): Promise<any>;
    startDrafts(ids: string[] | { ids: string[] }): Promise<any>;
  };
  board: {
    post(topic: string | { topic: string; message: string; [k: string]: any }, message?: string, opts?: { key?: string; metadata?: any }): Promise<any>;
    read(args?: { topic?: string; sinceSeq?: number; limit?: number }): Promise<{ posts: Array<{ seq: number; topic: string; body: string; authorChatId: string }>; claims: Array<{ key: string; ownerChatId: string; writeScopes: string[] }>; nextSeq: number }>;
    claim(key: string | { key: string; [k: string]: any }, opts?: { ttlS?: number; writeScopes?: string[]; blockedBy?: string[]; note?: string }): Promise<any>;
    release(key: string | { key: string }): Promise<any>;
    vote(args: { proposalId: string; choice: string; rationale?: string }): Promise<any>;
    tally(proposalId: string | { proposalId: string; quorum?: number }, opts?: any): Promise<any>;
  };
  artifacts: {
    read(path: string | { path: string; [k: string]: any }, opts?: { offset?: number; limit?: number }): Promise<{ path: string; content: string; revision: number; totalLines: number }>;
    write(path: string | { path: string; content: string; [k: string]: any }, content?: string, opts?: { expectedRevision?: number }): Promise<{ path: string; revision: number }>;
    patch(args: { path: string; target: string; replacement: string; expectedRevision?: number }): Promise<{ path: string; revision: number }>;
    list(args?: { prefix?: string }): Promise<{ artifacts: Array<{ path: string; revision: number; bytes: number }> }>;
    copy(args: { from: string; to: string; scopeId?: string }): Promise<any>;
  };
  inbox: {
    read(args?: { sender?: string; class?: string; sinceMs?: number; limit?: number }): Promise<any>;
    count(args?: { sender?: string; class?: string }): Promise<any>;
  };
  memory: {
    list(args?: { scope?: string }): Promise<any>;
    search(query: string | { query: string; [k: string]: any }, opts?: { scope?: string; limit?: number }): Promise<any>;
    upsert(args: { path?: string; key?: string; content: string; kind?: string; scope?: string; scopeId?: string; title?: string; metadata?: any }): Promise<any>;
    delete(id: string | { id: string }): Promise<any>;
  };
  mcp: {
    servers(args?: any): Promise<any>;
    search(query: string | { query: string; [k: string]: any }, opts?: { server?: string; limit?: number }): Promise<any>;
    schema(server: string | { server: string; tool: string }, tool?: string): Promise<any>;
    call(server: string | { server: string; tool: string; args?: any }, tool?: string, args?: any): Promise<any>;
  };
  tool: {
    call(name: string | { name: string; args?: any }, args?: any): Promise<any>;
  };
  workflow: {
    step<T>(key: string, input: any, fn: (input: any) => Promise<T> | T): Promise<T>;
  };
};
// Tools also work under their CLI names and arguments: pacific.find_threads({ query }), pacific.read_thread({ thread, question }), pacific.create_thread({ prompt }).
declare const tools: typeof pacific;
declare const console: { log(...a: any[]): void; warn(...a: any[]): void; error(...a: any[]): void; };
"#
}

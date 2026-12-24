globalThis.centerOf = ({ frame: { x, y, w, h } }) => ({
  x: Math.round(x + w / 2),
  y: Math.round(y + h / 2),
});

globalThis.screenSize = (reading) => ({
  width: Number(reading?.screen?.width || reading?.width) || 390,
  height: Number(reading?.screen?.height || reading?.height) || 844,
});

// ifa script globals. Evaluated once per run, before the user's code; it gets
// the four native hooks as arguments so none of them is reachable by name,
// and the phone globals to make as JSON (registry::script_globals).
(function (sendRaw, addLog, setOutput, wait, globals) {
  'use strict';
  const root = globalThis;

  const isMap = (v) => v !== null && typeof v === 'object' && !Array.isArray(v);
  const copy = (v) => (isMap(v) ? Object.assign({}, v) : {});
  const asText = (v) => (typeof v === 'string' ? v : String(JSON.stringify(v)));

  function call(cmd, args) {
    const answer = JSON.parse(sendRaw(cmd, JSON.stringify(args)));
    if (isMap(answer) && answer.ok === true) {
      return answer;
    }
    const info = isMap(answer) && isMap(answer.error) ? answer.error : {};
    const text = typeof info.message === 'string' && info.message !== '' ? info.message : 'the call failed';
    const failure = new Error(text);
    failure.name = 'IfaError';
    failure.cmd = cmd;
    failure.code = info.code;
    failure.outcome = isMap(answer) ? answer.outcome : undefined;
    failure.hint = info.hint;
    failure.result = answer;
    throw failure;
  }

  const withKey = (opts, key, value) => {
    const out = copy(opts);
    out[key] = value;
    return out;
  };
  const shaped = (key) => (how, opts) =>
    typeof how === 'string' ? withKey(opts, key, how) : Object.assign(copy(opts), copy(how));

  // How a global turns its arguments into a call (registry::Shape).
  const makers = {
    opts: (cmd) => (opts) => call(cmd, copy(opts)),
    first: (cmd, key) => (x, opts) => call(cmd, withKey(opts, key, x)),
    firstText: (cmd, key) => (x, opts) => call(cmd, withKey(opts, key, String(x))),
    merged: (cmd, key) => {
      const args = shaped(key);
      return (how, opts) => call(cmd, args(how, opts));
    },
    noArgs: (cmd) => () => call(cmd, {}),
    value: (cmd) => (spec) => call(cmd, copy(spec)).value,
  };
  // The globals that send a call, from the command table: [global, call, maker, key].
  for (const [name, cmd, maker, key] of JSON.parse(globals)) {
    root[name] = makers[maker](cmd, key);
  }

  root.sleep = (ms) => {
    let n = Number(ms);
    if (Number.isNaN(n)) n = 0;
    wait(Math.min(600000, Math.max(0, n)));
  };
  const log = (...parts) => {
    addLog(parts.map(asText).join(' '));
  };
  root.log = log;
  root.output = (key, value) => {
    const text = value === undefined ? 'null' : JSON.stringify(value);
    setOutput(String(key), text === undefined ? 'null' : text);
  };
  root.console = { log, info: log, warn: log, error: log };

  for (const name of ['require', 'process', 'fetch', 'XMLHttpRequest', 'std', 'os', 'Deno', 'Bun', 'WebSocket',
    'setTimeout', 'importScripts', 'Worker']) {
    delete root[name];
  }
});

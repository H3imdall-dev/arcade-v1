// In a browser, an error from the arcade keeps its code and `starting`, as in the app: the window asks again by itself
// for proofs_wait and asks where words come from for paths_unknown.
//   node crates/arcade-desktop/tests/web_errors.js
const fs = require("fs"), path = require("path"), vm = require("vm"), assert = require("assert");
const src = fs.readFileSync(path.join(__dirname, "..", "dist", "common.js"), "utf8");
const from = src.indexOf("const WEB_WINDOWS = "), to = src.indexOf("// Element builder");
assert(from >= 0 && to > from);

let status, body, sent;
const env = { webKey: () => "k", btoa, setTimeout, clearTimeout, Error,
  fetch: async (url, o) => { sent = JSON.parse(o.body); return { status, json: async () => JSON.parse(body) }; } };
vm.runInNewContext("const invoke = webInvoke;\n" + src.slice(from, to) + "\n;globalThis.api = api;", env);
const fails = async (st, answer) => {
  status = st; body = typeof answer === "string" ? answer : JSON.stringify(answer);
  const e = await env.api("tag.claim", { tag: "zucchini" }).then(() => null, (x) => x);
  assert(e, "it fails");
  return [e.message, e.code, e.starting];
};
const rpc = (message, data) => ({ jsonrpc: "2.0", id: 1, error: { code: -32000, message, ...(data ? { data } : {}) } });

(async () => {
  // A command's error (arcaded http.rs): the code is in error.data.code, not the JSON-RPC number.
  for (const code of ["proofs_wait", "paths_unknown", "error"])
    assert.deepStrictEqual(await fails(200, rpc(`${code}: why`, { code })), [`${code}: why`, code, false]);
  assert.deepStrictEqual(await fails(200, rpc("the ARCADE service is starting", { code: "starting" })), ["the ARCADE service is starting", "starting", true]);
  assert.deepStrictEqual(await fails(200, rpc("parse error")), ["parse error", undefined, false]);
  // While arcaded starts or stops (api.rs starting_reply, stopping_reply): 503 in the socket's own shape.
  const own = (state) => ({ ok: false, error: `the arcade service is ${state}`, [state]: true, state, code: state, retry_after_s: 5 });
  assert.deepStrictEqual(await fails(503, own("starting")), ["the arcade service is starting", "starting", true]);
  assert.deepStrictEqual(await fails(503, own("stopping")), ["the arcade service is stopping", "stopping", false]);
  assert.deepStrictEqual(await fails(500, "<html>"), ["the arcade answered 500", undefined, false]);
  // An answer is passed on as before.
  status = 200; body = JSON.stringify({ jsonrpc: "2.0", id: 1, result: { ok: 1 } });
  assert.strictEqual((await env.api("tag.claim", { tag: "zucchini" })).ok, 1);
  assert.deepStrictEqual([sent.method, sent.params], ["tag.claim", { tag: "zucchini" }]);
  console.log("ok");
})().catch((e) => { console.error(e); process.exit(1); });

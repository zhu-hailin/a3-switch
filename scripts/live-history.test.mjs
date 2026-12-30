import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { createServer } from "node:http";
import { createInterface } from "node:readline";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { counts, fixture, printable, totals, verify } from "./live-history.mjs";

test("independent questions and reproducible synthetic prefix", () => {
  const pair = "11223344,aabbccdd";
  const { prompts } = fixture(pair);
  assert.deepEqual(prompts, fixture(pair).prompts);
  for (const code of pair.split(",")) {
    assert(prompts[0].includes(code));
    assert(!prompts.slice(1).join("").includes(code));
  }
  assert.throws(() => fixture("11223344,11223344"));
});

test("missing, zero and confirmed read use distinct denominators", () => {
  const api = counts({ input_tokens: 4, cache_read_input_tokens: 5, cache_creation_input_tokens: 1 });
  assert.equal(api.total, 10);
  const unknown = counts({ input_tokens: 99 });
  const zero = counts({ input_tokens: 10, cache_read_input_tokens: 0 });
  const all = totals([api, zero, unknown].map(api => ({ ok: true, api })));
  assert.deepEqual([all.observable, all.writesKnown, all.requestHitRate, all.tokenHitRate], [2, 1, 0.5, 0.25]);
  assert.equal(all.credit, null);
  assert.equal(totals([{ ok: true, api: unknown }]).read, null);
});

const send = { account: "u", session: "s", model: "deepseek-v4.1-flash-1214", effort: "low",
  refs: 4, messages: 1, input: "tool_results" };
test("summary redaction keeps diagnostics but drops correlation tags", () => {
  const row = { status: 403, failure: ["4011", "U002"], attempts: [{ ...send }] };
  const output = JSON.stringify(printable(row));
  assert(!output.includes('"account"') && !output.includes('"session"'));
  assert(output.includes("4011") && output.includes("tool_results"));
  assert.equal(row.attempts[0].account, "u");
  assert.equal(row.attempts[0].session, "s");
});

const path = { attempts: [send], resume: true, group: "tool", messages: 3 };
const absent = { observed: false, total: null, output: null, read: null, write: null };

test("reject replay, unexpected path, wrong input kind or inconsistent trace", () => {
  const row = { ...path, api: counts(), trace: counts(), cumulative: [absent] };
  verify(row);
  for (const bad of [{ attempts: [] }, { attempts: [send, send] }, { resume: false },
    { cumulative: [{ missing_history: true }, absent] }, { trace: { ...counts(), read: 0 } },
    ...[{ input: "user_message" }, { messages: 3 }, { refs: 0 }].map(change => ({ attempts: [{ ...send, ...change }] }))]) {
    assert.throws(() => verify({ ...row, ...bad }));
  }
});

test("raw stream and bill must independently match the returned sources, including null and zero", () => {
  const stream = { input: 100, output: 5, read: 70, write: null };
  const billing = { input: 120, output: 6, read: 0, write: 3 };
  const api = counts({input_tokens: 117, output_tokens: 6, cache_read_input_tokens: 0, cache_creation_input_tokens: 3});
  const row = { ...path, api, trace: { ...api },
    cumulative: [{ ...absent, observed: true, total: 40 }, { observed: true, total: 100, output: 5, read: 70, write: null }],
    bill: { total: 120, output: 6, read: 0, write: 3, credit: null } };
  verify(row, { stream, billing });
  for (const bad of [undefined, { stream, billing: null }, { stream: { ...stream, write: 0 }, billing },
    { stream: { ...stream, read: 0 }, billing }, { stream, billing: { ...billing, read: null } },
    { stream, billing: { ...billing, output: 5 } }, { stream, billing: { ...billing, input: 100 } }]) {
    assert.throws(() => verify(row, bad), /trae_usage_sources/);
  }
});

test("only an unobserved output may use the Anthropic zero placeholder", () => {
  const row = () => ({ ...path, api: counts({output_tokens: 0}), trace: counts(), cumulative: [absent] });
  const pending = row();
  verify(pending);
  assert.equal(pending.api.output, null);
  assert.equal(pending.outputPlaceholder, true);
  const creditOnly = { ...row(), bill: { ...absent, credit: 0.01 } };
  creditOnly.api.credit = creditOnly.trace.credit = 0.01;
  verify(creditOnly, { stream: null, billing: { input: null, output: null, read: null, write: null } });
  assert.equal(creditOnly.api.output, null);
  const observed = { ...row(), cumulative: [{ ...absent, observed: true, output: 0 }] };
  const raw = { stream: { input: null, output: 0, read: null, write: null }, billing: null };
  assert.throws(() => verify(observed, raw), /output/);
  observed.trace.output = 0;
  verify(observed, raw);
  assert.equal(observed.api.output, 0);
  assert.throws(() => verify({ ...row(), api: counts({output_tokens: 1}) }), /output/);
});

// Exercise the same subprocess/pipe handshake used by Rust without supplier
// credentials or a connection to any service beyond these loopback fixtures.
async function simulate(t, mode, { disabled = false, mutate } = {}) {
  const targets = [], data = [], ids = new Map(), requests = [];
  for (const slot of [0, 1, 2]) {
    const snapshots = new Set();
    let n = 0;
    const server = createServer(async (req, res) => {
      let body = "";
      for await (const chunk of req) body += chunk;
      const { messages: m, tools, model, reasoning_effort } = JSON.parse(body);
      const id = req.headers["x-session-id"];
      requests.push({ slot, id, body });
      if (!ids.has(id)) ids.set(id, ids.size + 1);
      const resume = m.length > 1 && snapshots.has(id) && !disabled;
      snapshots.add(id);
      const budget = mode === "reminder";
      const call = tools && m.length === (budget ? 2 : 1);
      const lastInput = m.at(budget ? -2 : -1);
      const toolReply = lastInput.content?.[0]?.type === "tool_result";
      const codes = m[0].content.match(/[a-f0-9]{8}/g);
      const content = call ? { type: "tool_use", id: "mock", name: "lookup", input: { item: "book" } } :
        { type: "text", text: toolReply ? lastInput.content[0].content.slice(-8) : budget ? codes[0] :
          m.length === 1 ? "4" : codes[(m.length - 3) / 2] };
      const send = { type: "send", account: "mock", session: ids.get(id), model: model.split("（")[0],
        effort: reasoning_effort, refs: resume ? 2 : 0, messages: resume ? (budget ? 2 : 1) : m.length,
        input: toolReply && resume ? "tool_results" : "user_message" };
      const stream = { input: 9, output: 1, read: 7, write: null };
      const billing = { ...stream, read: 0 };
      const usage = { input_tokens: 9, output_tokens: 1, cache_read_input_tokens: 0,
        trae_usage_sources: { stream, billing } };
      data[slot] = { events: [send,
        { type: "stream", observed: true, total: 9, output: 1, read: 7, write: null },
        { type: "bill", total: 9, output: 1, read: 0, write: null, credit: null }],
        trace: { n: ++n, ...counts(usage) } };
      if (mode === "raw") data[slot].events = [];
      if (requests.length === 3) mutate?.({ send, content, usage });
      res.end(JSON.stringify({ content: [content], stop_reason: call ? "tool_use" : "end_turn", usage }));
    });
    server.listen(0, "127.0.0.1");
    await once(server, "listening");
    t.after(() => { server.close(); server.closeAllConnections(); });
    targets.push("127.0.0.1:" + server.address().port);
  }
  const child = spawn(process.execPath, [fileURLToPath(new URL("./live-history.mjs", import.meta.url))], {
    env: { A3_TEST_ADDR: targets[0], A3_COLD_ADDRS: targets.slice(1).join(","), A3_TEST_KEY: "local",
      A3_HISTORY_CODES: "11223344,aabbccdd", A3_HISTORY_MODE: mode, SystemRoot: process.env.SystemRoot },
    timeout: 10_000,
  });
  createInterface({ input: child.stdout }).on("line", slot => child.stdin.write(JSON.stringify(data[slot]) + "\n"));
  let stderr = "";
  child.stderr.on("data", chunk => { stderr += chunk; });
  const [exit] = await once(child, "close");
  const rows = stderr.split(/\r?\n/).filter(s => s.startsWith("SUMMARY ")).map(s => JSON.parse(s.slice(8)));
  assert(!stderr.includes("11223344") && !stderr.includes("aabbccdd"));
  return { exit, rows, stderr, requests };
}

for (const mode of ["paired", "cross"]) {
  test(mode + " asserts actual delivery on each loopback instance", async t => {
    const { exit, rows, stderr } = await simulate(t, mode);
    assert.equal(exit, 0, stderr);
    const paths = rows.map(r => r.group + r.turn + (r.attempts[0].refs ? "+" : "-"));
    const text = mode === "paired" ? ["A1-", "A2+", "A2-", "A3-", "A3+"] :
      ["A1-", "B1-", "A2+", "B2-", "A3-", "B3+"];
    assert.deepEqual(paths, [...text, "tool1-", "tool2+"]);
  });
}

test("reminder sends a tool result then a user question with updated budgets", async t => {
  const { exit, rows, stderr } = await simulate(t, "reminder");
  assert.equal(exit, 0, stderr);
  assert.deepEqual(rows.map(r => [r.turn, r.attempts[0].input, r.attempts[0].messages]),
    [[1, "user_message", 2], [2, "tool_results", 2], [3, "user_message", 2]]);
});

test("raw checks one explicitly selected route", async t => {
  const { exit, requests, stderr } = await simulate(t, "raw");
  assert.equal(exit, 0, stderr);
  assert.equal(requests.length, 1);
  assert.equal(JSON.parse(requests[0].body).trae_channel, "raw");
});

test("correct answers with history disabled stop at first missed resume", async t => {
  const { exit, rows, stderr } = await simulate(t, "paired", { disabled: true });
  assert.equal(exit, 1, stderr);
  assert.equal(rows.length, 2);
  assert.match(stderr, /历史引用数量与预期路径不符/);
});

test("prefix sends four single-turn requests on one route, changing only the first ASCII byte", async t => {
  const { exit, rows, stderr, requests } = await simulate(t, "prefix");
  assert.equal(exit, 0, stderr);
  assert.deepEqual(rows.map(r => r.condition), ["original", "repeat", "changed", "restored"]);
  assert(rows.every(r => r.group === "prefix" && r.turn === 1 && r.ok && !r.resume && r.attempts[0].refs === 0));
  assert.equal(requests.length, 4);
  const [first, repeat, changed, restored] = requests;
  assert(first.id && requests.every(r => r.id === first.id && r.slot === 0));
  assert(first.body === repeat.body && first.body === restored.body);
  const { messages, tools } = JSON.parse(first.body);
  assert.equal(tools, undefined);
  assert.deepEqual(messages, [{ role: "user", content: fixture("11223344,aabbccdd").prompts[0] }]);
  assert.equal(Buffer.byteLength(first.body), Buffer.byteLength(changed.body));
  assert(changed.body !== first.body && changed.body === first.body.replace("Text exercise.", "text exercise."));
  const totals = stderr.split(/\r?\n/).filter(s => s.startsWith("TOTAL "));
  assert.equal(totals.length, 1);
  assert.match(totals[0], /^TOTAL all /);
  assert.equal(JSON.parse(totals[0].slice(10)).passed, 4);
});

test("prefix stops on history, session, source or answer drift", async t => {
  for (const [mutate, expected] of [
    [({ send }) => { send.refs = 1; }, /历史引用数量/],
    [({ send }) => { send.session = 2; }, /上游会话发生变化/],
    [({ usage }) => { usage.trae_usage_sources.stream.read = 0; }, /trae_usage_sources/],
    [({ content }) => { content.text = "5"; }, /答案或工具回执错误/],
  ]) {
    const { exit, rows, stderr } = await simulate(t, "prefix", { mutate });
    assert.equal(exit, 1, stderr);
    assert.match(stderr, expected);
    assert.equal(rows.length, 3);
  }
});

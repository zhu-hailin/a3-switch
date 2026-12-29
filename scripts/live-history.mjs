// Invoked by release_regression::live_trae_history. --fixture is always offline.
import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { createInterface } from "node:readline";
import { pathToFileURL } from "node:url";
import { isDeepStrictEqual } from "node:util";

const model = "deepseek-v4.1-flash-1214";
const randomCode = () => randomUUID().slice(0, 8);

export function fixture(pair) {
  const codes = pair?.split(",") ?? [randomCode(), randomCode()];
  assert(codes.length === 2 && codes.every(s => /^[a-f0-9]{8}$/.test(s)) &&
    codes[0] !== codes[1], "A3_HISTORY_CODES 需要两个不同的 8 位小写十六进制值，用逗号分隔");
  const prompts = [
    "Text exercise. Serial A is " + codes[0] + ". Serial B is " + codes[1] +
      ". Here is the filler: " + "neutral sample word ".repeat(500) +
      ". What is 2+2? Answer only 4. Do not use tools.",
    "Give the original serial A only. Do not use tools.",
    "Give the original serial B only. Do not use tools.",
  ];
  return { codes, prompts };
}

// Use one instance for both paths of a conversation only when it must retain
// the previous answer. In cross mode B3 resumes the *full* B2, on instance 1.
async function compare(ask, mode, pair) {
  if (mode === "prefix") {
    // Stay on one explicit session, without appending the previous answer.
    // The condition is local telemetry only and never enters the request.
    const session = randomUUID();
    const original = fixture(pair).prompts[0];
    const changed = original.replace(/^T/, "t");
    assert(changed !== original, "首字节变化未生效");
    for (const condition of ["original", "repeat", "changed", "restored"]) {
      const content = condition === "changed" ? changed : original;
      await ask({ group: "prefix", condition, session, messages: [{ role: "user", content }] }, 0, false, "4");
    }
    return;
  }
  assert(["paired", "cross"].includes(mode), "A3_HISTORY_MODE 应为 paired、cross 或 prefix");
  const make = (group, pair) => ({
    group, session: randomUUID(), messages: [], ...fixture(pair),
  });
  const a = make("A", pair);
  const b = make("B");
  async function turn(group, paths) {
    const { prompts, codes, messages } = group;
    const i = messages.length / 2;
    messages.push({ role: "user", content: prompts[i] });
    let first;
    for (const [slot, resume] of paths) {
      const { text } = await ask(group, slot, resume, i ? codes[i - 1] : "4");
      first ??= text;
    }
    messages.push({ role: "assistant", content: first });
  }
  await turn(a, [[0, false]]);
  if (mode === "paired") {
    await turn(a, [[0, true], [1, false]]);
    await turn(a, [[2, false], [0, true]]);
  } else {
    await turn(b, [[0, false]]);
    await turn(a, [[0, true]]);
    await turn(b, [[1, false]]);
    await turn(a, [[2, false]]);
    await turn(b, [[1, true]]);
  }

  const group = {
    group: "tool", session: randomUUID(),
    tools: [{ name: "lookup", description: "Get the receipt code",
      input_schema: {type: "object", properties: {item: {type: "string"}}, required: ["item"]} }],
    messages: [{role: "user", content: "Call lookup once with item book. After receiving the result reply only with its receipt code."}],
  };
  const { text, call } = await ask(group, 0, false);
  const receipt = randomCode();
  group.messages.push({role: "assistant", content: [...(text ? [{type: "text", text}] : []), call]},
    {role: "user", content: [{type: "tool_result", tool_use_id: call.id, content: "Receipt code: " + receipt}]});
  await ask(group, 0, true, receipt);
}

export function counts(usage = {}) {
  const read = usage.cache_read_input_tokens ?? null;
  const write = usage.cache_creation_input_tokens ?? null;
  const input = usage.input_tokens ?? null;
  // The client receives disjoint buckets. Keep absent counters null.
  const total = input == null ? null : input + (read ?? 0) + (write ?? 0);
  return { total, output: usage.output_tokens ?? null, read, write, credit: usage.credit ?? null };
}

export function verify(row, returnedSources) {
  const { attempts, cumulative, trace, api, resume, group, messages } = row;
  assert(attempts.length === 1, "未使用原生 v5 或发生了上游重试");
  const send = attempts[0];
  assert(send.model === model && send.effort === "low", "实际模型或思考档位不匹配");
  assert(send.account && send.session, "缺少账号或会话观测");
  assert(cumulative.length && !cumulative.some(r => r.missing_history), "没有完成原生轮或发生 missing_history 回退");
  assert(Number.isInteger(send.refs) && (resume ? send.refs > 0 : send.refs === 0),
    "历史引用数量与预期路径不符");
  assert.equal(send.messages, resume ? 1 : messages, "实际发送消息数不匹配");
  assert.equal(send.input, resume && group === "tool" ? "tool_results" : "user_message", "输入类型不匹配");
  assert(trace, "没有对应轨迹");
  // Each subround sample is already cumulative. Do not add them a second time.
  const last = cumulative.at(-1);
  const raw = sample => sample ? {
    input: sample.total, output: sample.output, read: sample.read, write: sample.write,
  } : null;
  const stream = raw(last.observed ? last : null), billing = raw(row.bill);
  const expected = stream || billing ? { stream, billing } : undefined;
  // Avoid printing arbitrary upstream data even when this assertion fails.
  assert(isDeepStrictEqual(returnedSources, expected), "trae_usage_sources 与原始流或账单不匹配");
  assert.equal(api.credit, row.bill?.credit ?? null, "API 与账单积分不匹配");
  // Anthropic requires output_tokens. A placeholder must not turn a missing
  // observation into a confirmed zero, or hide a genuine source discrepancy.
  if (api.output === 0 && trace.output === null && stream?.output == null && billing?.output == null) {
    row.outputPlaceholder = true;
    api.output = null;
  }
  for (const k of Object.keys(api)) assert.equal(api[k], trace[k], "API 与轨迹字段不匹配 " + k);
}

export function totals(rows) {
  const ok = rows.filter(r => r.ok);
  const known = ok.filter(r => r.api.read != null);
  const hit = known.filter(r => r.api.read > 0);
  const paired = known.filter(r => r.api.total != null);
  const sum = (items, key) => items.length ? items.reduce((n, r) => n + r.api[key], 0) : null;
  const read = sum(paired, "read"), input = sum(paired, "total");
  const writes = ok.filter(r => r.api.write != null);
  const billed = rows.filter(r => r.bill?.credit != null);
  return { attempts: rows.length, passed: ok.length, observable: known.length, hits: hit.length,
    requestHitRate: known.length ? hit.length / known.length : null,
    paired: paired.length, read, input, tokenHitRate: input ? read / input : null,
    writesKnown: writes.length, write: sum(writes, "write"), billsKnown: billed.length,
    credit: billed.length ? billed.reduce((n, r) => n + r.bill.credit, 0) : null };
}

async function live() {
  const { A3_TEST_ADDR: addr, A3_COLD_ADDRS: cold, A3_TEST_KEY: key,
    A3_HISTORY_MODE: mode = "paired", A3_HISTORY_CODES: pair } = process.env;
  const targets = [addr, ...(cold?.split(",") ?? [])];
  assert(key && targets.length === 3 && new Set(targets).size === 3 &&
    targets.every(t => /^127\.0\.0\.1:\d+$/.test(t)), "请从 Rust 调试测试启动");
  const pipe = createInterface({ input: process.stdin });
  const lines = pipe[Symbol.asyncIterator]();
  const rows = [], sessions = new Map(), previous = new Map(), traces = new Map();
  const started = Date.now();
  async function ask({ group, condition, session, messages, tools }, slot, resume, expected) {
    const now = Date.now();
    const row = { group, condition, turn: (messages.length + 1) / 2, slot, messages: messages.length,
      resume, startMs: now - started, gapMs: previous.has(group) ? now - previous.get(group) : null };
    rows.push(row);
    try {
      const response = await fetch("http://" + targets[slot] + "/v1/messages", {
        method: "POST", headers: { "x-api-key": key, "content-type": "application/json", "x-session-id": session },
        body: JSON.stringify({ model: model + "（Trae）", stream: false, messages, tools, max_tokens: 512, reasoning_effort: "low" }),
        redirect: "error", signal: AbortSignal.timeout(90000),
      });
      row.status = response.status;
      const x = response.ok ? await response.json() : {};
      process.stdout.write(slot + "\n");
      const { events, trace } = JSON.parse((await lines.next()).value);
      const select = type => events.filter(e => e.type === type);
      Object.assign(row, { attempts: select("send"), cumulative: select("stream"),
        bill: select("bill").at(-1) ?? null, trace, api: counts(x.usage), finish: x.stop_reason });
      assert(response.ok, "HTTP " + response.status);
      verify(row, x.usage?.trae_usage_sources);
      assert(trace.n > (traces.get(slot) ?? 0), "轨迹不是本轮新记录");
      traces.set(slot, trace.n);
      const send = row.attempts[0];
      assert(send.account === rows[0].attempts[0].account, "实验中途切换账号");
      if (!sessions.has(group)) {
        assert(![...sessions.values()].includes(send.session), "不同会话使用了同一上游标识");
        sessions.set(group, send.session);
      }
      assert(sessions.get(group) === send.session, "上游会话发生变化");
      const calls = x.content.filter(p => p.type === "tool_use");
      const wantTool = group === "tool" && !resume;
      assert(calls.length === Number(wantTool) && x.stop_reason === (wantTool ? "tool_use" : "end_turn"),
        "工具调用次数或结束原因不符");
      const call = calls[0], text = x.content.filter(p => p.type === "text").map(p => p.text).join("");
      if (wantTool) {
        assert(call?.id && call.name === "lookup" && call.input?.item === "book", "调用或参数不匹配");
      } else {
        assert(text.trim() === expected, "答案或工具回执错误，或包含额外内容");
      }
      row.ok = true;
      return { text, call };
    } finally {
      previous.set(group, Date.now());
      console.error("SUMMARY", JSON.stringify(row));
    }
  }
  try {
    await compare(ask, mode, pair);
  } finally {
    pipe.close();
    process.stdin.pause();
    for (const [name, filter] of Object.entries({
      full: r => r.group !== "tool" && r.turn > 1 && !r.resume,
      resumed: r => r.group !== "tool" && r.resume,
      all: () => true,
    })) {
      if (mode !== "prefix" || name === "all") {
        console.error("TOTAL", name, JSON.stringify(totals(rows.filter(filter))));
      }
    }
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  if (process.argv.includes("--fixture")) {
    const { codes, prompts } = fixture(process.env.A3_HISTORY_CODES);
    console.log("A3_HISTORY_CODES=" + codes.join(","));
    for (const prompt of prompts) console.log(prompt);
  } else {
    await live();
  }
}

// node --test tests/modelOrder.test.mjs (Node 24)
import assert from "node:assert/strict";
import test from "node:test";
import { sortModels } from "../src/modelOrder.ts";

const row = (id, provider = "trae", cacheRecommended = true) => ({ id, provider, cacheRecommended });

for (const expected of [
  ["deepseek-4.1flash", "deepseek-v4pro"],
  ["deepseek-v4.1-flash", "deepseek-v4.1-flash-1214", "deepseek-v4-pro", "deepseek-v3-2-volc"],
  ["kimi-k3.2-flash", "kimi-k3.1-pro", "kimi-k3", "kimi-k2.8-preview"],
  ["kimi-k3.2-flash", "kimi-k3-1", "kimi-k3"],
  ["glm-5.10", "glm-5.4", "glm-5.3-flash", "glm-5.2"],
  ["doubao-seed-2.2-turbo", "Doubao-Seed-2.1-Turbo", "Doubao-Seed-Code"],
  ["qwen4-max", "qwen3.8-max"],
  ["minimax-m4", "minimax-m3.1-flash", "minimax-m3"],
  ["step-5", "step-5-preview", "step-3.7-flash"],
]) {
  test(expected.join(" > "), () => {
    const input = expected.map(id => row(id)).reverse();
    assert.deepEqual(sortModels(input).map(m => m.id), expected);
    assert.equal(input[0].id, expected.at(-1));
  });
}

test("recommendations first, same model grouped across providers", () => {
  const a = row("kimi-k3");
  const b = row("kimi-k3", "workbuddy");
  const c = row("kimi-k4", "trae", false);
  assert.deepEqual(sortModels([c, b, a]), [a, b, c]);
});

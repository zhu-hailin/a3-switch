// Started by release_regression.rs against a fresh build on an ephemeral port.
import assert from "node:assert/strict";
import { randomInt, randomUUID } from "node:crypto";
import { crc32, deflateSync } from "node:zlib";

const { A3_TEST_ADDR: addr, A3_TEST_KEY: key } = process.env;
assert(/^127\.0\.0\.1:\d+$/.test(addr) && key, "请使用 npm run test:release");
const base = "http://" + addr + "/v1/";
const headers = { Authorization: "Bearer " + key, "Content-Type": "application/json" };

async function request(path, body) {
  const res = await fetch(base + path, {
    headers, method: body ? "POST" : "GET", redirect: "error",
    body: JSON.stringify(body), signal: AbortSignal.timeout(120_000),
  });
  assert(res.ok, path + " HTTP " + res.status);
  if (!body?.stream) return res.json();
  assert.match(res.headers.get("content-type") || "", /text\/event-stream/);
  const frames = (await res.text()).split(/\r?\n\r?\n/).flatMap(frame => {
    const data = frame.split(/\r?\n/).filter(l => l.startsWith("data:")).map(l => l.slice(5).trim()).join("\n");
    if (!data) return [];
    return [data === "[DONE]" ? data : JSON.parse(data)];
  });
  assert(!frames.some(f => f.error || f.type === "error"), "上游流式错误");
  if (path === "chat/completions") {
    assert.equal(frames.at(-1), "[DONE]");
    const last = frames.findLast(f => f.choices?.[0]?.finish_reason);
    const reason = last?.choices[0].finish_reason ?? "missing";
    assert.equal(reason, "stop", "结束原因 " + reason + "，输出 Token " + (last?.usage?.completion_tokens ?? "未知"));
    return frames.map(f => f.choices?.[0]?.delta?.content || "").join("");
  }
  assert.equal(frames[0]?.type, "message_start");
  assert.equal(frames.at(-1)?.type, "message_stop");
  assert(frames.some(f => f.delta?.stop_reason === "tool_use"), "工具调用未正常结束");
  const starts = frames.filter(f => f.content_block?.type === "tool_use");
  assert.equal(starts.length, 1, "应恰好调用一次工具");
  const { index, content_block: call } = starts[0];
  assert(call.id && call.name === "update_plan", "工具标识错误");
  const parts = frames.filter(f => f.index === index && f.delta?.type === "input_json_delta");
  assert(parts.length && frames.some(f => f.index === index && f.type === "content_block_stop"));
  return { ...call, input: JSON.parse(parts.map(f => f.delta.partial_json).join("")) };
}

// White borders keep the two cards visually distinct on tiled vision inputs.
function png(rgb) {
  function u32(n) {
    const b = Buffer.alloc(4);
    b.writeUInt32BE(n);
    return b;
  }
  function chunk(type, data) {
    const bytes = Buffer.concat([Buffer.from(type), data]);
    return Buffer.concat([u32(data.length), bytes, u32(crc32(bytes))]);
  }
  const side = 256;
  const pixels = Buffer.alloc(side * (1 + side * 3), 255);
  for (let y = 0; y < side; y++) {
    const start = y * (1 + side * 3);
    pixels[start] = 0;
    if (y >= 24 && y < side - 24) {
      pixels.fill(Buffer.from(rgb), start + 1 + 24 * 3, start + 1 + (side - 24) * 3);
    }
  }
  return Buffer.concat([
    Buffer.from("89504e470d0a1a0a", "hex"),
    chunk("IHDR", Buffer.concat([u32(side), u32(side), Buffer.from([8, 2, 0, 0, 0])])),
    chunk("IDAT", deflateSync(pixels)),
    chunk("IEND", Buffer.alloc(0)),
  ]).toString("base64");
}

async function checkCache(model) {
  const prefix = randomUUID() + "\n" + Array.from({length: 480}, (_, i) => "sample " + i + " amber stone").join("\n");
  let hit = false;
  for (const tail of ["ALPHA", "BRAVO"]) {
    const result = await request("chat/completions", {
      model, max_tokens: 128, reasoning_effort: "low",
      messages: [{role:"system", content:"Reference data only:\n" + prefix},
        {role:"user", content:"Reply with exactly " + tail}],
    });
    assert(result.choices?.[0]?.message?.content?.includes(tail), "文本回复缺少校验词");
    const u = result.usage;
    const read = u?.prompt_tokens_details?.cached_tokens;
    console.log(model, tail, "缓存读取", read ?? "未上报", "输入", u?.prompt_tokens, "积分", u?.credit ?? "未上报");
    assert(u?.prompt_tokens > 2000 && u.completion_tokens > 0, "用量异常");
    assert(Number.isInteger(read) && read >= 0 && read <= u.prompt_tokens, "缓存计数异常或缺失");
    if (tail === "BRAVO") hit = read > 0;
  }
  return hit;
}

const colors = { RED:[255,0,0], BLUE:[0,0,255], GREEN:[0,255,0], YELLOW:[255,255,0] };
function verifyColors(text, expected) {
  const observed = text.toUpperCase().match(/\b(?:RED|BLUE|GREEN|YELLOW)\b/g);
  console.log("色卡预期", expected.join(" "), "实际", text.slice(0, 80));
  assert.deepEqual(observed, expected, "图片颜色或顺序错误");
}

async function checkSingleImage(model) {
  const expected = Object.keys(colors)[randomInt(4)];
  const result = await request("messages", {
    model, max_tokens:1024,
    messages:[{role:"user",content:[
      {type:"image",source:{type:"base64",media_type:"image/png",data:png(colors[expected])}},
      {type:"text",text:"图片中央的正方形是什么颜色？只用一个英文单词回答，从 RED, GREEN, BLUE, YELLOW 中选择。"},
    ]}],
  });
  assert.equal(result.stop_reason, "end_turn", "图片回复中断 " + result.stop_reason);
  verifyColors(result.content.map(b => b.text || "").join(""), [expected]);
}

async function checkImages(model) {
  const pool = Object.keys(colors);
  const expected = [pool.splice(randomInt(4), 1)[0], pool[randomInt(3)]];
  const text = await request("chat/completions", {
    model, stream:true, max_tokens:1024, reasoning_effort:"low",
    messages:[{role:"user", content:[
      {type:"text", text:"按上传顺序识别两张图中央正方形的颜色。每张图从 RED, GREEN, BLUE, YELLOW 中选择一个词。只回复两个英文单词，空格分隔。"},
      ...expected.map(c => ({type:"image_url",image_url:{url:"data:image/png;base64," + png(colors[c])}})),
    ]}],
  });
  verifyColors(text, expected);
}

async function checkTools(model) {
  const items = ["alpha","beta","gamma"].map(content => ({content,status:"pending"}));
  const tools = [{name:"update_plan", description:"Update the plan", input_schema:{
    type:"object", required:["items"], properties:{items:{type:"array", items:{
      type:"object", required:["content","status"], properties:{content:{type:"string"},status:{type:"string"}},
    }}},
  }}];
  const messages = [{role:"user", content:"Call update_plan exactly once with items " + JSON.stringify(items) +
    ". After the tool returns, reply with the receipt code from the tool result."}];
  const call = await request("messages", {model, tools, messages, stream:true, max_tokens:512});
  assert.deepEqual(call.input.items, items, "计划数组参数不完整");
  const code = randomUUID().slice(0,8);
  messages.push({role:"assistant",content:[call]}, {role:"user",content:[
    {type:"tool_result",tool_use_id:call.id,content:"Receipt code: " + code},
  ]});
  const reply = await request("messages", {model, tools, messages, max_tokens:512});
  assert(reply.stop_reason === "end_turn" && reply.content.some(b => b.text?.includes(code)), "工具续轮没有返回回执");
}

let failures = 0;
assert.equal((await fetch(base+"models")).status, 401, "缺少密钥应被拒绝");
const models = (await request("models")).data;
for (const [provider, model] of [
  ["trae","deepseek-v4.1-flash-1214（Trae）"],
  ["workbuddy","deepseek-v4.1-flash（WorkBuddy）"],
]) {
  for (const [name, test] of Object.entries({
    "目录": async () => assert(models.some(m => m.id === model && m.provider === provider), "缺少目标模型"),
    "文本和缓存": checkCache, "单图": checkSingleImage, "多图及流式": checkImages, "工具及续轮": checkTools,
  })) {
    try {
      const result = await test(model);
      console.log(provider, name, result === false ? "WARN 上游报告缓存读取 0" : "PASS");
    } catch (error) {
      failures++;
      console.error(provider, name, "FAIL", error.message.slice(0, 300));
    }
  }
}
if (failures) process.exitCode = 1;

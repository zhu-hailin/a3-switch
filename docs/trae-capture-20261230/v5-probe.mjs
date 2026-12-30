// Controlled live probe: send a minimal sealed v5/generate request to the real
// Trae gateway and print status + event summary; full raw SSE is written to
// the path in A3_PROBE_OUT (never contains the token).
import { createCipheriv, randomBytes, randomUUID, createHash } from "node:crypto";
import { readFile, writeFile } from "node:fs/promises";

const token = process.env.A3_PROBE_TOKEN;
if (!token) { console.error("missing A3_PROBE_TOKEN"); process.exit(2); }
const mode = process.argv[2] || "magpie";
const fnName = process.env.A3_PROBE_FN || "";
const model = process.env.A3_PROBE_MODEL || "deepseek-v4.1-flash-1214";

const deviceIdRaw = process.env.A3_PROBE_DEVICE || "";
const machineRaw = process.env.A3_PROBE_MACHINE || "";
const uid = process.env.A3_PROBE_UID || "";
const h = (s) => createHash("sha256").update(s).digest();
const n = BigInt("0x" + h("trae-cn-device\0" + deviceIdRaw + "\0" + uid).toString("hex").slice(0, 30));
const dev15 = (100000000000000n + (n % 900000000000000n)).toString().padStart(15, "0");
const mach64 = h("trae-cn-machine\0" + machineRaw + "\0" + uid).toString("hex");
const baseKey = Buffer.from("6195f24ca4d430f8a4833de7db8dac37d148a084e7464a351ffa68585c16b955", "hex");

function seal(plain, at) {
  const salt = randomBytes(8), nonce = randomBytes(12);
  const key = Buffer.from(baseKey); for (let i = 0; i < 8; i++) key[i] ^= salt[i];
  const c = createCipheriv("aes-256-gcm", key, nonce);
  c.setAAD(Buffer.from(String(at), "ascii"));
  const ct = Buffer.concat([c.update(Buffer.from(plain, "utf8")), c.final()]);
  return { body: Buffer.concat([nonce, ct, c.getAuthTag()]).toString("base64"), pin: salt.toString("hex"), at: String(at) };
}

const template = JSON.parse(await readFile(new URL("./v5template.json", import.meta.url), "utf8"));
const now = new Date();
const pad = (n) => String(n).padStart(2, "0");
const date = `${now.getFullYear()}-${pad(now.getMonth() + 1)}-${pad(now.getDate())}`;
const umid = randomBytes(12).toString("hex");
template.turn = { user_message_id: umid, conversation_id: randomUUID().replace(/-/g, ""), agent_run_id: "arun_" + randomBytes(10).toString("hex") };
Object.assign(template.run_context.agent, { model_name: model, config_name: model });
if (fnName) Object.assign(template.run_context.agent, { agent_type: fnName, agent_id: fnName, function: fnName, agent_name: fnName === "solo_agent" ? "Agent" : fnName });
template.options.reasoning_effort_level = process.env.A3_PROBE_EFFORT || "high";
const prompt = process.env.A3_PROBE_PROMPT || "Reply with exactly OK";
template.input.user_message.messages = [{ type: "text", text_content: prompt }];
template.input.user_message.skill_list_changed = false;
template.input.user_message.materials.chat_memory_context = { user_profile: null, project_memory: null, recent_topics: [] };
template.input.user_message.materials.session_initial_items = null;
const rc = template.run_context.base_render_context.render_context;
const v = JSON.parse(rc.variables);
Object.assign(v, { input: prompt, raw_input: prompt, conversation_name: "New chat", date, current_time: `${date.replace(/-/g, "")} ${pad(now.getHours())}:${pad(now.getMinutes())}:${pad(now.getSeconds())}, ${["Sunday","Monday","Tuesday","Wednesday","Thursday","Friday","Saturday"][now.getDay()]}`, unique_user_id: deviceIdRaw,
  external_memory_context: JSON.stringify({ schemaVersion: 1, requestId: umid, settingsRevision: 0, enabled: false, status: "disabled", text: "" }) });
rc.variables = JSON.stringify(v);
const cap = template.run_context.capabilities;
cap.available_tool_list = []; cap.mcp_tool_names = {}; cap.mcp_tools = [];

const at = Math.floor(Date.now() / 1000);
const sealed = seal(JSON.stringify(template), at);
const trace = randomBytes(16).toString("hex"), span = randomBytes(8).toString("hex");
const ideV = mode === "a3" ? "1.107.1" : "3.4.44";
const headers = {
  "Content-Type": "application/json", Accept: "*/*", "User-Agent": "TraeClient/TTNet",
  Authorization: `Cloud-IDE-JWT ${token}`, "x-ide-token": token,
  "app-version": "3.4.44", "package-type": "stable_cn",
  "x-app-id": "6eefa01c-1036-4c7e-9ca5-d891f63bfcd8", "x-app-version": "3.4.44", "x-app-version-code": "20261222",
  "x-ide-version": ideV, "x-ide-version-code": "20261222", "x-ide-version-type": "stable",
  "x-device-id": deviceIdRaw, "x-device-brand": "LENOVO", "x-device-cpu": "Intel(R) Core(TM) i7-14650HX", "x-device-type": "windows",
  "x-machine-id": machineRaw, "x-os-version": "Windows 11", "x-user-region": "CN", "x-harness": "1", "x-bridge-transport": "aha",
  "x-agent-host-type": "0", "x-lgw-req-sdk-type": "3", "x-trae-exec-review-capability": "exec_review_v1",
  "x-custom-trace-id": trace, traceparent: `00-${trace}-${span}-01`, "x-flow-traceparent": `04-${trace}-${span}-01`,
  "x-request-id": "req_" + randomUUID(), "x-trae-request-id": "req_" + randomBytes(12).toString("hex"),
  "x-lscbd-aid": "787976", "x-ss-dp": "787976", "x-lscbd-platform": "windows", "x-ahanet-timeout": "86400",
  "x-tt-trace-id": `00-${trace}${span}-${trace}${span.slice(0, 6)}-01`,
  referer: "https://trae-api-cn.mchost.guru/api/agent/v5/generate",
  "x-request-pin": sealed.pin, "x-requested-at": sealed.at, "x-requested-at-ms": String(Date.now()),
};
if (mode === "a3") headers["x-plugin-channel"] = "stable_cn";

const url = (process.env.A3_PROBE_URL || "https://api5-normal.mchost.guru") + "/api/agent/v5/generate";
const t0 = Date.now();
const res = await fetch(url, { method: "POST", headers, body: sealed.body, signal: AbortSignal.timeout(90000) });
const ct = res.headers.get("content-type") || "";
const text = await res.text();
const events = [];
let lastUsage = "", lastCompletion = "", textOut = "", reasoning = "", err = "";
for (const block of text.split(/\r?\n\r?\n/)) {
  let ev = "", data = "";
  for (const line of block.split(/\r?\n/)) {
    if (line.startsWith("event:")) ev = line.slice(6).trim();
    else if (line.startsWith("data:")) data += line.slice(5).trim();
  }
  if (!ev && !data) continue;
  events.push(ev || "?");
  let d = {}; try { d = JSON.parse(data); } catch {}
  if (ev === "token_usage") lastUsage = data;
  if (ev === "output_text_delta") textOut += d.delta ?? d.text ?? "";
  if (ev === "reasoning_delta") reasoning += d.delta ?? d.text ?? "";
  if (ev === "request_completion") lastCompletion = data.slice(0, 400);
  if (ev === "error") err = data.slice(0, 300);
}
console.log("fn", fnName || "(template solo_agent)", "model", model, "mode", mode, "status", res.status, "ms", Date.now() - t0, "ct", ct, "bytes", text.length);
console.log("events:", JSON.stringify(events.slice(0, 80)));
console.log("text:", JSON.stringify(textOut.slice(0, 120)), "reasoningLen:", reasoning.length, "err:", err);
console.log("usage:", lastUsage.slice(0, 500));
console.log("completion:", lastCompletion);
const out = process.env.A3_PROBE_OUT;
if (out) await writeFile(out, text, "utf8");

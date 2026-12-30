// Controlled live probe: tools variant. Sends the update_plan tool the repo's
// release regression uses, routed through the client MCP deferred-tool list,
// under a chosen function identity, and prints the event sequence plus any
// tool-call events. Never prints the token.
import { createCipheriv, randomBytes, randomUUID } from "node:crypto";
import { readFile, writeFile } from "node:fs/promises";

const token = process.env.A3_PROBE_TOKEN;
const fnName = process.env.A3_PROBE_FN || "chat_v3";
const model = process.env.A3_PROBE_MODEL || "deepseek-v4.1-flash-1214";
const deviceIdRaw = process.env.A3_PROBE_DEVICE || "";
const machineRaw = process.env.A3_PROBE_MACHINE || "";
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
Object.assign(template.run_context.agent, { model_name: model, config_name: model, agent_type: fnName, agent_id: fnName, function: fnName, agent_name: fnName === "solo_agent" ? "Agent" : fnName });
template.options.reasoning_effort_level = process.env.A3_PROBE_EFFORT || "high";
const items = ["alpha", "beta", "gamma"].map((content) => ({ content, status: "pending" }));
const prompt = "Call update_plan exactly once with items " + JSON.stringify(items) + ". After the tool returns, reply with the receipt code from the tool result.";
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
const declared = [{
  name: "update_plan", label: null, full_label: "update_plan", description: "Update the plan",
  input_schema: JSON.stringify({ type: "object", required: ["items"], properties: { items: { type: "array", items: { type: "object", required: ["content", "status"], properties: { content: { type: "string" }, status: { type: "string" } } } } } }),
}];
if (process.env.A3_PROBE_TOOLS !== "0") {
  cap.available_tool_list = ["ToolSearch", "DeferExecuteTool"];
  cap.mcp_tool_names = { client: ["update_plan"] };
  cap.mcp_tools = [{ server_name: "client", server_label: null, description: null, defer_loading_server_name: "client", tools: declared }];
} else { cap.available_tool_list = []; cap.mcp_tool_names = {}; cap.mcp_tools = []; }

const at = Math.floor(Date.now() / 1000);
const sealed = seal(JSON.stringify(template), at);
const trace = randomBytes(16).toString("hex"), span = randomBytes(8).toString("hex");
const headers = {
  "Content-Type": "application/json", Accept: "*/*", "User-Agent": "TraeClient/TTNet",
  Authorization: `Cloud-IDE-JWT ${token}`, "x-ide-token": token,
  "app-version": "3.4.44", "package-type": "stable_cn",
  "x-app-id": "6eefa01c-1036-4c7e-9ca5-d891f63bfcd8", "x-app-version": "3.4.44", "x-app-version-code": "20261222",
  "x-ide-version": "3.4.44", "x-ide-version-code": "20261222", "x-ide-version-type": "stable",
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
const url = "https://api5-normal.mchost.guru/api/agent/v5/generate";
const t0 = Date.now();
const res = await fetch(url, { method: "POST", headers, body: sealed.body, signal: AbortSignal.timeout(120000) });
const ct = res.headers.get("content-type") || "";
const text = await res.text();
console.log("fn", fnName, "model", model, "status", res.status, "ms", Date.now() - t0, "ct", ct, "bytes", text.length);
if (ct.includes("json")) { console.log(text.slice(0, 300)); process.exit(0); }
const evs = [];
for (const block of text.replace(/\r/g, "").split("\n\n")) {
  let ev = "", data = "";
  for (const line of block.split("\n")) {
    if (line.startsWith("event:")) ev = line.slice(6).trim();
    else if (line.startsWith("data:")) data += line.slice(5).trim();
  }
  if (ev) evs.push([ev, data]);
}
console.log("sequence:", evs.map(([e]) => e).join(","));
for (const [e, d] of evs) {
  if (/tool|request_completion|error|metadata|token_usage/.test(e)) console.log("[" + e + "]", d.slice(0, 700));
}
const out = process.env.A3_PROBE_OUT;
if (out) await writeFile(out, text, "utf8");

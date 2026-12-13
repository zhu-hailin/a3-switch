/** Sample data for running the UI in a plain browser (`npm run dev`).
 *
 * The Tauri window always talks to the Rust engine; this only exists so the
 * layout can be reviewed without a built shell. Values mirror a real Trae
 * account so the spacing is honest. */

import type {
  AppConfig,
  CreatedKey,
  CredentialInfo,
  ModelInfo,
  RelayStatus,
  WorkBuddyStatus,
} from "./bindings";

export function createPreviewKey(name: string): CreatedKey {
  const id = crypto.randomUUID();
  const key = "sk-a3-demo-" + id.replaceAll("-", "");
  return { item: {
    id,
    name,
    masked: key.slice(0, 3) + "••••••••" + key.slice(-4),
    createdAt: new Date().toISOString(),
  }, key };
}

export const demoStatus: RelayStatus = {
  running: true,
  port: 15722,
  bind: "127.0.0.1",
  key: "sk-a3-demo-0f4c9a2e7b18d635",
  lanAddresses: [],
};

export const demoConfig: AppConfig = {
  relay: { port: 15722, bind: "127.0.0.1", startOnLaunch: true },
  keys: [
    {
      id: "k1",
      name: "Claude Code",
      masked: "sk-a3-••••••••635",
      createdAt: "2026-12-10T12:00:00Z",
    },
  ],
  providers: [
    {
      id: "trae",
      name: "Trae",
      enabled: true,
      autoCheckin: false,
      lastCheckinAt: null,
      options: {
        baseUrl: "api.example.com",
        port: 15722,
        timeoutSeconds: 120,
      },
      selectedModels: [],
      modelsHidden: false,
    },
    {
      id: "workbuddy", name: "WorkBuddy", enabled: true, autoCheckin: false,
      lastCheckinAt: null, options: {}, selectedModels: [], modelsHidden: false,
    },
    {
      id: "doubao", name: "豆包", enabled: false, autoCheckin: false,
      lastCheckinAt: null, options: {}, selectedModels: [], modelsHidden: false,
    },
  ],
  settings: { theme: "light", language: "zh-CN", launchAtStartup: false, silentStart: false, reasoningEffort: "auto" },
};

export const demoCredential: CredentialInfo = {
  source: "local-storage",
  userIdPresent: true,
  expiresAt: new Date(Date.now() + 11 * 86400_000).toISOString(),
  expiresInSeconds: 11 * 86400,
  refreshable: true,
};

export const demoModels: ModelInfo[] = [
  { id: "deepseek-v4.1-flash", display: "DeepSeek-V4.1-Flash", contextWindow: 1_000_000, maxOutputTokens: 64_000, supportsMaxProfile: true },
  { id: "glm-5.3", display: "GLM-5.3", contextWindow: 1_000_000, maxOutputTokens: 64_000, supportsMaxProfile: true },
  { id: "glm-5.3-flash", display: "GLM-5.3-Flash", contextWindow: 1_000_000, maxOutputTokens: 64_000, supportsMaxProfile: true },
  { id: "minimax-m4", display: "MiniMax-M4", contextWindow: 400_000, maxOutputTokens: 32_000, supportsMaxProfile: true },
  { id: "kimi-k3", display: "Kimi-K3", contextWindow: 500_000, maxOutputTokens: 32_000, supportsMaxProfile: true },
  { id: "Doubao-Seed-Code", display: "Seed-Code", contextWindow: 256_000, maxOutputTokens: 16_000, supportsMaxProfile: false },
  { id: "Doubao-Seed-2.1-Pro", display: "Seed-2.1-Pro", contextWindow: 256_000, maxOutputTokens: 16_000, supportsMaxProfile: true },
  { id: "qwen4-max", display: "Qwen4-Max", contextWindow: 1_000_000, maxOutputTokens: 64_000, supportsMaxProfile: true },
].map((model): ModelInfo => ({ ...model, provider: "trae", clientId: model.id + "（Trae）",
  contextSource: "catalog", supportedEfforts: ["low", "high", "xhigh"] }));

export const demoWbModels: ModelInfo[] = [
  { id: "deepseek-v4.1-flash", display: "DeepSeek-V4.1-Flash", contextWindow: 1_000_000, maxOutputTokens: 128000 },
  { id: "deepseek-v4-flash", display: "DeepSeek-V4-Flash", contextWindow: 1_000_000, maxOutputTokens: 50000 },
  { id: "glm-5.3", display: "GLM-5.3", contextWindow: 1_000_000, maxOutputTokens: 64000 },
  { id: "hy4flash", display: "HY4 Flash", contextWindow: 960_000, maxOutputTokens: 64000 },
  { id: "fast-model", display: "快速", contextWindow: 300_000, maxOutputTokens: 48000 },
].map((model): ModelInfo => ({
  ...model, provider: "workbuddy", clientId: model.id + "（WorkBuddy）", supportsMaxProfile: false,
  contextSource: model.id === "deepseek-v4-flash" ? "catalog" : "workbuddy",
  supportedEfforts: model.id === "deepseek-v4.1-flash" ? ["none", "low", "high", "max"] : null,
}));

export const demoDoubaoModels: ModelInfo[] = [
  { id: "person-deepseek-v4-1-flash-261017", display: "DeepSeek V4.1 Flash" },
  { id: "person-glm-5-4", display: "GLM 5.4" },
].map((model): ModelInfo => ({
  ...model,
  provider: "doubao",
  clientId: model.id + "（豆包）",
  supportsMaxProfile: false,
  contextSource: "doubao",
  contextWindow: null,
  maxOutputTokens: null,
  supportedEfforts: model.id === "person-glm-5-4" ? ["low", "high", "max"] : ["low", "medium", "high", "xhigh", "max"],
}));

export const demoUsage = { balance: 791.25, quota: 900 };
export const demoCheckin = { checkedIn: true, credits: 100, enable: true };

export const demoWb: WorkBuddyStatus = {
  refreshable: true, encrypted: true, expiresAt: new Date(Date.now() + 14 * 86400_000).toISOString(),
  configured: true, authFile: "workbuddy-auth.json", authFileExists: true,
  baseUrl: "https://copilot.tencent.com", models: demoWbModels.length, failure: null,
};

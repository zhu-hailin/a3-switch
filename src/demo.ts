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
  Release,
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
      id: "workbuddy", name: "WorkBuddy", enabled: true,
      lastCheckinAt: null, options: {}, selectedModels: [], modelsHidden: false,
    },
  ],
  settings: { autoModel: "deepseek-v4.1-flash（WorkBuddy）", theme: "light", language: "zh-CN", launchAtStartup: false, silentStart: false, lightweight: false, reasoningEffort: "auto" },
};

export const demoCredential: CredentialInfo = {
  source: "local-storage",
  userIdPresent: true,
  expiresAt: new Date(Date.now() + 11 * 86400_000).toISOString(),
  expiresInSeconds: 11 * 86400,
  refreshable: true,
};

export const demoModels: ModelInfo[] = [
  { id: "deepseek-v4.1-flash", display: "DeepSeek-V4.1-Flash", contextWindow: 1_000_000, maxOutputTokens: 64_000, supportsMaxProfile: true, creditMultiplier: 0.06 },
  { id: "glm-5.3", display: "GLM-5.3", contextWindow: 1_000_000, maxOutputTokens: 64_000, supportsMaxProfile: true, creditMultiplier: 0.78 },
  { id: "glm-5.3-flash", display: "GLM-5.3-Flash", contextWindow: 1_000_000, maxOutputTokens: 64_000, supportsMaxProfile: true, creditMultiplier: 0.08 },
  { id: "minimax-m4", display: "MiniMax-M4", contextWindow: 400_000, maxOutputTokens: 32_000, supportsMaxProfile: true, creditMultiplier: 0.37 },
  { id: "kimi-k3", display: "Kimi-K3", contextWindow: 500_000, maxOutputTokens: 32_000, supportsMaxProfile: true, creditMultiplier: 1.83 },
  { id: "Doubao-Seed-Code", display: "Seed-Code", contextWindow: 256_000, maxOutputTokens: 16_000, supportsMaxProfile: false, creditMultiplier: 0.06 },
  { id: "Doubao-Seed-2.1-Pro", display: "Seed-2.1-Pro", contextWindow: 256_000, maxOutputTokens: 16_000, supportsMaxProfile: true, creditMultiplier: 0.8 },
  { id: "qwen4-max", display: "Qwen4-Max", contextWindow: 1_000_000, maxOutputTokens: 64_000, supportsMaxProfile: true, creditMultiplier: 0.69 },
].map((model): ModelInfo => ({ ...model, cacheRecommended: false, locked: false, requireMembership: false, lockReason: null, membershipStatus: "active", membershipPlan: "Pro", provider: "trae", clientId: model.id + "（Trae）",
  contextSource: "catalog", supportedEfforts: ["low", "high", "xhigh"] }));

export const demoWbModels: ModelInfo[] = [
  { id: "deepseek-v4.1-flash", display: "DeepSeek-V4.1-Flash", contextWindow: 1_000_000, maxOutputTokens: 128000, creditMultiplier: 0.11 },
  { id: "deepseek-v4-flash", display: "DeepSeek-V4-Flash", contextWindow: 1_000_000, maxOutputTokens: 50000, creditMultiplier: 0.17 },
  { id: "glm-5.3", display: "GLM-5.3", contextWindow: 1_000_000, maxOutputTokens: 64000, creditMultiplier: 0.69 },
  { id: "hy4flash", display: "HY4 Flash", contextWindow: 960_000, maxOutputTokens: 64000, creditMultiplier: 0.03 },
  { id: "fast-model", display: "快速", contextWindow: 300_000, maxOutputTokens: 48000, creditMultiplier: 0.15 },
].map((model): ModelInfo => ({
  ...model, cacheRecommended: model.id === "deepseek-v4.1-flash", locked: false, requireMembership: false, lockReason: null, membershipStatus: "active", membershipPlan: "Pro", provider: "workbuddy", clientId: model.id + "（WorkBuddy）", supportsMaxProfile: false,
  contextSource: model.id === "deepseek-v4-flash" ? "catalog" : "workbuddy",
  supportedEfforts: model.id === "deepseek-v4.1-flash" ? ["none", "low", "high", "max"] : null,
}));

export const demoUsage = { balance: 791.25, quota: 900 };
export const demoCheckin = { checkedIn: true, didCheckedIn: false, credits: 100, enable: true };

export const demoWb: WorkBuddyStatus = {
  refreshable: true, encrypted: true, expiresAt: new Date(Date.now() + 14 * 86400_000).toISOString(),
  configured: true, authFile: "workbuddy-auth.json", authFileExists: true,
  baseUrl: "https://copilot.tencent.com", models: demoWbModels.length, failure: null,
};

export const demoRelease: Release = {
  tag: "v0.1.13",
  prerelease: false,
  publishedAt: "2026-12-19T10:43:26Z",
  comparison: "same",
  asset: {
    id: 905541227,
    name: "A3Switch_0.1.13_x64-setup.exe",
    size: 5483188,
    digest: "sha256:f81c34e314608934d278e46c835a88a22b91ce48c9d26ddb44ca1b03ea682604",
  },
  notes: [
    "## 更新内容",
    "",
    "- 新增 Auto 模式。客户端选用 `auto` 后，可在 A3 内切换 Trae 和 WorkBuddy 的目标模型。推荐列表优先展示实测有缓存读取的较新型号。",
    "- 修复 Claude 多轮工具调用时系统提醒被移到最前、导致缓存失效的问题。保持原有消息顺序，并稳定工具列表顺序。",
    "- 轨迹详情新增缓存读取、写入、命中率和 WorkBuddy 单次积分，完善两种协议的缓存用量统计。",
    "- 改进云端账号状态刷新和错误清理。",
    "",
    "## Windows x64",
    "",
    "下载 `A3Switch_0.1.13_x64-setup.exe` 安装，或在 A3 设置中检查更新。",
    "",
    "SHA-256 · f81c34e314608934d278e46c835a88a22b91ce48c9d26ddb44ca1b03ea682604",
  ].join("\n"),
};

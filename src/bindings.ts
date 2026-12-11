/**
 * Typed bindings for every Tauri command exposed by the Rust side.
 *
 * This is the only file that touches `invoke`. UI code imports the typed
 * functions below; nothing else needs to know how the shell is wired.
 *
 * All payloads are camelCase JSON (the Rust commands use
 * `#[serde(rename_all = "camelCase")]`).
 */

// --- DTOs --------------------------------------------------------------------

export type RelayStatus = {
  running: boolean;
  port: number;
  bind: string;
  /** Bearer key clients must present. */
  key: string;
  /** `192.168.1.5:15722` style addresses when the relay listens on 0.0.0.0. */
  lanAddresses: string[];
};

export type ModelInfo = {
  id: string;
  display: string;
  /** Context window of the wire profile in use (tokens). */
  contextWindow: number | null;
  maxOutputTokens: number | null;
  /** True when the catalog offers a `__max` profile for this model. */
  supportsMaxProfile: boolean;
};

export type CredentialInfo = {
  source: string;
  userIdPresent: boolean;
  expiresAt: string | null;
  expiresInSeconds: number | null;
  refreshable: boolean;
};

export type KeyView = {
  id: string;
  name: string;
  /** Masked secret, e.g. `sk-••••••••4f2a`. */
  masked: string;
  createdAt: string;
};

export type CreatedKey = {
  item: KeyView;
  /** Full secret. Only returned by `keyCreate`, never listed again. */
  key: string;
};

export type AppInfo = {
  name: string;
  version: string;
  platform: string;
};

export type RelayPrefs = {
  port: number;
  bind: string;
  startOnLaunch: boolean;
};

export type Settings = {
  theme: string;
  language: string;
  launchAtStartup: boolean;
  /** Come up in the tray without showing the window. */
  silentStart: boolean;
};

export type ProviderConfig = {
  id: string;
  name: string;
  enabled: boolean;
  autoCheckin: boolean;
  lastCheckinAt: string | null;
  /** Adapter settings: baseUrl, port, workDir, timeoutSeconds, ... */
  options: Record<string, unknown>;
  /** Model ids ticked in the UI. */
  selectedModels: string[];
};

export type AppConfig = {
  relay: RelayPrefs;
  keys: KeyView[];
  providers: ProviderConfig[];
  settings: Settings;
};

// --- transport ---------------------------------------------------------------

type Invoke = <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>;

function getInvoke(): Invoke | null {
  const internal = (window as unknown as { __TAURI_INTERNALS__?: { invoke?: Invoke } })
    .__TAURI_INTERNALS__;
  return internal?.invoke ?? null;
}

/** True when running inside the Tauri window (false in a plain browser). */
export const inTauri = (): boolean => getInvoke() !== null;

async function call<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  const invoke = getInvoke();
  if (!invoke) throw new Error(`不在 Tauri 窗口中运行，无法调用 ${cmd}`);
  return invoke<T>(cmd, args);
}

// --- commands ----------------------------------------------------------------

export const relayStatus = () => call<RelayStatus>("relay_status");

export const relayStart = (opts?: { port?: number; bind?: string; key?: string }) =>
  call<RelayStatus>("relay_start", {
    port: opts?.port ?? null,
    bind: opts?.bind ?? null,
    key: opts?.key ?? null,
  });

export const relayStop = () => call<void>("relay_stop");

export const listModels = () => call<ModelInfo[]>("list_models");

export const credentialInfo = () => call<CredentialInfo | null>("credential_info");

/** Raw commercial responses; the shape is Trae's, so callers read defensively. */
export const checkinStatus = () => call<Record<string, unknown>>("checkin_status");
export const checkinNow = () => call<Record<string, unknown>>("checkin_now");
export const providerUsage = () => call<Record<string, unknown>>("provider_usage");

export type WorkBuddyStatus = {
  configured: boolean;
  authFile: string;
  authFileExists: boolean;
  baseUrl: string;
  models: number;
  failure: string | null;
};

export const workbuddyStatus = () => call<WorkBuddyStatus>("workbuddy_status");
export const workbuddyModels = () => call<ModelInfo[]>("workbuddy_models");

export type WorkBuddyCheckin = {
  credit: number;
  streakDays: number;
  cumulativeDays: number;
  tomorrowCredit: number;
  already: boolean;
  message: string;
};

export const workbuddyCheckinNow = () =>
  call<WorkBuddyCheckin>("workbuddy_checkin_now");
export type WorkBuddyCheckinStatus = {
  checkedIn: boolean;
  outcome: WorkBuddyCheckin | null;
};
export const workbuddyCheckinStatus = () =>
  call<WorkBuddyCheckinStatus>("workbuddy_checkin_status");

export const workbuddySetAuth = (input: {
  accessToken: string;
  refreshToken: string;
  uid?: string;
  enterpriseId?: string;
  domain?: string;
}) =>
  call<{ models: number }>("workbuddy_set_auth", {
    accessToken: input.accessToken,
    refreshToken: input.refreshToken,
    uid: input.uid ?? null,
    enterpriseId: input.enterpriseId ?? null,
    domain: input.domain ?? null,
  });

export const configGet = () => call<AppConfig>("config_get");

export const relayPrefsUpdate = (patch: Partial<RelayPrefs>) =>
  call<RelayPrefs>("relay_prefs_update", { patch });

export const settingsUpdate = (patch: Partial<Settings>) =>
  call<Settings>("settings_update", { patch });

export const startupStatus = () => call<boolean>("startup_status");

export const startupSet = (enabled: boolean) => call<boolean>("startup_set", { enabled });

export const keysList = () => call<KeyView[]>("keys_list");

export const keyCreate = (name: string) => call<CreatedKey>("key_create", { name });

export const keyDelete = (id: string) => call<boolean>("key_delete", { id });

export const providersList = () => call<ProviderConfig[]>("providers_list");

export const providerUpdate = (
  id: string,
  patch: Partial<Omit<ProviderConfig, "id" | "lastCheckinAt">>
) => call<ProviderConfig>("provider_update", { id, patch });

export const appInfo = () => call<AppInfo>("app_info");

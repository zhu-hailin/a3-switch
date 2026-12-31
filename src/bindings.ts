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
  /** Raw config id for saved selections and provider-qualified id for clients. */
  id: string;
  clientId: string;
  provider: string;
  display: string;
  /** Context window of the wire profile in use (tokens). */
  contextWindow: number | null;
  contextSource: "catalog" | "workbuddy" | "reference";
  supportedEfforts: ReasoningEffort[] | null;
  maxOutputTokens: number | null;
  /** True when the catalog offers a `__max` profile for this model. */
  supportsMaxProfile: boolean;
  cacheRecommended: boolean;
  /** Official credit consumption multiplier (e.g. 0.06 = 0.06×). */
  creditMultiplier: number | null;
  /** The active account's membership cannot use this model. */
  locked: boolean;
  /** Official catalog/tier marks this model as requiring membership. */
  requireMembership: boolean;
  /** Empty or null when the model is available to the current account. */
  lockReason: string | null;
  /** Active account plan: active, free, expired, or unknown. */
  membershipStatus: string;
  /** Official plan label, for example 免费 / Pro. */
  membershipPlan: string;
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

export type ReasoningEffort = "auto" | "none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max";

export type Settings = {
  autoModel: string;
  reasoningEffort: ReasoningEffort;
  theme: string;
  language: string;
  launchAtStartup: boolean;
  /** Come up in the tray without showing the window. */
  silentStart: boolean;
  /** Keep the backend running without a webview window to save memory. */
  lightweight: boolean;
};

export type PoolHealth = "ready" | "empty" | "invalid" | "unauthorized" | "limited" | "network" | "unknown" | "removed" | "rejected";
export const poolCheck = (provider: string, remove?: string[]) =>
  call<{ states: Record<string, PoolHealth>; errors: string[] }>("pool_check", { provider, remove });

export type ProviderConfig = {
  autoSwitch?: boolean;
  id: string;
  name: string;
  enabled: boolean;
  lastCheckinAt: string | null;
  /** Adapter settings: baseUrl, port, workDir, timeoutSeconds, ... */
  options: Record<string, unknown>;
  /** Model ids ticked in the UI. */
  selectedModels: string[];
  modelsHidden: boolean;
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

export const importToCcSwitch = (agent: string) => call<void>("cc_switch_import", { agent });
export const relayStatus = () => call<RelayStatus>("relay_status");

export const relayStart = (opts?: { port?: number; bind?: string; key?: string }) =>
  call<RelayStatus>("relay_start", {
    port: opts?.port ?? null,
    bind: opts?.bind ?? null,
    key: opts?.key ?? null,
  });

export const relayStop = () => call<void>("relay_stop");

export type RelayStats = {
  switches: number;
  directory: number;
  success: number;
  failed: number;
  last: ActiveRequest | null;
  error: string | null;
};

export type ActiveRequest = {
  started: number;
  elapsed: number;
  first_ms: number | null;
  source: string;
  tokens: number;
  estimated: boolean;
  id: number;
  provider: string;
  model: string;
  effort: ReasoningEffort | "light" | "extra_high" | null;
  streaming: boolean;
  queue_since_ms: number | null;
  queue_position: number | null;
};

export const relayActivity = (after: number | null) =>
  call<{ revision: number; requests: ActiveRequest[]; stats: Record<string, RelayStats> }>("relay_activity", { after });

export type ProbeResult = {
  firstTextMs: number;
  inputTokens: number | null;
  outputTokens: number | null;
};

export const testModel = (model: string) => call<ProbeResult>("test_model", { model });

export type ModelDirectory = {
  models: ModelInfo[];
  workbuddy: WorkBuddyStatus | null;
  warning: string | null;
};
export const modelDirectory = (provider: "trae" | "workbuddy", force = false) =>
  call<ModelDirectory>("model_directory", { provider, force });

export const credentialInfo = () => call<CredentialInfo | null>("credential_info");

/** Raw commercial responses; the shape is Trae's, so callers read defensively. */
export const providerUsage = () => call<Record<string, unknown>>("provider_usage");

export type CheckinAccountRow = {
  uid: string;
  nickname: string;
  status: string;
  reward: number | null;
  streak: number | null;
  message: string;
};

export type CheckinLastRun = {
  date: string;
  updatedAt: string;
  status: string;
  message: string;
  reward: number | null;
  streak: number | null;
  accounts: CheckinAccountRow[];
};

export type CheckinProviderView = {
  id: string;
  name: string;
  connected: boolean;
  accountCount: number;
  connectionNote: string;
  auto: boolean;
  attemptedToday: boolean;
  last: CheckinLastRun | null;
};

export type CheckinOverview = {
  today: string;
  running: boolean;
  providers: CheckinProviderView[];
};

export const checkinOverview = () => call<CheckinOverview>("checkin_overview");
export const checkinSetAuto = (provider: string, enabled: boolean) =>
  call<CheckinOverview>("checkin_set_auto", { provider, enabled });
export const checkinRun = () => call<CheckinOverview>("checkin_run");

// --- Virtual devices (Trae multi-account check-in) ------------------------------

export type DeviceProfile = {
  brand: string;
  deviceType: string;
  osVersion: string;
  appVersion: string;
};

export type DailyObservation = {
  day: string;
  uid: string;
  deviceId: string;
  checkedIn: boolean | null;
  didCheckedIn: boolean | null;
  outcome: "claimed" | "already" | "device" | "error" | null;
  reward: number | null;
  credits: number | null;
  extraCredits: number | null;
  message: string | null;
  attemptedAt: string | null;
};

/** `active` in use · `disabled` held for its account · `archived` retired. */
export type VirtualDeviceState = "active" | "disabled" | "archived";

export type VirtualDeviceView = {
  id: string;
  name: string;
  deviceId: string;
  shortId: string;
  profile: DeviceProfile;
  state: VirtualDeviceState;
  boundUid: string | null;
  boundNickname: string | null;
  accountAvailable: boolean;
  createdAt: string;
  boundAt: string | null;
  disabledAt: string | null;
  disabledReason: string | null;
  disabledByNickname: string | null;
  archivedAt: string | null;
  archivedReason: string | null;
  claims: number;
  lastClaimedDay: string | null;
  lastReward: number | null;
  today: DailyObservation | null;
};

export type DeviceAccountBrief = {
  uid: string;
  nickname: string;
  active: boolean;
  refreshable: boolean;
};

export type DeviceHost = {
  platform: string;
  target: string;
  osVersion: string;
  deviceId: string;
};

export type DevicesOverview = {
  today: string;
  devices: VirtualDeviceView[];
  /** Trae accounts with no held device (auto-allocation candidates). */
  unbound: DeviceAccountBrief[];
  accounts: DeviceAccountBrief[];
  host: DeviceHost;
};

export type DeviceEvent = {
  at: string;
  kind: "bound" | "disabled" | "enabled" | "archived" | "restored" | "claim" | string;
  uid: string;
  nickname: string;
  deviceId: string;
  note: string;
};

export type TraeCheckinOutcome = {
  uid: string;
  nickname: string;
  deviceId: string;
  deviceName: string | null;
  outcome:
    | "claimed"
    | "already"
    | "device"
    | "no_device"
    | "disabled_device"
    | "activity_off"
    | "skipped"
    | "error"
    | string;
  reward: number | null;
  message: string;
  checkedIn: boolean | null;
  didCheckedIn: boolean | null;
};

export type TraeCheckinReport = {
  day: string;
  finishedAt: string;
  claimed: boolean;
  results: TraeCheckinOutcome[];
  claimedCount: number;
  alreadyCount: number;
  deviceLimitedCount: number;
  failedCount: number;
};

/** One Trae account as shown on the "账号签到" page. */
export type TraeCheckinAccount = {
  uid: string;
  nickname: string;
  active: boolean;
  /** `assigned` (active device bound) · `no_device` · `disabled` */
  state: "assigned" | "no_device" | "disabled" | string;
  deviceName: string | null;
  devicePlatform: string | null;
  today: DailyObservation | null;
};

export type TraeCheckinQueue = {
  day: string;
  accounts: TraeCheckinAccount[];
  readyCount: number;
  unassignedCount: number;
};

export const virtualDevicesOverview = () => call<DevicesOverview>("virtual_devices_overview");
export const virtualDevicesCreateSpare = (platform?: "windows" | "macos", name?: string) =>
  call<DevicesOverview>("virtual_devices_create_spare", { platform: platform ?? null, name: name ?? null });
export const virtualDevicesBind = (device: string, uid: string) =>
  call<DevicesOverview>("virtual_devices_bind", { device, uid });
export const virtualDevicesRename = (device: string, name: string) =>
  call<DevicesOverview>("virtual_devices_rename", { device, name });
export const virtualDevicesDisable = (device: string, reason?: string) =>
  call<DevicesOverview>("virtual_devices_disable", { device, reason: reason ?? null });
export const virtualDevicesEnable = (device: string) =>
  call<DevicesOverview>("virtual_devices_enable", { device });
export const virtualDevicesArchive = (device: string, reason?: string) =>
  call<DevicesOverview>("virtual_devices_archive", { device, reason: reason ?? null });
export const virtualDevicesRestore = (device: string) =>
  call<DevicesOverview>("virtual_devices_restore", { device });
export const virtualDevicesDelete = (device: string) =>
  call<DevicesOverview>("virtual_devices_delete", { device });
export const virtualDevicesAssignAll = () => call<DevicesOverview>("virtual_devices_assign_all");
export const virtualDevicesEvents = (limit?: number) =>
  call<DeviceEvent[]>("virtual_devices_events", { limit: limit ?? null });
export const traeCheckinRun = (claim = true, uids?: string[]) =>
  call<TraeCheckinReport>("trae_checkin_run", { claim, uids: uids ?? null });
/** Per-account Trae check-in availability (assigned device / needs assignment). */
export const traeCheckinAccounts = () => call<TraeCheckinQueue>("trae_checkin_accounts");

export type WorkBuddyStatus = {
  authExpired?: boolean;
  encrypted?: boolean;
  warning?: string | null;
  savedAuth?: boolean;
  expiresAt?: string | null;
  refreshable?: boolean;
  configured: boolean;
  authFile: string;
  authFileExists: boolean;
  baseUrl: string;
  models: number;
  failure: string | null;
};

export const workbuddyUsage = () =>
  call<{ balance: number; quota: number | null }>("workbuddy_usage");
export const workbuddyAuthorize = () => call<{ models: number }>("workbuddy_authorize");
export const workbuddyLogin = () => call<{ models: number }>("workbuddy_login");

export type AccountLimit = {
  model: string | null;
  until: number;
  reason: string;
};

export type TraeCloudAccount = {
  uid: string;
  nickname: string;
  addedAt: string;
  expiresAt: string | null;
  refreshable: boolean;
  active: boolean;
  lastError: string | null;
  limits: AccountLimit[];
};

export type TraeCloudAccounts = {
  activeUid: string | null;
  accounts: TraeCloudAccount[];
};

export type TraeAddPrepared = {
  storagePath: string;
  backupPath: string;
  clearedKeys: string[];
  opened: boolean;
};

export type TraeAddPoll = {
  status: "pending" | "added";
  accounts: TraeCloudAccounts | null;
  activeChanged: boolean;
  /** Uid whose login was just captured; empty while pending. */
  uid: string;
  /** True when that uid was already in the pool before this login (re-login). */
  existed: boolean;
};

export const traeCloudAccounts = (refresh = false) =>
  call<TraeCloudAccounts>("trae_cloud_accounts", { refresh });
export const traeCloudImport = () =>
  call<TraeCloudAccounts>("trae_cloud_import");
export const traeCloudPrepareAdd = () =>
  call<TraeAddPrepared>("trae_cloud_prepare_add");
export const traeCloudPollAdd = () =>
  call<TraeAddPoll>("trae_cloud_poll_add");
export const traeCloudCancelAdd = () =>
  call<void>("trae_cloud_cancel_add");

/** One Trae OAuth login attempt started by A3 (registers a pool device). */
export type TraeOAuthBegin = {
  attemptId: string;
  /** Authorization URL opened in the system browser. */
  url: string;
  /** Pool device row id whose identity is registered at login. */
  deviceId: string;
  deviceName: string;
  /** The 16-digit device value sent as `x-device-id` / `DeviceInfo.DeviceID`. */
  deviceValue: string;
};

export type TraeOAuthPoll = {
  status: "waiting" | "added";
  accounts: TraeCloudAccounts | null;
  uid: string;
  nickname: string;
  deviceName: string;
  /** Whether the uid was already in the pool before this login. */
  existed: boolean;
  activeChanged: boolean;
};

export const traeCloudOAuthBegin = (device?: string) =>
  call<TraeOAuthBegin>("trae_cloud_oauth_begin", { device: device ?? null });
export const traeCloudOAuthPoll = (attemptId: string) =>
  call<TraeOAuthPoll>("trae_cloud_oauth_poll", { attemptId });
export const traeCloudOAuthCancel = (attemptId: string) =>
  call<void>("trae_cloud_oauth_cancel", { attemptId });
export const traeCloudSwitch = (uid: string) =>
  call<TraeCloudAccounts>("trae_cloud_switch", { uid });
export type TraeCloudRenewResult = {
  uid: string;
  expiresAt: string | null;
  error: string | null;
};
export type TraeCloudRenewReport = {
  results: TraeCloudRenewResult[];
};
export const traeCloudRenew = () =>
  call<TraeCloudRenewReport>("trae_cloud_renew");
export const traeCloudRemove = (uid: string) =>
  call<TraeCloudAccounts>("trae_cloud_remove", { uid });
export const traeCloudRename = (uid: string, name: string) =>
  call<TraeCloudAccounts>("trae_cloud_rename", { uid, name });

export type TraeCloudUsage = {
  uid: string;
  balance: number | null;
  quota: number | null;
};

export const traeCloudUsages = (force = false) =>
  call<TraeCloudUsage[]>("trae_cloud_usages", { force });

export type WorkBuddyCloudAccount = {
  renewalRevoked: boolean;
  uid: string;
  nickname: string;
  avatarUrl: string;
  addedAt: string;
  expiresAt: string | null;
  refreshable: boolean;
  active: boolean;
  lastError: string | null;
  limits: AccountLimit[];
};

export type WorkBuddyCloudAccounts = {
  activeUid: string | null;
  autoRenew: boolean;
  autoCheckin: boolean;
  accounts: WorkBuddyCloudAccount[];
};

export type WorkBuddyCloudUsage = {
  uid: string;
  balance: number | null;
  quota: number | null;
};

export const workbuddyCloudAccounts = (refresh = false) =>
  call<WorkBuddyCloudAccounts>("workbuddy_cloud_accounts", { refresh });
export const workbuddyCloudLogin = (expectedUid?: string) =>
  call<WorkBuddyCloudAccounts & { addedUid?: string }>("workbuddy_cloud_login", { expectedUid });
export const workbuddyCloudSwitch = (uid: string) =>
  call<WorkBuddyCloudAccounts>("workbuddy_cloud_switch", { uid });
export const workbuddyCloudRemove = (uid: string) =>
  call<WorkBuddyCloudAccounts>("workbuddy_cloud_remove", { uid });
export const workbuddyCloudRename = (uid: string, name: string) =>
  call<WorkBuddyCloudAccounts>("workbuddy_cloud_rename", { uid, name });
export const workbuddyCloudSetAutoRenew = (enabled: boolean) =>
  call<WorkBuddyCloudAccounts>("workbuddy_cloud_set_auto_renew", { enabled });
export const workbuddyCloudUsages = (force = false) =>
  call<WorkBuddyCloudUsage[]>("workbuddy_cloud_usages", { force });

export type WorkBuddyCloudRenewResult = {
  uid: string;
  expiresAt: string | null;
  error: string | null;
};
export type WorkBuddyCloudRenewReport = {
  results: WorkBuddyCloudRenewResult[];
};
export const workbuddyCloudRenew = () =>
  call<WorkBuddyCloudRenewReport>("workbuddy_cloud_renew");

export type WorkBuddyCloudCheckinResult = {
  uid: string;
  outcome: {
    credit: number;
    streakDays: number;
    cumulativeDays: number;
    tomorrowCredit: number;
    already: boolean;
    message: string;
  } | null;
  error: string | null;
};

/** Manual one-account WorkBuddy check-in (only that account is touched). */
export const workbuddyCloudCheckin = (uid: string) =>
  call<WorkBuddyCloudCheckinResult>("workbuddy_cloud_checkin", { uid });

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

export type Release = {
  tag: string;
  prerelease: boolean;
  publishedAt: string;
  notes: string;
  comparison: "newer" | "same" | "older";
  asset: { id: number; name: string; size: number; digest: string | null };
};

export const checkUpdate = () => call<Release>("check_update");
export const downloadUpdate = (id: number) => call<string>("download_update", { id });
export const installUpdate = (id: number) => call<void>("install_update", { id });
export const openReleases = () => call<void>("open_releases");
export const openExternal = (url: string) => call<void>("open_external", { url });
export const openUpdateFolder = () => call<void>("open_update_folder");

export type InteractionRow = {
  id: number; provider: string; source: string; model: string; started: number;
  elapsed: number; done: boolean; error: string | null; calls: number; tokens: number;
  exact: boolean; phase: string; revision: number;
};
export type InteractionPart = {
  kind: "input" | "result" | "call" | "text"; at: number; name: string; id: string;
  text: string; clipped: boolean; failed: boolean;
};
export type Interaction = {
  row: InteractionRow; protocol: string; requested: string; effort: ActiveRequest["effort"];
  stream: boolean; bytes: number; messages: number; tools: number;
  converted: number | null; sent: number | null; upstream: number | null; headers: number | null;
  first: number | null; thinking: number | null; thought_ms: number; fragments: number;
  queue_ms: number; queue_position: number | null; queue_start_position: number | null; queue_since_ms: number | null;
  cache_read: number | null; cache_write: number | null; credit: number | null; cache_unknown: boolean;
  input: number | null; raw: string | null; finish: string | null;
  parts: InteractionPart[]; clipped: boolean; dropped: boolean;
  links: { id: string; request: number; result: InteractionPart }[];
};
export const interactionState = (provider: string) =>
  call<{ revision: number; hasCompleted: boolean }>("interaction_state", { provider });
export const interactionDetail = (provider: string, id: number) =>
  call<Interaction | null>("interaction_detail", { provider, id });
export const interactionClear = (provider: string) =>
  call<void>("interaction_clear", { provider });

export type TrajectoryCell = {
  index: number;
  kind: "user" | "context" | "message" | "tool";
  text: string;
  title: string | null;
  callId: string | null;
  request: number;
  part: number | null;
  resultRequest: number | null;
  resultPart: number | null;
  startedAt: number;
  durationMs: number | null;
  inputTokens: number | null;
  outputTokens: number | null;
  exact: boolean;
  firstMs: number | null;
  thoughtMs: number | null;
  isError: boolean;
  running: boolean;
};
export type TrajectoryTurn = {
  turn: number;
  startedAt: number;
  cells: TrajectoryCell[];
};
export type TrajectoryView = {
  provider: string;
  totalRequests: number;
  totalCells: number;
  totalTurns: number;
  hasOlder: boolean;
  turns: TrajectoryTurn[];
};
export const trajectoryGet = (provider: string, before?: number, limit?: number) =>
  call<TrajectoryView>("trajectory_get", { provider, before: before ?? null, limit: limit ?? null });

import { Interactions } from "./components/Interactions";
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type PointerEvent as ReactPointerEvent, type KeyboardEvent as ReactKeyboardEvent } from "react";
import { useUsage, useWorkbuddyCredits } from "./useCredits";
import { RefreshCw } from "lucide-react";
import {
  appInfo,
  checkinNow,
  checkinStatus,
  configGet,
  credentialInfo,
  inTauri,
  keyCreate,
  keyDelete,
  listModels,
  providerUpdate,
  providerUsage,
  relayPrefsUpdate,
  relayStart,
  relayStatus,
  relayStop,
  settingsUpdate,
  workbuddyModels,
  workbuddySetAuth,
  workbuddyStatus,
  workbuddyAuthorize,
  workbuddyLogin,
  type AppConfig,
  type AppInfo,
  type CredentialInfo,
  type ModelInfo,
  type RelayPrefs,
  type RelayStatus,
  type Settings,
  type WorkBuddyStatus,
} from "./bindings";
import { OverviewPage } from "./components/OverviewPage";
import { ModelList, type ModelSelection } from "./components/ModelList";
import { ProviderPage } from "./components/ProviderPage";
import { SettingsPage, type Theme } from "./components/SettingsPage";
import { AutoPage } from "./components/AutoPage";
import { Sidebar, isSettingsPage } from "./components/Sidebar";
import { CloudAccounts } from "./components/CloudAccounts";
import { prefetchCloudUsage, refreshCloudUsage } from "./cloudUsageCache";
import { UpdatePage, useUpdates } from "./components/UpdatePage";
import { WorkBuddyPage } from "./components/WorkBuddyPage";
import {
  createPreviewKey,
  demoConfig,
  demoCheckin,
  demoCredential,
  demoModels,
  demoStatus,
  demoWb,
  demoWbModels,
} from "./demo";

const previewThemeKey = "a3switch.preview.theme";
const noModels: ModelInfo[] = [];
const SIDEBAR_MIN = 132;
const SIDEBAR_MAX = 320;
const sidebarKey = "a3switch.sidebar.width";
const sidebarCollapsedKey = "a3switch.sidebar.collapsed";

function clampSidebar(value: number) {
  return Math.round(Math.min(SIDEBAR_MAX, Math.max(SIDEBAR_MIN, value)));
}

const SIDEBAR_DEFAULT = 170;

function readSidebarWidth(): number {
  try {
    const stored = Number(window.localStorage.getItem(sidebarKey));
    return Number.isFinite(stored) && stored > 0 ? clampSidebar(stored) : 0;
  } catch {
    return 0;
  }
}

function readSidebarCollapsed(): boolean {
  try {
    return window.localStorage.getItem(sidebarCollapsedKey) === "1";
  } catch {
    return false;
  }
}

function readPreviewTheme(): Theme {
  try {
    return window.localStorage.getItem(previewThemeKey) === "dark" ? "dark" : "light";
  } catch {
    return "light";
  }
}

function message(error: unknown) {
  if (error instanceof Error) return error.message;
  if (typeof error === "string") return error;
  return "操作失败";
}

export type CheckinView = { checkedIn: boolean; didCheckedIn: boolean; credits: number; streakDays?: number; enable: boolean };
export type UsageView = { updatedAt?: number; stale?: boolean; balance: number | null; quota: number | null };

/** Trae returns snake_case payloads; read them defensively. */
function parseCheckin(raw: Record<string, unknown>): CheckinView {
  return {
    checkedIn: raw.checked_in === true,
    didCheckedIn: raw.did_checked_in === true,
    credits: Number(raw.credits ?? 0),
    streakDays: Number(raw.streak_days ?? raw.consecutive_days ?? 0),
    enable: raw.enable !== false,
  };
}

function parseUsage(raw: Record<string, unknown>): UsageView {
  const list = Array.isArray(raw.balance_summary) ? raw.balance_summary : [];
  const first = list[0] as Record<string, unknown> | undefined;
  return {
    balance:
      typeof first?.total_balance === "number" ? first.total_balance : null,
    quota: typeof first?.total_quota === "number" ? first.total_quota : null,
  };
}

const fetchTraeUsage = async () => parseUsage(await providerUsage());

export default function App() {
  const demo = !inTauri();
  const updates = useUpdates(demo);
  const returnTo = useRef("overview");

  const [status, setStatus] = useState<RelayStatus | null>(demo ? demoStatus : null);
  const [config, setConfig] = useState<AppConfig | null>(demo ? demoConfig : null);
  const [credential, setCredential] = useState<CredentialInfo | null>(
    demo ? demoCredential : null
  );
  const [models, setModels] = useState<ModelInfo[]>(
    demo ? demoModels : []
  );
  const [current, setCurrent] = useState(() => {
    const hash = window.location.hash.replace(/^#/, "");
    return hash || "overview";
  });
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [ready, setReady] = useState(demo);
  const [previewTheme, setPreviewTheme] = useState(readPreviewTheme);
  const [sidebarWidth, setSidebarWidth] = useState(readSidebarWidth);
  const [sidebarCollapsed, setSidebarCollapsed] = useState(readSidebarCollapsed);
  const [draggingSidebar, setDraggingSidebar] = useState(false);
  const [pendingTheme, setPendingTheme] = useState<Theme | null>(null);
  const [info, setInfo] = useState<AppInfo | null>(null);
  const [checkin, setCheckin] = useState<CheckinView | null>(demo ? demoCheckin : null);
  const traeBalance = useUsage("trae", fetchTraeUsage, current === "trae" && !!credential);
  const [wb, setWb] = useState<WorkBuddyStatus | null>(demo ? demoWb : null);
  const wbCredits = useWorkbuddyCredits(current === "workbuddy" && !!wb?.configured && !wb.failure);
  const [wbModels, setWbModels] = useState<ModelInfo[]>(demo ? demoWbModels : []);
  const allModels = useMemo(() => [...models, ...wbModels].sort(
    (a, b) => Number(b.cacheRecommended) - Number(a.cacheRecommended)
      || a.id.localeCompare(b.id) || a.provider.localeCompare(b.provider)
  ), [models, wbModels]);
  const savedTheme = config?.settings.theme === "dark" ? "dark" : "light";
  const theme = pendingTheme ?? (demo ? previewTheme : savedTheme);

  useEffect(() => {
    if (!demo) prefetchCloudUsage();
  }, [demo]);

  useLayoutEffect(() => {
    document.documentElement.dataset.theme = theme;
  }, [theme]);

  async function changeTheme(next: Theme) {
    if (next === theme || pendingTheme) return;
    setError(null);
    if (demo) {
      setPreviewTheme(next);
      try {
        window.localStorage.setItem(previewThemeKey, next);
      } catch {
        setError("浏览器无法记住主题设置。");
      }
      return;
    }

    setPendingTheme(next);
    try {
      const settings = await settingsUpdate({ theme: next });
      setConfig((previous) => previous ? { ...previous, settings } : previous);
    } catch (e) {
      setError("主题保存失败。" + message(e));
    } finally {
      setPendingTheme(null);
    }
  }

  /** Keep the hash in step so a view can be linked and reloaded. */
  const open = useCallback((target: string) => {
    if (target === current) return;
    if (isSettingsPage(target) && !isSettingsPage(current)) returnTo.current = current;
    setCurrent(target);
    try {
      window.history.replaceState(null, "", `#${target}`);
    } catch {
      /* the Tauri window may not expose history state; the view still changes */
    }
  }, [current]);

  const refresh = useCallback(async () => {
    const [nextStatus, nextConfig] = await Promise.all([relayStatus(), configGet()]);
    setStatus(nextStatus);
    setConfig(nextConfig);
  }, []);

  const loadTraeCheckin = useCallback(async () => {
    try {
      setCheckin(parseCheckin(await checkinStatus()));
    } catch {
      setCheckin(null);
    }
  }, []);

  /**
   * WorkBuddy keeps its own account, quota and model list. Loading it into the
   * same state as Trae's is what made its page display Trae's credits.
   */
  const loadWorkbuddy = useCallback(async (force = false) => {
    try {
      const status = await workbuddyStatus(force);
      setWb(status);
      if (status.configured && !status.failure) {
        setWbModels(await workbuddyModels());
      } else {
        setWbModels([]);
      }
    } catch {
      setWb(null);
      setWbModels([]);
    }
  }, []);

  useEffect(() => {
    if (demo || current !== "trae") return;
    const timer = window.setInterval(() => void loadTraeCheckin(), 300000);
    return () => window.clearInterval(timer);
  }, [demo, current, loadTraeCheckin]);

  const loadSlow = useCallback(() => {
    void credentialInfo()
      .then(setCredential)
      .catch(() => setCredential(null));
    void listModels()
      .then(setModels)
      .catch(() => setModels([]));
    void appInfo()
      .then(setInfo)
      .catch(() => setInfo(null));
    void loadTraeCheckin();
    void loadWorkbuddy();
  }, [loadTraeCheckin, loadWorkbuddy]);

  useEffect(() => {
    if (demo) return;
    let live = true;
    (async () => {
      try {
        await refresh();
        if (live) loadSlow();
      } catch (e) {
        if (live) setError(message(e));
      } finally {
        if (live) setReady(true);
      }
    })();
    return () => {
      live = false;
    };
  }, [demo, refresh, loadSlow]);

  const toggleRelay = async () => {
    setBusy("relay");
    setError(null);
    try {
      if (status?.running) {
        await relayStop();
      } else {
        await relayStart({
          port: config?.relay.port,
          bind: config?.relay.bind,
        });
        void loadWorkbuddy();
      }
      await refresh();
    } catch (e) {
      setError(message(e));
    } finally {
      setBusy(null);
    }
  };

  /** Save pasted WorkBuddy credentials; throws so the form can show the reason. */
  const saveWorkbuddyAuth = async (input: null | {
    accessToken: string;
    refreshToken: string;
    uid?: string;
    domain?: string;
  }) => {
    if (input) await workbuddySetAuth(input);
    else await workbuddyAuthorize();
    wbCredits.reset();
    await Promise.all([loadWorkbuddy(), refresh()]);
  };

  const authorizeWorkbuddy = async () => {
    setBusy("authorize");
    setError(null);
    try {
      await saveWorkbuddyAuth(null);
    } catch (e) {
      setError(message(e));
      open("workbuddy");
    } finally {
      setBusy(null);
    }
  };

  const refreshAfterTraeChange = async () => {
    traeBalance.reset();
    try {
      setCredential(await credentialInfo());
    } catch {
      setCredential(null);
    }
    void loadTraeCheckin();
    void listModels(true).then(setModels).catch(() => undefined);
    await refresh();
  };

  /** Browser login issues both accessToken and refreshToken so renewal can work. */
  const loginWorkbuddy = async () => {
    setBusy("login");
    setError(null);
    try {
      await workbuddyLogin();
      wbCredits.reset();
      await Promise.all([loadWorkbuddy(true), refresh()]);
    } catch (e) {
      setError(message(e));
      throw e;
    } finally {
      setBusy(null);
    }
  };

  const savePrefs = async (patch: Partial<RelayPrefs>) => {
    setBusy("prefs");
    setError(null);
    try {
      const relay = await relayPrefsUpdate(patch);
      setConfig((previous) => (previous ? { ...previous, relay } : previous));
    } catch (e) {
      setError(message(e));
    } finally {
      setBusy(null);
    }
  };

  const saveSettings = async (patch: Partial<Settings>) => {
    setBusy("settings");
    setError(null);
    try {
      const settings = demo && config ? { ...config.settings, ...patch } : await settingsUpdate(patch);
      setConfig((previous) => (previous ? { ...previous, settings } : previous));
    } catch (e) {
      setError(message(e));
    } finally {
      setBusy(null);
    }
  };

  const setProviderEnabled = async (id: string, enabled: boolean) => {
    setBusy("provider");
    setError(null);
    try {
      await providerUpdate(id, { enabled });
      await refresh();
    } catch (e) {
      setError(message(e));
    } finally {
      setBusy(null);
    }
  };

  const runCheckin = async () => {
    setBusy("checkin");
    setError(null);
    try {
      await checkinNow();
      void refreshCloudUsage("trae");
      void traeBalance.refresh();
      await loadTraeCheckin();
    } catch (e) {
      setError("签到失败：" + message(e));
    } finally {
      setBusy(null);
    }
  };

  const setProviderCheckin = async (id: string, autoCheckin: boolean) => {
    setBusy("provider");
    setError(null);
    try {
      await providerUpdate(id, { autoCheckin });
      // WorkBuddy's background task reads the current settings on each tick.
      if (id === "trae" && autoCheckin) {
        try {
          await checkinNow();
          void refreshCloudUsage("trae");
          void traeBalance.refresh();
        } catch (e) {
          const detail = message(e);
          if (!detail.includes("已经签到")) {
            setError("自动签到开启，但本次签到失败：" + detail);
          }
        }
        await loadTraeCheckin();
      }
      await refresh();
    } catch (e) {
      setError(message(e));
    } finally {
      setBusy(null);
    }
  };

  async function createAccessKey(name: string) {
    const created = demo ? createPreviewKey(name) : await keyCreate(name);
    setConfig((previous) => previous
      ? { ...previous, keys: [...previous.keys, created.item] }
      : previous);
    return created;
  }

  async function deleteAccessKey(id: string) {
    if (!demo) await keyDelete(id);
    setConfig((previous) => previous
      ? { ...previous, keys: previous.keys.filter((item) => item.id !== id) }
      : previous);
  }

  const setSelectedModels = useCallback(async (changes: ModelSelection[]) => {
    setBusy("models");
    setError(null);
    try {
      if (!demo) {
        await Promise.all(changes.map(({ id, ...patch }) => providerUpdate(id, patch)));
      }
      setConfig(prev => prev && {
        ...prev,
        providers: prev.providers.map(p => {
          const change = changes.find(c => c.id === p.id);
          return change ? { ...p, ...change } : p;
        }),
      });
    } catch (e) {
      setError("保存模型选择失败。" + message(e));
      await refresh().catch(() => undefined);
    } finally {
      setBusy(null);
    }
  }, [demo, refresh]);

  async function refreshModels() {
    setBusy("refreshModels");
    setError(null);
    try {
      const [trae, workbuddy] = await Promise.allSettled([
        listModels(true), workbuddyModels(true),
      ]);
      const failures: string[] = [];
      if (trae.status === "fulfilled") {
        setModels(trae.value);
      } else {
        failures.push("Trae 刷新失败。" + message(trae.reason));
      }
      if (workbuddy.status === "fulfilled") {
        setWbModels(workbuddy.value);
        setWb(prev => prev && { ...prev, models: workbuddy.value.length, failure: null });
      } else {
        failures.push("WorkBuddy 刷新失败。" + message(workbuddy.reason));
      }
      if (failures.length) setError(failures.join(" "));
    } finally {
      setBusy(null);
    }
  }

  const details = current.endsWith("/interactions");
  const providers = useMemo(() => config?.providers ?? [], [config]);
  const provider = providers.find((p) => p.id === current.split("/")[0]) ?? null;
  const page = current === "auto" || current === "cloud" || isSettingsPage(current) ? current : provider?.id ?? "overview";
  const modelsByProvider = useMemo(() => {
    const grouped: Record<string, ModelInfo[]> = {};
    for (const item of providers) grouped[item.id] = [];
    for (const model of allModels) {
      (grouped[model.provider] ??= []).push(model);
    }
    return grouped;
  }, [allModels, providers]);
  const modelCounts = useMemo(
    () => Object.fromEntries(
      providers.map((item) => [item.id, modelsByProvider[item.id]?.length ?? 0])
    ),
    [providers, modelsByProvider]
  );
  const providerList = provider && (
    <ModelList models={modelsByProvider[provider.id] ?? noModels}
      providers={providers} running={!!status?.running} onManage={open} />
  );

  const shellRef = useRef<HTMLDivElement>(null);
  const resizerRef = useRef<HTMLDivElement>(null);
  const widthRef = useRef(sidebarWidth);

  function applySidebarWidth(width: number) {
    widthRef.current = width;
    shellRef.current?.style.setProperty("--sidebar-width", `${width}px`);
    resizerRef.current?.setAttribute("aria-valuenow", String(width));
  }

  const toggleSidebar = useCallback(() => {
    setSidebarCollapsed((current) => {
      const next = !current;
      try {
        window.localStorage.setItem(sidebarCollapsedKey, next ? "1" : "0");
      } catch {
        /* storage may be unavailable in the Tauri window; the state still applies */
      }
      return next;
    });
  }, []);

  function commitSidebar(next: number) {
    const width = clampSidebar(next);
    applySidebarWidth(width);
    try {
      window.localStorage.setItem(sidebarKey, String(width));
    } catch {
      /* storage may be unavailable in the Tauri window; the width still applies */
    }
  }

  function collapseSidebar() {
    setSidebarCollapsed(true);
    try {
      window.localStorage.setItem(sidebarCollapsedKey, "1");
    } catch {
      /* storage may be unavailable in the Tauri window; the state still applies */
    }
  }

  function resetSidebar() {
    widthRef.current = 0;
    shellRef.current?.style.removeProperty("--sidebar-width");
    resizerRef.current?.setAttribute("aria-valuenow", String(currentSidebarWidth()));
    try {
      window.localStorage.removeItem(sidebarKey);
    } catch {
      /* nothing stored */
    }
  }

  function currentSidebarWidth() {
    return widthRef.current || parseFloat(
      getComputedStyle(shellRef.current!).getPropertyValue("--sidebar-width")
    ) || SIDEBAR_DEFAULT;
  }

  function startSidebarDrag(event: ReactPointerEvent<HTMLDivElement>) {
    if (event.button !== 0) return;
    event.preventDefault();
    const handle = event.currentTarget;
    handle.setPointerCapture(event.pointerId);
    const startX = event.clientX;
    const startWidth = currentSidebarWidth();
    setDraggingSidebar(true);
    const move = (e: PointerEvent) => {
      // Dragging the divider far to the left collapses the sidebar entirely.
      if (startWidth + e.clientX - startX <= SIDEBAR_MIN / 2) {
        applySidebarWidth(SIDEBAR_MIN);
        return;
      }
      applySidebarWidth(clampSidebar(startWidth + e.clientX - startX));
    };
    const end = (e: PointerEvent) => {
      handle.removeEventListener("pointermove", move);
      handle.removeEventListener("pointerup", end);
      handle.removeEventListener("pointercancel", end);
      setDraggingSidebar(false);
      if (startWidth + e.clientX - startX <= SIDEBAR_MIN / 2) {
        collapseSidebar();
        return;
      }
      commitSidebar(startWidth + e.clientX - startX);
    };
    handle.addEventListener("pointermove", move);
    handle.addEventListener("pointerup", end);
    handle.addEventListener("pointercancel", end);
  }

  function nudgeSidebar(event: ReactKeyboardEvent<HTMLDivElement>) {
    const delta = event.key === "ArrowLeft" ? -8 : event.key === "ArrowRight" ? 8 : 0;
    if (!delta) return;
    event.preventDefault();
    commitSidebar(currentSidebarWidth() + delta);
  }

  useLayoutEffect(() => {
    if (sidebarWidth) applySidebarWidth(sidebarWidth);
    resizerRef.current?.setAttribute("aria-valuenow", String(currentSidebarWidth()));
    // Restore the saved width once; later drags update the DOM directly.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  return (
    <div
      ref={shellRef}
      className="shell"
      data-dragging={draggingSidebar || undefined}
      data-sidebar-collapsed={sidebarCollapsed || undefined}
    >
      <Sidebar
        key={isSettingsPage(page) ? "settings" : "main"}
        providers={providers}
        current={page}
        onSelect={open}
        onBack={() => open(returnTo.current)}
        demo={demo}
        collapsed={sidebarCollapsed}
        onToggleCollapsed={toggleSidebar}
      />
      <div
        ref={resizerRef}
        className="sidebar-resizer"
        role="separator"
        aria-orientation="vertical"
        aria-label="调整侧栏宽度"
        aria-valuemin={SIDEBAR_MIN}
        aria-valuemax={SIDEBAR_MAX}
        tabIndex={0}
        title="拖动调整侧栏宽度，双击恢复默认"
        onPointerDown={startSidebarDrag}
        onKeyDown={nudgeSidebar}
        onDoubleClick={resetSidebar}
      />

      <main className="workspace">
        <div className="workspace-scroll" key={current}>
          {error && <div className="notice" role="alert">{error}</div>}
          {!ready ? (
            <p className="empty" role="status">正在读取本机状态…</p>
          ) : page === "auto" ? (
            <AutoPage models={allModels} providers={providers} value={config?.settings.autoModel ?? ""}
              busy={busy !== null} onSelect={autoModel => void saveSettings({ autoModel })}
              onRefresh={demo ? undefined : () => void refreshModels()} />
          ) : page === "cloud" ? (
            <CloudAccounts
              onWorkbuddyChanged={async () => {
                wbCredits.reset();
                await Promise.all([loadWorkbuddy(true), refresh()]);
              }}
              onTraeChanged={refreshAfterTraeChange}
            />
          ) : details && provider ? (
            <Interactions provider={provider.id} onBack={() => open(provider.id)} />
          ) : page === "models" ? (
            <div className="page-content model-settings">
              <header className="page-heading">
                <h1>管理模型</h1>
                <button type="button" className="button" disabled={demo || busy !== null}
                  onClick={() => void refreshModels()}>
                  <RefreshCw size={14} aria-hidden="true" />
                  {busy === "refreshModels" ? "刷新中…" : "刷新列表"}
                </button>
              </header>
              <p className="muted">勾选的模型会显示在客户端列表中。取消勾选后，已有会话仍可使用。</p>
              <ModelList models={allModels} providers={providers} running={!!status?.running}
                saving={busy !== null} onChange={setSelectedModels} />
            </div>
          ) : page === "updates" ? (
            <UpdatePage appInfo={info} updates={updates} demo={demo} />
          ) : page === "settings" || page === "relay" ? (
            <SettingsPage
              page={page}
              demo={demo}
              theme={theme}
              onThemeChange={(next) => void changeTheme(next)}
              themeDisabled={pendingTheme !== null || (!demo && !config)}
              silentStart={config?.settings.silentStart ?? false}
              onSilentStartChange={(silentStart) => void saveSettings({ silentStart })}
              reasoningEffort={config?.settings.reasoningEffort ?? "auto"}
              onEffortChange={(reasoningEffort) => void saveSettings({ reasoningEffort })}
              settingsBusy={busy === "settings"}
              relay={config?.relay ?? null}
              onPrefsChange={(patch) => void savePrefs(patch)}
              onManageModels={() => open("models")}
              relayBusy={busy === "prefs"}
              version={info?.version}
              updateBusy={updates.busy}
              onCheckUpdate={() => { open("updates"); void updates.check(); }}
            />
          ) : provider && provider.id === "workbuddy" ? (
            <WorkBuddyPage
              provider={provider}
              status={status}
              wb={wb}
              usage={wbCredits.usage}
              checkin={wbCredits.checkin}
              onClaimed={() => {
                void refreshCloudUsage("workbuddy", true);
                return wbCredits.sync(true);
              }}
              modelList={providerList}
              busy={busy}
              onDetails={() => open(provider.id + "/interactions")}
              onToggleEnabled={(enabled) => void setProviderEnabled(provider.id, enabled)}
              onToggleCheckin={(autoCheckin) =>
                void setProviderCheckin(provider.id, autoCheckin)
              }
              onReconnect={loadWorkbuddy}
              onSaveAuth={saveWorkbuddyAuth}
              onLogin={loginWorkbuddy}
            />
          ) : provider && provider.id === "trae" ? (
            <ProviderPage
              provider={provider}
              credential={credential}
              modelList={providerList}
              status={status}
              busy={busy}
              onDetails={() => open(provider.id + "/interactions")}
              onToggleEnabled={(enabled) => void setProviderEnabled(provider.id, enabled)}
              onToggleCheckin={(autoCheckin) =>
                void setProviderCheckin(provider.id, autoCheckin)
              }
              checkin={checkin}
              usage={traeBalance.usage}
              checkinBusy={busy === "checkin" || busy === "provider"}
              onCheckinNow={() => void runCheckin()}
            />
          ) : (
            <OverviewPage
              status={status}
              config={config}
              modelCounts={modelCounts}
              busy={busy}
              onToggleRelay={() => void toggleRelay()}
              wb={wb}
              onAuthorize={() => void authorizeWorkbuddy()}
              onLogin={() => void loginWorkbuddy().catch(() => {})}
              onCreateKey={createAccessKey}
              onDeleteKey={deleteAccessKey}
              onOpenProvider={open}
            />
          )}
        </div>
      </main>
    </div>
  );
}

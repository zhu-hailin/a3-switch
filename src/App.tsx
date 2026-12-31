import { useFeedback } from "./components/Feedback";
import { sortModels } from "./modelOrder";
import { Interactions } from "./components/Interactions";
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type PointerEvent as ReactPointerEvent, type KeyboardEvent as ReactKeyboardEvent } from "react";
import { primeProviderUsage, useUsage } from "./useCredits";
import { RefreshCw } from "lucide-react";
import {
  appInfo,
  configGet,
  credentialInfo,
  inTauri,
  keyCreate,
  keyDelete,
  modelDirectory,
  type ModelDirectory,
  providerUpdate,
  providerUsage,
  relayPrefsUpdate,
  relayStart,
  relayStatus,
  relayStop,
  settingsUpdate,
  workbuddyUsage,
  workbuddySetAuth,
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
import { useAccountSwitches, useDirectoryChanges } from "./components/ProviderActivity";
import { CloudAccounts } from "./components/CloudAccounts";
import { CheckinPage } from "./components/CheckinPage";
import { VirtualDevicesPage } from "./components/VirtualDevicesPage";
import { prefetchCloudUsage } from "./cloudUsageCache";
import { UpdatePage, useUpdates } from "./components/UpdatePage";
import { UpdatePrompt } from "./components/UpdatePrompt";
import { WorkBuddyPage } from "./components/WorkBuddyPage";
import {
  createPreviewKey,
  demoConfig,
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

export type UsageView = { updatedAt?: number; stale?: boolean; balance: number | null; quota: number | null };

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
const fetchWorkbuddyUsage = async (): Promise<UsageView> => {
  const raw = await workbuddyUsage();
  return { balance: raw.balance ?? null, quota: raw.quota ?? null };
};

/**
 * Warm the provider-page quota cache in the background right after launch.
 * The UI paints the last confirmed numbers from localStorage first and only
 * swaps them when the official value arrives, so the meter never flickers.
 */
async function prefetchProviderUsage() {
  const tasks: Promise<unknown>[] = [
    fetchTraeUsage()
      .then((usage) => {
        if (usage.balance != null) primeProviderUsage("trae", usage);
      })
      .catch(() => undefined),
    fetchWorkbuddyUsage()
      .then((usage) => {
        if (usage.balance != null) primeProviderUsage("workbuddy", usage);
      })
      .catch(() => undefined),
  ];
  await Promise.all(tasks);
}

// Ordinary reads join the in-flight request. A switch invalidates both the
// old rows and their pending response before any other account work starts.
function useModelDirectory(provider: "trae" | "workbuddy", initial: ModelInfo[], status: WorkBuddyStatus | null = null) {
  const [snapshot, setSnapshot] = useState<ModelDirectory>({ models: initial, workbuddy: status, warning: null });
  const pending = useRef<Promise<string | null> | null>(null);
  const load = useCallback((mode: "read" | "force" | "changed" = "read") => {
    if (mode === "read" && pending.current) return pending.current;
    if (mode === "changed") setSnapshot({ models: [], workbuddy: null, warning: null });
    const request: Promise<string | null> = modelDirectory(provider, mode === "force").then(next => {
      if (pending.current !== request) return null;
      setSnapshot(prev => {
        const models = JSON.stringify(prev.models) === JSON.stringify(next.models) ? prev.models : next.models;
        return { ...next, models };
      });
      return next.workbuddy?.failure ?? next.warning;
    }).catch(error => {
      if (pending.current !== request) return null;
      console.warn(provider, "模型目录读取失败", error);
      setSnapshot({ models: [], workbuddy: null, warning: message(error) });
      return message(error);
    }).finally(() => {
      if (pending.current === request) pending.current = null;
    });
    pending.current = request;
    return request;
  }, [provider]);
  return [snapshot, load] as const;
}

export default function App() {
  const demo = !inTauri();
  const updates = useUpdates(demo);
  const returnTo = useRef("overview");

  const [status, setStatus] = useState<RelayStatus | null>(demo ? demoStatus : null);
  const [config, setConfig] = useState<AppConfig | null>(demo ? demoConfig : null);
  const [credential, setCredential] = useState<CredentialInfo | null>(
    demo ? demoCredential : null
  );
  const [{ models }, loadTraeModels] = useModelDirectory("trae", demo ? demoModels : []);
  const [navDirection, setNavDirection] = useState<"up" | "down">();
  const [current, setCurrent] = useState(() => {
    const hash = window.location.hash.replace(/^#/, "");
    return hash || "overview";
  });
  const [busy, setBusy] = useState<string | null>(null);
  const { notify } = useFeedback();
  const [ready, setReady] = useState(demo);
  const [previewTheme, setPreviewTheme] = useState(readPreviewTheme);
  const [sidebarWidth, setSidebarWidth] = useState(readSidebarWidth);
  const [sidebarCollapsed, setSidebarCollapsed] = useState(readSidebarCollapsed);
  const [draggingSidebar, setDraggingSidebar] = useState(false);
  const [pendingTheme, setPendingTheme] = useState<Theme | null>(null);
  const [info, setInfo] = useState<AppInfo | null>(null);
  const traeBalance = useUsage("trae", fetchTraeUsage, current === "trae" && !!credential);
  const [{ models: wbModels, workbuddy: wb }, loadWorkbuddy] =
    useModelDirectory("workbuddy", demo ? demoWbModels : [], demo ? demoWb : null);
  const retryWorkbuddy = useCallback(async () => { await loadWorkbuddy(); }, [loadWorkbuddy]);
  const wbUsage = useUsage(
    "workbuddy",
    workbuddyUsage,
    current === "workbuddy" && !!wb?.configured && !wb.failure
  );
  const allModels = useMemo(() => sortModels([...models, ...wbModels]), [models, wbModels]);
  const savedTheme = config?.settings.theme === "dark" ? "dark" : "light";
  const theme = pendingTheme ?? (demo ? previewTheme : savedTheme);

  useEffect(() => {
    if (!demo) {
      prefetchCloudUsage();
      void prefetchProviderUsage();
    }
  }, [demo]);

  useLayoutEffect(() => {
    document.documentElement.dataset.theme = theme;
  }, [theme]);

  async function changeTheme(next: Theme) {
    if (next === theme || pendingTheme) return;
    if (demo) {
      setPreviewTheme(next);
      try {
        window.localStorage.setItem(previewThemeKey, next);
      } catch {
        notify("error", "操作失败", "浏览器无法记住主题设置。");
      }
      return;
    }

    setPendingTheme(next);
    try {
      const settings = await settingsUpdate({ theme: next });
      setConfig((previous) => previous ? { ...previous, settings } : previous);
    } catch (e) {
      notify("error", "保存主题失败", message(e));
    } finally {
      setPendingTheme(null);
    }
  }

  /** Keep the hash in step so a view can be linked and reloaded. */
  const open = useCallback((target: string, direction?: "up" | "down") => {
    if (target === current) return;
    if (isSettingsPage(target) && !isSettingsPage(current)) returnTo.current = current;
    setNavDirection(direction);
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

  const loadSlow = useCallback(() => {
    void credentialInfo()
      .then(setCredential)
      .catch(() => setCredential(null));
    void loadTraeModels();
    void appInfo()
      .then(setInfo)
      .catch(() => setInfo(null));
    void loadWorkbuddy();
  }, [loadWorkbuddy, loadTraeModels]);

  useEffect(() => {
    if (demo) return;
    let live = true;
    (async () => {
      try {
        await refresh();
        if (live) loadSlow();
      } catch (e) {
        if (live) notify("error", "读取本机状态失败", message(e));
      } finally {
        if (live) setReady(true);
      }
    })();
    return () => {
      live = false;
    };
  }, [demo, refresh, loadSlow]);

  const traeEnabled = config?.providers.some(p => p.id === "trae" && p.enabled);
  const wbEnabled = config?.providers.some(p => p.id === "workbuddy" && p.enabled);
  const changes = useDirectoryChanges();
  const seen = useRef(changes);
  useEffect(() => {
    const prev = seen.current;
    seen.current = changes;
    if (demo || document.visibilityState !== "visible") return;
    if (traeEnabled && changes.trae > prev.trae) void loadTraeModels();
    if (wbEnabled && changes.workbuddy > prev.workbuddy) void loadWorkbuddy();
  }, [demo, changes, traeEnabled, wbEnabled, loadTraeModels, loadWorkbuddy]);
  useEffect(() => {
    if (demo || (!traeEnabled && !wbEnabled)) return;
    const pull = () => {
      if (document.visibilityState !== "visible") return;
      if (traeEnabled) void loadTraeModels();
      if (wbEnabled) void loadWorkbuddy();
    };
    // Restoring the window usually fires both events.
    let resume: number | undefined;
    const schedule = () => {
      window.clearTimeout(resume);
      resume = window.setTimeout(pull, 150);
    };
    document.addEventListener("visibilitychange", schedule);
    window.addEventListener("focus", schedule);
    return () => {
      window.clearTimeout(resume);
      document.removeEventListener("visibilitychange", schedule);
      window.removeEventListener("focus", schedule);
    };
  }, [demo, traeEnabled, wbEnabled, loadTraeModels, loadWorkbuddy]);

  const toggleRelay = async () => {
    setBusy("relay");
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
      notify("error", "转接服务操作失败", message(e));
    } finally {
      setBusy(null);
    }
  };

  const refreshAfterWorkbuddyChange = async () => {
    wbUsage.reset();
    await Promise.all([loadWorkbuddy("changed"), refresh()]);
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
    await refreshAfterWorkbuddyChange();
  };

  const authorizeWorkbuddy = async () => {
    setBusy("authorize");
    try {
      await saveWorkbuddyAuth(null);
    } catch (e) {
      notify("error", "WorkBuddy 授权失败", message(e));
      open("workbuddy");
    } finally {
      setBusy(null);
    }
  };

  const refreshAfterTraeChange = async () => {
    traeBalance.reset();
    const directory = loadTraeModels("changed");
    try {
      setCredential(await credentialInfo());
    } catch {
      setCredential(null);
    }
    const [failure] = await Promise.all([directory, refresh()]);
    if (failure) notify("error", "刷新 Trae 目录失败", failure);
  };

  /** Browser login issues both accessToken and refreshToken so renewal can work. */
  const loginWorkbuddy = async () => {
    setBusy("login");
    try {
      await workbuddyLogin();
      await refreshAfterWorkbuddyChange();
    } finally {
      setBusy(null);
    }
  };

  const savePrefs = async (patch: Partial<RelayPrefs>) => {
    setBusy("prefs");
    try {
      const relay = await relayPrefsUpdate(patch);
      setConfig((previous) => (previous ? { ...previous, relay } : previous));
    } catch (e) {
      notify("error", "保存转接设置失败", message(e));
    } finally {
      setBusy(null);
    }
  };

  const saveSettings = async (patch: Partial<Settings>) => {
    setBusy("settings");
    try {
      const settings = demo && config ? { ...config.settings, ...patch } : await settingsUpdate(patch);
      setConfig((previous) => (previous ? { ...previous, settings } : previous));
    } catch (e) {
      notify("error", "保存设置失败", message(e));
    } finally {
      setBusy(null);
    }
  };

  const switches = useAccountSwitches();
  const lastSwitches = useRef(switches);
  useEffect(() => {
    const previous = lastSwitches.current;
    lastSwitches.current = switches;
    if (switches.trae > previous.trae) void refreshAfterTraeChange().catch(e => notify("error", "刷新 Trae 账号失败", message(e)));
    if (switches.workbuddy > previous.workbuddy) {
      void refreshAfterWorkbuddyChange().catch(e => notify("error", "刷新 WorkBuddy 账号失败", message(e)));
    }
  }, [switches]);

  const setProviderEnabled = async (id: string, enabled: boolean) => {
    setBusy("provider");
    try {
      await providerUpdate(id, { enabled });
      await refresh();
    } catch (e) {
      notify("error", "更新供应商状态失败", message(e));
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
      notify("error", "保存模型选择失败", message(e));
      await refresh().catch(() => undefined);
    } finally {
      setBusy(null);
    }
  }, [demo, refresh]);

  async function refreshModels() {
    setBusy("refreshModels");
    try {
      const [trae, workbuddy] = await Promise.all([loadTraeModels("force"), loadWorkbuddy("force")]);
      if (trae) notify("error", "Trae 刷新失败", trae);
      if (workbuddy) notify("error", "WorkBuddy 刷新失败", workbuddy);
    } finally {
      setBusy(null);
    }
  }

  const details = current.endsWith("/interactions");
  const providers = useMemo(() => config?.providers ?? [], [config]);
  const provider = providers.find((p) => p.id === current.split("/")[0]) ?? null;
  const page = current === "auto" || current === "cloud" || current === "checkin" || current === "devices" || isSettingsPage(current) ? current : provider?.id ?? "overview";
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
        onBack={() => open(returnTo.current, "up")}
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
        <div className="workspace-scroll" key={current} data-nav-direction={navDirection}>
          {!ready ? (
            <p className="empty" role="status">正在读取本机状态…</p>
          ) : page === "auto" ? (
            <AutoPage models={allModels} providers={providers} value={config?.settings.autoModel ?? ""}
              busy={busy !== null} onSelect={autoModel => void saveSettings({ autoModel })}
              onRefresh={demo ? undefined : () => void refreshModels()} />
          ) : page === "checkin" ? (
            <CheckinPage />
          ) : page === "devices" ? (
            <VirtualDevicesPage />
          ) : page === "cloud" ? (
            <CloudAccounts
              providers={providers}
              onToggleSwitch={async (id, autoSwitch) => {
                await providerUpdate(id, { autoSwitch });
                await refresh();
              }}
              onWorkbuddyChanged={refreshAfterWorkbuddyChange}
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
              lightweight={config?.settings.lightweight ?? false}
              onLightweightChange={(lightweight) => void saveSettings({ lightweight })}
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
              usage={wbUsage.usage}
              modelList={providerList}
              busy={busy}
              onDetails={() => open(provider.id + "/interactions")}
              onToggleEnabled={(enabled) => void setProviderEnabled(provider.id, enabled)}
              onReconnect={retryWorkbuddy}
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
              usage={traeBalance.usage}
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
              onLogin={() => void loginWorkbuddy().catch(e => notify("error", "WorkBuddy 登录失败", message(e)))}
              onCreateKey={createAccessKey}
              onDeleteKey={deleteAccessKey}
              onOpenProvider={open}
            />
          )}
        </div>
      </main>
      <UpdatePrompt
        demo={demo}
        currentVersion={info?.version}
        onOpenDetails={() => open("updates")}
      />
    </div>
  );
}

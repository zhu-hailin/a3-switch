import { useCallback, useEffect, useLayoutEffect, useState } from "react";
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
  workbuddyCheckinNow,
  type AppConfig,
  type AppInfo,
  type CredentialInfo,
  type ModelInfo,
  type RelayPrefs,
  type RelayStatus,
  type WorkBuddyCheckin,
  type WorkBuddyStatus,
} from "./bindings";
import { OverviewPage } from "./components/OverviewPage";
import { ProviderPage } from "./components/ProviderPage";
import { SettingsPage, type Theme } from "./components/SettingsPage";
import { Sidebar } from "./components/Sidebar";
import { WorkBuddyPage } from "./components/WorkBuddyPage";
import {
  createPreviewKey,
  demoConfig,
  demoCredential,
  demoModels,
  demoStatus,
} from "./demo";

const previewThemeKey = "a3switch.preview.theme";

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

export type CheckinView = { checkedIn: boolean; credits: number; enable: boolean };
export type UsageView = { balance: number | null; quota: number | null };

/** Trae returns snake_case payloads; read them defensively. */
function parseCheckin(raw: Record<string, unknown>): CheckinView {
  return {
    checkedIn: raw.checked_in === true,
    credits: Number(raw.credits ?? 0),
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

export default function App() {
  const demo = !inTauri();

  const [status, setStatus] = useState<RelayStatus | null>(demo ? demoStatus : null);
  const [config, setConfig] = useState<AppConfig | null>(demo ? demoConfig : null);
  const [credential, setCredential] = useState<CredentialInfo | null>(
    demo ? demoCredential : null
  );
  const [models, setModels] = useState<ModelInfo[]>(demo ? demoModels : []);
  const [current, setCurrent] = useState(() => {
    const hash = window.location.hash.replace(/^#/, "");
    return hash || "overview";
  });
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [ready, setReady] = useState(demo);
  const [previewTheme, setPreviewTheme] = useState(readPreviewTheme);
  const [pendingTheme, setPendingTheme] = useState<Theme | null>(null);
  const [info, setInfo] = useState<AppInfo | null>(null);
  const [checkin, setCheckin] = useState<CheckinView | null>(null);
  const [usage, setUsage] = useState<UsageView | null>(null);
  const [wb, setWb] = useState<WorkBuddyStatus | null>(null);
  const [wbModels, setWbModels] = useState<ModelInfo[]>([]);
  const [wbCheckin, setWbCheckin] = useState<WorkBuddyCheckin | null>(null);
  const savedTheme = config?.settings.theme === "dark" ? "dark" : "light";
  const theme = pendingTheme ?? (demo ? previewTheme : savedTheme);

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
    setCurrent(target);
    try {
      window.history.replaceState(null, "", `#${target}`);
    } catch {
      /* the Tauri window may not expose history state; the view still changes */
    }
  }, []);

  const refresh = useCallback(async () => {
    const [nextStatus, nextConfig] = await Promise.all([relayStatus(), configGet()]);
    setStatus(nextStatus);
    setConfig(nextConfig);
  }, []);

  const loadCommerce = useCallback(async () => {
    try {
      setCheckin(parseCheckin(await checkinStatus()));
    } catch {
      setCheckin(null);
    }
    try {
      setUsage(parseUsage(await providerUsage()));
    } catch {
      setUsage(null);
    }
  }, []);

  /**
   * WorkBuddy keeps its own account, quota and model list. Loading it into the
   * same state as Trae's is what made its page display Trae's credits.
   */
  const loadWorkbuddy = useCallback(async () => {
    try {
      const status = await workbuddyStatus();
      setWb(status);
      if (status.configured) {
        setWbModels(await workbuddyModels());
      } else {
        setWbModels([]);
      }
    } catch {
      setWb(null);
      setWbModels([]);
    }
  }, []);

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
    void loadCommerce();
    void loadWorkbuddy();
  }, [loadCommerce, loadWorkbuddy]);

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
      }
      await refresh();
    } catch (e) {
      setError(message(e));
    } finally {
      setBusy(null);
    }
  };

  /** Claim WorkBuddy credits now and reflect the result on the page. */
  const runWorkbuddyCheckin = async () => {
    const outcome = await workbuddyCheckinNow();
    setWbCheckin(outcome);
    return outcome;
  };

  /** Save pasted WorkBuddy credentials; throws so the form can show the reason. */
  const saveWorkbuddyAuth = async (input: {
    accessToken: string;
    refreshToken: string;
    uid?: string;
    domain?: string;
  }) => {
    await workbuddySetAuth(input);
    await loadWorkbuddy();
    // A working WorkBuddy also means new models, and its routes only exist
    // while the provider is enabled.
    const entry = config?.providers.find((p) => p.id === "workbuddy");
    if (entry && !entry.enabled) {
      await providerUpdate("workbuddy", { enabled: true });
      await refresh();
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

  const saveSilentStart = async (silentStart: boolean) => {
    setBusy("settings");
    setError(null);
    try {
      const settings = await settingsUpdate({ silentStart });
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
      await loadCommerce();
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
      // Turning the switch on should pay off right away, not next launch.
      if (autoCheckin) {
        try {
          await checkinNow();
        } catch (e) {
          setError("自动签到开启，但本次签到失败：" + message(e));
        }
        await loadCommerce();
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

  const setSelectedModels = async (id: string, ids: string[]) => {
    // Optimistic: the list is the thing being clicked, so it should move now.
    setConfig((prev) =>
      prev
        ? {
            ...prev,
            providers: prev.providers.map((p) =>
              p.id === id ? { ...p, selectedModels: ids } : p
            ),
          }
        : prev
    );
    setError(null);
    try {
      await providerUpdate(id, { selectedModels: ids });
    } catch (e) {
      setError(message(e));
      await refresh().catch(() => undefined);
    }
  };

  const provider = config?.providers.find((p) => p.id === current) ?? null;
  const providers = config?.providers ?? [];
  const page = current === "settings" ? "settings" : provider?.id ?? "overview";

  return (
    <div className="shell">
      <Sidebar
        providers={providers}
        current={page}
        onSelect={open}
        demo={demo}
      />

      <main className="workspace">
        <div className="workspace-scroll" key={page}>
          {error && <div className="notice" role="alert">{error}</div>}
          {!ready ? (
            <p className="empty" role="status">正在读取本机状态…</p>
          ) : page === "settings" ? (
            <SettingsPage
              demo={demo}
              theme={theme}
              onThemeChange={(next) => void changeTheme(next)}
              themeDisabled={pendingTheme !== null || (!demo && !config)}
              silentStart={config?.settings.silentStart ?? false}
              onSilentStartChange={(value) => void saveSilentStart(value)}
              silentBusy={busy === "settings"}
              relay={config?.relay ?? null}
              onPrefsChange={(patch) => void savePrefs(patch)}
              relayBusy={busy === "prefs"}
              appInfo={
                info ??
                (demo
                  ? { name: "A3Switch", version: "预览", platform: "browser" }
                  : null)
              }
            />
          ) : provider && provider.id === "workbuddy" ? (
            <WorkBuddyPage
              provider={provider}
              status={status}
              wb={wb}
              models={wbModels}
              busy={busy}
              lastCheckin={wbCheckin}
              onToggleEnabled={(enabled) => void setProviderEnabled(provider.id, enabled)}
              onToggleCheckin={(autoCheckin) =>
                void setProviderCheckin(provider.id, autoCheckin)
              }
              onCheckinNow={runWorkbuddyCheckin}
              onSelectModels={(ids) => void setSelectedModels(provider.id, ids)}
              onSaveAuth={saveWorkbuddyAuth}
            />
          ) : provider ? (
            <ProviderPage
              provider={provider}
              credential={credential}
              models={models}
              status={status}
              busy={busy}
              onToggleEnabled={(enabled) => void setProviderEnabled(provider.id, enabled)}
              onToggleCheckin={(autoCheckin) =>
                void setProviderCheckin(provider.id, autoCheckin)
              }
              checkin={checkin}
              usage={usage}
              checkinBusy={busy === "checkin" || busy === "provider"}
              onCheckinNow={() => void runCheckin()}
              onSelectModels={(ids) => void setSelectedModels(provider.id, ids)}
            />
          ) : (
            <OverviewPage
              status={status}
              config={config}
              modelCounts={{ trae: models.length, workbuddy: wbModels.length }}
              busy={busy}
              onToggleRelay={() => void toggleRelay()}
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

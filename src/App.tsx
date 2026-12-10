import { useCallback, useEffect, useLayoutEffect, useState } from "react";
import {
  configGet,
  credentialInfo,
  inTauri,
  keyCreate,
  keyDelete,
  listModels,
  providerUpdate,
  relayStart,
  relayStatus,
  relayStop,
  settingsUpdate,
  type AppConfig,
  type CredentialInfo,
  type ModelInfo,
  type RelayStatus,
} from "./bindings";
import { OverviewPage } from "./components/OverviewPage";
import { ProviderPage } from "./components/ProviderPage";
import { SettingsPage, type Theme } from "./components/SettingsPage";
import { Sidebar } from "./components/Sidebar";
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

  const loadSlow = useCallback(() => {
    void credentialInfo()
      .then(setCredential)
      .catch(() => setCredential(null));
    void listModels()
      .then(setModels)
      .catch(() => setModels([]));
  }, []);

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
            />
          ) : provider ? (
            <ProviderPage
              provider={provider}
              credential={credential}
              models={models}
              status={status}
              busy={busy}
              onToggleEnabled={(enabled) => void setProviderEnabled(provider.id, enabled)}
              onSelectModels={(ids) => void setSelectedModels(provider.id, ids)}
            />
          ) : (
            <OverviewPage
              status={status}
              config={config}
              modelCount={models.length}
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

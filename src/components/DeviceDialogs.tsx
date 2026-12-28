import { useCallback, useEffect, useState } from "react";
import { createPortal } from "react-dom";
import { Check, CircleAlert, LoaderCircle, RefreshCw, X } from "lucide-react";
import {
  inTauri,
  type DeviceAccountBrief,
  virtualDevicesBind,
  virtualDevicesCreateSpare,
  virtualDevicesOverview,
  type DevicesOverview,
  type VirtualDeviceView,
} from "../bindings";
import { PlatformGlyph, normalizePlatform, platformLabel } from "./PlatformGlyph";
import "./device-dialogs.css";

export function stateText(state: VirtualDeviceView["state"]): string {
  return state === "active" ? "使用中" : state === "disabled" ? "已停用" : "已归档";
}

export function todayText(device: VirtualDeviceView): string {
  const today = device.today;
  if (!today || (!today.outcome && today.checkedIn == null && today.didCheckedIn == null)) {
    return "今日尚未查询";
  }
  switch (today.outcome) {
    case "claimed":
      return `今日已签到${today.reward ? ` +${today.reward}` : ""}`;
    case "already":
      return "本账号今日已签到";
    case "device":
      return "本设备今日已被其他账号签到";
    case "error":
      return "今日签到失败";
    default:
      if (today.checkedIn === true) return "本账号今日已签到";
      if (today.checkedIn === false && today.didCheckedIn === true) return "本设备今日已被其他账号签到";
      if (today.checkedIn === false) return "今日可签到";
      return "今日尚未查询";
  }
}

export function todayTone(device: VirtualDeviceView): "ok" | "warn" | "muted" | "bad" {
  const today = device.today;
  if (!today || (!today.outcome && today.checkedIn == null && today.didCheckedIn == null)) return "muted";
  if (today.outcome === "claimed" || today.checkedIn === true) return "ok";
  if (today.outcome === "device" || today.didCheckedIn === true) return "warn";
  if (today.outcome === "error") return "bad";
  return "muted";
}

function when(iso: string | null): string {
  if (!iso) return "—";
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return iso;
  return date.toLocaleString("zh-CN", { hour12: false, year: "numeric", month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit" });
}

function errText(cause: unknown): string {
  if (cause instanceof Error) return cause.message;
  if (typeof cause === "string") return cause;
  return "操作失败";
}

// --- modal shell ----------------------------------------------------------------

function Modal({
  title,
  subtitle,
  onClose,
  children,
  width = 460,
}: {
  title: string;
  subtitle?: string;
  onClose: () => void;
  children: React.ReactNode;
  width?: number;
}) {
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);
  return createPortal(
    <div
      className="dlg-backdrop"
      onMouseDown={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <div className="dlg" role="dialog" aria-modal="true" aria-label={title} style={{ maxWidth: width }}>
        <header className="dlg-head">
          <div>
            <h2>{title}</h2>
            {subtitle && <p>{subtitle}</p>}
          </div>
          <button type="button" className="dlg-close" aria-label="关闭" onClick={onClose}>
            <X size={16} aria-hidden="true" />
          </button>
        </header>
        {children}
      </div>
    </div>,
    document.body,
  );
}

// --- create device / assign to an account ------------------------------------

export type NewDeviceDialogProps = {
  /** When set, the created (or chosen spare) device is bound to this account. */
  uid?: string;
  nickname?: string;
  /** Current pool, used to offer existing free devices. */
  devices?: VirtualDeviceView[];
  onClose: () => void;
  onDone: (overview: DevicesOverview) => void;
};

export function NewDeviceDialog({ uid, nickname, devices = [], onClose, onDone }: NewDeviceDialogProps) {
  const spares = devices.filter((d) => d.state === "active" && !d.boundUid);
  const [mode, setMode] = useState<"new" | "existing">(uid && spares.length > 0 ? "existing" : "new");
  const [spareId, setSpareId] = useState<string>(spares[0]?.id ?? "");
  const [platform, setPlatform] = useState<"windows" | "macos">("windows");
  const [name, setName] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const assigning = Boolean(uid);

  const submit = async (event: React.FormEvent) => {
    event.preventDefault();
    if (busy) return;
    if (!inTauri()) {
      setError("请在桌面应用中使用。");
      return;
    }
    setBusy(true);
    setError(null);
    try {
      if (mode === "existing" && uid) {
        const target = spares.find((d) => d.id === spareId);
        if (!target) throw new Error("请选择一台空闲设备。");
        const next = await virtualDevicesBind(target.id, uid);
        onDone(next);
        return;
      }
      // Read the pool fresh right before creating so the diff below cannot be
      // fooled by a stale or not-yet-loaded `devices` prop.
      const beforeOverview = await virtualDevicesOverview();
      const before = new Set(beforeOverview.devices.map((d) => d.id));
      const next = await virtualDevicesCreateSpare(platform, name.trim() || undefined);
      let overview = next;
      if (uid) {
        const created = next.devices.find((d) => !before.has(d.id));
        if (!created) throw new Error("设备已创建，但没有找到它的记录。");
        overview = await virtualDevicesBind(created.id, uid);
      }
      onDone(overview);
    } catch (cause) {
      setError(errText(cause));
    } finally {
      setBusy(false);
    }
  };

  const title = assigning ? `为「${nickname || "Trae 账号"}」分配虚拟设备` : "新建设备";
  const subtitle = assigning
    ? "Trae 账号有了虚拟设备后才能签到。这台设备会固定给该账号使用。"
    : "选择设备类型，创建后可以分配给任意 Trae 账号。";

  return (
    <Modal title={title} subtitle={subtitle} onClose={onClose}>
      <form className="dlg-form" onSubmit={(event) => void submit(event)}>
        {assigning && (
          <div className="dlg-device-warning" role="note">
            <CircleAlert size={16} aria-hidden="true" />
            <div>
              <strong>请勿擅自更换已绑定的设备（虚拟/真实）</strong>
              <p>账号与设备一经绑定请保持固定，绑定前请确认设备类型与归属无误。频繁更换已绑定的虚拟或真实设备可能触发平台风控、导致签到或账号受限。</p>
            </div>
          </div>
        )}
        {assigning && spares.length > 0 && (
          <div className="dlg-section">
            <p className="dlg-label">使用空闲设备</p>
            <div className="dlg-spares" role="radiogroup" aria-label="空闲设备">
              {spares.map((device) => (
                <button
                  key={device.id}
                  type="button"
                  role="radio"
                  aria-checked={mode === "existing" && spareId === device.id}
                  className="dlg-spare"
                  data-selected={mode === "existing" && spareId === device.id}
                  onClick={() => {
                    setMode("existing");
                    setSpareId(device.id);
                  }}
                >
                  <PlatformGlyph platform={device.profile.deviceType} size={16} />
                  <span className="dlg-spare-name">{device.name}</span>
                  <span className="dlg-spare-meta">{platformLabel(device.profile.deviceType)} · 空闲</span>
                  {mode === "existing" && spareId === device.id && <Check size={15} aria-hidden="true" />}
                </button>
              ))}
              <button
                type="button"
                role="radio"
                aria-checked={mode === "new"}
                className="dlg-spare"
                data-selected={mode === "new"}
                onClick={() => setMode("new")}
              >
                <span className="dlg-plus" aria-hidden="true">＋</span>
                <span className="dlg-spare-name">新建设备</span>
                <span className="dlg-spare-meta">另行创建一台</span>
                {mode === "new" && <Check size={15} aria-hidden="true" />}
              </button>
            </div>
          </div>
        )}

        {mode === "new" && (
          <>
            <div className="dlg-section">
              <p className="dlg-label">设备类型</p>
              <div className="dlg-platforms" role="radiogroup" aria-label="设备类型">
                <button
                  type="button"
                  role="radio"
                  aria-checked={platform === "windows"}
                  className="dlg-platform"
                  data-selected={platform === "windows"}
                  onClick={() => setPlatform("windows")}
                >
                  <PlatformGlyph platform="windows" size={30} />
                  <span className="dlg-platform-name">Windows</span>
                  <span className="dlg-platform-sub">Windows 11</span>
                </button>
                <button
                  type="button"
                  role="radio"
                  aria-checked={platform === "macos"}
                  className="dlg-platform"
                  data-selected={platform === "macos"}
                  onClick={() => setPlatform("macos")}
                >
                  <PlatformGlyph platform="macos" size={32} />
                  <span className="dlg-platform-name">macOS</span>
                  <span className="dlg-platform-sub">macOS 15.2</span>
                </button>
              </div>
            </div>
            <div className="dlg-section">
              <label className="dlg-label" htmlFor="dlg-device-name">设备名称（可选）</label>
              <input
                id="dlg-device-name"
                className="dlg-input"
                value={name}
                maxLength={32}
                autoFocus
                placeholder={platform === "macos" ? "例如：我的 MacBook" : "例如：办公室电脑"}
                onChange={(event) => setName(event.target.value)}
              />
            </div>
          </>
        )}

        {error && (
          <p className="dlg-error" role="alert">
            <CircleAlert size={14} aria-hidden="true" />
            {error}
          </p>
        )}

        <footer className="dlg-actions">
          <button type="button" className="button" onClick={onClose} disabled={busy}>
            {assigning ? "稍后再说" : "取消"}
          </button>
          <button
            type="submit"
            className="button button-primary"
            disabled={busy || (mode === "existing" && !spareId)}
          >
            {busy ? <LoaderCircle size={14} className="vdv-spin" aria-hidden="true" /> : null}
            {busy ? "处理中…" : assigning ? (mode === "existing" ? "分配" : "创建并分配") : "创建"}
          </button>
        </footer>
      </form>
    </Modal>
  );
}

// --- info dialog ------------------------------------------------------------------

export type AssignSpareDialogProps = {
  device: VirtualDeviceView;
  accounts: DeviceAccountBrief[];
  onClose: () => void;
  onDone: (overview: DevicesOverview) => void;
};

/** Pick one waiting Trae account for an existing free device. */
export function AssignSpareDialog({ device, accounts, onClose, onDone }: AssignSpareDialogProps) {
  const [uid, setUid] = useState(accounts[0]?.uid ?? "");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const submit = async (event: React.FormEvent) => {
    event.preventDefault();
    if (busy || !uid) return;
    if (!inTauri()) {
      setError("请在桌面应用中使用。");
      return;
    }
    setBusy(true);
    setError(null);
    try {
      onDone(await virtualDevicesBind(device.id, uid));
    } catch (cause) {
      setError(errText(cause));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Modal title="分配虚拟设备" subtitle={`把「${device.name}」固定分配给一个 Trae 账号。`} onClose={onClose}>
      <form className="dlg-form" onSubmit={(event) => void submit(event)}>
        {accounts.length > 0 && (
          <div className="dlg-device-warning" role="note">
            <CircleAlert size={16} aria-hidden="true" />
            <div>
              <strong>请勿擅自更换已绑定的设备（虚拟/真实）</strong>
              <p>设备一旦分配给账号即固定使用，请不要随意解绑或改换为其他虚拟/真实设备。</p>
            </div>
          </div>
        )}
        {accounts.length === 0 ? (
          <p className="dlg-hint">所有 Trae 账号都已经有虚拟设备了。</p>
        ) : (
          <div className="dlg-section">
            <p className="dlg-label">选择账号</p>
            <div className="dlg-spares" role="radiogroup" aria-label="选择 Trae 账号">
              {accounts.map((account) => (
                <button
                  key={account.uid}
                  type="button"
                  role="radio"
                  aria-checked={uid === account.uid}
                  className="dlg-spare"
                  data-selected={uid === account.uid}
                  onClick={() => setUid(account.uid)}
                >
                  <span className="dlg-spare-name">{account.nickname}</span>
                  {account.active && <span className="dlg-spare-meta">当前使用</span>}
                  {uid === account.uid && <Check size={15} aria-hidden="true" />}
                </button>
              ))}
            </div>
          </div>
        )}
        {error && (
          <p className="dlg-error" role="alert">
            <CircleAlert size={14} aria-hidden="true" />
            {error}
          </p>
        )}
        <footer className="dlg-actions">
          <button type="button" className="button" onClick={onClose} disabled={busy}>取消</button>
          <button type="submit" className="button button-primary" disabled={busy || !uid}>
            {busy ? <LoaderCircle size={14} className="vdv-spin" aria-hidden="true" /> : null}
            {busy ? "分配中…" : "分配"}
          </button>
        </footer>
      </form>
    </Modal>
  );
}

export type DeviceInfoDialogProps = {
  deviceId: string;
  /** Optional fresher copy from the parent, used until the dialog loads its own. */
  initial?: VirtualDeviceView | null;
  onClose: () => void;
  onUpdated?: (overview: DevicesOverview) => void;
};

function InfoRow({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <div className="dlg-info-row">
      <dt>{label}</dt>
      <dd>{children}</dd>
    </div>
  );
}

/** Read-only (plus live re-query) view of one virtual device. */
export function DeviceInfoDialog({ deviceId, initial, onClose, onUpdated }: DeviceInfoDialogProps) {
  const [device, setDevice] = useState<VirtualDeviceView | null>(initial ?? null);
  const [busy, setBusy] = useState(!initial);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(async (quiet = false) => {
    if (!inTauri()) {
      setBusy(false);
      return;
    }
    if (!quiet) setBusy(true);
    try {
      const overview = await virtualDevicesOverview();
      const found = overview.devices.find((d) => d.id === deviceId) ?? null;
      setDevice(found);
      setError(found ? null : "找不到这台设备。");
      onUpdated?.(overview);
    } catch (cause) {
      setError(errText(cause));
    } finally {
      setBusy(false);
    }
  }, [deviceId, onUpdated]);

  useEffect(() => {
    void load(Boolean(initial));
    // Run once per opened device; the refresh button re-queries explicitly.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [deviceId]);

  const platform = normalizePlatform(device?.profile.deviceType);

  return (
    <Modal title="设备信息" onClose={onClose} width={520}>
      {!device && busy && <p className="dlg-loading">正在读取设备信息…</p>}
      {!device && !busy && error && <p className="dlg-error" role="alert">{error}</p>}
      {device && (
        <div className="dlg-info">
          <div className="dlg-info-hero">
            <span className="dlg-info-mark">
              <PlatformGlyph platform={platform} size={26} />
            </span>
            <div className="dlg-info-title">
              <strong>{device.name}</strong>
              <span>{platform === "macos" ? "macOS" : "Windows"} · {device.profile.osVersion}</span>
            </div>
            <span className="dlg-pill" data-tone={device.state === "active" ? "ok" : device.state === "disabled" ? "warn" : "muted"}>
              {stateText(device.state)}
            </span>
          </div>

          <dl className="dlg-info-list">
            <InfoRow label="设备标识">
              <code className="dlg-code">{device.deviceId}</code>
            </InfoRow>
            <InfoRow label="分配账号">
              {device.boundUid ? (
                <span>
                  {device.boundNickname ?? "账号已不在 Trae 列表"}
                  {device.boundUid && !device.accountAvailable && <em className="dlg-warn-text">（账号已移除）</em>}
                </span>
              ) : (
                <span className="dlg-muted">未分配 · 空闲</span>
              )}
            </InfoRow>
            <InfoRow label="今日状态">
              <span className="dlg-today" data-tone={todayTone(device)}>{todayText(device)}</span>
              {device.today?.message && device.today.outcome && device.today.outcome !== "claimed" && (
                <span className="dlg-today-note">{device.today.message}</span>
              )}
            </InfoRow>
            <InfoRow label="累计签到">
              <span className="dlg-num">{device.claims} 次</span>
              {device.lastReward != null && <span className="dlg-muted"> · 最近 +{device.lastReward}{device.lastClaimedDay ? `（${device.lastClaimedDay}）` : ""}</span>}
            </InfoRow>
            <InfoRow label="创建时间"><span className="dlg-num">{when(device.createdAt)}</span></InfoRow>
            {device.boundAt && <InfoRow label="分配时间"><span className="dlg-num">{when(device.boundAt)}</span></InfoRow>}
            {device.profile.brand && device.profile.deviceType !== "macos" && (
              <InfoRow label="设备品牌"><span className="dlg-num">{device.profile.brand}</span></InfoRow>
            )}
            {device.state === "disabled" && (device.disabledReason || device.disabledAt) && (
              <InfoRow label="停用说明">
                <span>{device.disabledReason || "未填写原因"}{device.disabledAt ? `（${when(device.disabledAt)}）` : ""}</span>
              </InfoRow>
            )}
            {device.state === "archived" && (device.archivedReason || device.archivedAt) && (
              <InfoRow label="归档说明">
                <span>{device.archivedReason || "未填写原因"}{device.archivedAt ? `（${when(device.archivedAt)}）` : ""}</span>
              </InfoRow>
            )}
          </dl>
          {error && (
            <p className="dlg-error" role="alert">
              <CircleAlert size={14} aria-hidden="true" />
              {error}
            </p>
          )}
          <footer className="dlg-actions">
            <button type="button" className="button" disabled={busy} onClick={() => void load(false)}>
              {busy ? <LoaderCircle size={14} className="vdv-spin" aria-hidden="true" /> : <RefreshCw size={14} aria-hidden="true" />}
              {busy ? "查询中…" : "刷新信息"}
            </button>
            <button type="button" className="button button-primary" onClick={onClose}>关闭</button>
          </footer>
        </div>
      )}
    </Modal>
  );
}

import { useCallback, useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { Check, CircleAlert, Globe, LoaderCircle, MonitorSmartphone, RefreshCw, X } from "lucide-react";
import {
  inTauri,
  type DeviceAccountBrief,
  traeCloudOAuthBegin,
  traeCloudOAuthCancel,
  traeCloudOAuthPoll,
  type TraeCloudAccounts,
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

export function Modal({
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
  // The pool is cached from the last fetch; when it is present, an account
  // already holding a non-archived device (active or disabled) must not be
  // offered a create/bind form that the backend would reject anyway.
  const held = uid
    ? devices.find((d) => d.state !== "archived" && d.boundUid === uid)
    : undefined;
  const heldKnown = devices.length > 0;
  const [mode, setMode] = useState<"new" | "existing">(uid && spares.length > 0 ? "existing" : "new");
  const [spareId, setSpareId] = useState<string>(spares[0]?.id ?? "");
  const [platform, setPlatform] = useState<"windows" | "macos">("windows");
  const [name, setName] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const assigning = Boolean(uid);
  const blocked = Boolean(held);

  const submit = async (event: React.FormEvent) => {
    event.preventDefault();
    if (busy) return;
    if (blocked) {
      onClose();
      return;
    }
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
      if (uid) {
        const already = beforeOverview.devices.find(
          (d) => d.state !== "archived" && d.boundUid === uid,
        );
        if (already) {
          setError(`该账号已绑定 ${already.name}（${already.state === "disabled" ? "停用" : "生效"}），不会自动改绑；如确需更换，请先归档原设备。`);
          return;
        }
      }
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
  const subtitle = held
    ? "这个账号已经有绑定的虚拟设备，无需再分配。"
    : assigning
      ? "Trae 账号有了虚拟设备后才能签到。这台设备会固定给该账号使用。"
      : "选择设备类型，创建后可以分配给任意 Trae 账号。";

  if (blocked && held) {
    return (
      <Modal title={title} subtitle={subtitle} onClose={onClose}>
        <div className="dlg-form">
          <div className="dlg-device-warning" role="note">
            <CircleAlert size={16} aria-hidden="true" />
            <div>
              <strong>该账号已绑定 {held.name}（{held.state === "disabled" ? "停用" : "生效"}）</strong>
              <p>
                不会自动改绑；如确需更换，请先归档原设备。
                {held.state === "disabled" && " 当前设备已停用，可在「虚拟设备」页重新启用。"}
              </p>
            </div>
          </div>
          <footer className="dlg-actions">
            <button type="button" className="button button-primary" onClick={onClose}>
              知道了
            </button>
          </footer>
        </div>
      </Modal>
    );
  }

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

// --- virtual-device OAuth login ------------------------------------------------

export type TraeVdevLoginDialogProps = {
  /** Current pool, used to pick the device whose identity is registered. */
  devices: VirtualDeviceView[];
  onClose: () => void;
  onDone: (accounts: TraeCloudAccounts, deviceName: string, existed: boolean, nickname: string) => void;
};

/**
 * Log in to a Trae account through A3's own OAuth loop (the official client
 * flow) while registering the chosen pool device with the service. The
 * account is bound to that device at login, so the daily check-in accepts it.
 */
export function TraeVdevLoginDialog({ devices, onClose, onDone }: TraeVdevLoginDialogProps) {
  const candidates = devices.filter((d) => d.state !== "archived");
  // Only a device held by no account can be registered to a new login: the
  // pool keeps an existing binding, so a bound device would leave the new
  // account logged in but without a device.
  const freeDevices = candidates.filter((d) => d.state === "active" && !d.boundUid);
  const [deviceId, setDeviceId] = useState(freeDevices[0]?.id ?? "");
  const [phase, setPhase] = useState<"pick" | "waiting" | "error">("pick");
  const [error, setError] = useState<string | null>(null);
  const [started, setStarted] = useState<{ deviceName: string; deviceValue: string } | null>(null);
  const runRef = useRef(0);
  const attempt = useRef<string | null>(null);
  const alive = useRef(true);

  useEffect(() => {
    alive.current = true;
    return () => {
      alive.current = false;
      runRef.current += 1;
      if (attempt.current) void traeCloudOAuthCancel(attempt.current).catch(console.error);
    };
  }, []);

  const selected = freeDevices.find((d) => d.id === deviceId) ?? null;

  const begin = async () => {
    if (!inTauri() || !selected || phase === "waiting") return;
    setPhase("waiting");
    setError(null);
    const run = ++runRef.current;
    try {
      const startedInfo = await traeCloudOAuthBegin(selected.id);
      if (!alive.current || runRef.current !== run) {
        await traeCloudOAuthCancel(startedInfo.attemptId);
        return;
      }
      attempt.current = startedInfo.attemptId;
      setStarted({ deviceName: startedInfo.deviceName, deviceValue: startedInfo.deviceValue });
      const startedAt = Date.now();
      while (alive.current && runRef.current === run) {
        await new Promise((resolve) => window.setTimeout(resolve, 1500));
        if (!alive.current || runRef.current !== run) return;
        const poll = await traeCloudOAuthPoll(startedInfo.attemptId);
        if (!alive.current || runRef.current !== run) return;
        if (poll.status === "added" && poll.accounts) {
          attempt.current = null;
          onDone(poll.accounts, poll.deviceName, poll.existed, poll.nickname || poll.uid);
          return;
        }
        if (Date.now() - startedAt > 300000) {
          throw new Error("等待 Trae 登录超时，请重新点击登录。");
        }
      }
    } catch (cause) {
      if (!alive.current || runRef.current !== run) return;
      setPhase("error");
      setError(errText(cause));
    }
  };

  const close = () => {
    runRef.current += 1;
    onClose();
  };

  return (
    <Modal
      title="用虚拟设备登录 Trae"
      subtitle="由 A3Switch 走官方同款 OAuth 授权：登录时把所选虚拟设备的设备号提交给 Trae 并完成绑定，签到即认这台设备。不会读取或改动 Trae 客户端里的登录状态。"
      onClose={close}
      width={520}
    >
      <div className="dlg-form">
        {phase !== "waiting" ? (
          <>
            <div className="dlg-section">
              <p className="dlg-label">选择登录所用的虚拟设备</p>
              {candidates.length === 0 ? (
                <p className="dlg-muted">设备池里还没有可用设备。请先到「虚拟设备」页新建设备。</p>
              ) : (
                <div className="dlg-spares" role="radiogroup" aria-label="虚拟设备">
                  {candidates.map((device) => {
                    const usable = device.state === "active" && !device.boundUid;
                    const bound = device.boundUid
                      ? `已绑定 ${device.boundNickname || device.boundUid}`
                      : device.state === "active"
                        ? "空闲"
                        : "已停用";
                    return (
                      <button
                        key={device.id}
                        type="button"
                        role="radio"
                        aria-checked={deviceId === device.id}
                        aria-disabled={!usable}
                        disabled={!usable}
                        className="dlg-spare"
                        data-selected={deviceId === device.id}
                        title={usable ? undefined : device.boundUid ? "该设备已绑定账号，不能用于新的登录" : "该设备已停用，不能用于新的登录"}
                        onClick={() => usable && setDeviceId(device.id)}
                      >
                        <PlatformGlyph platform={device.profile.deviceType} size={16} />
                        <span className="dlg-spare-name">{device.name}</span>
                        <span className="dlg-spare-meta">
                          {platformLabel(device.profile.deviceType)} · {usable ? "空闲" : bound}
                        </span>
                        {deviceId === device.id && <Check size={15} aria-hidden="true" />}
                      </button>
                    );
                  })}
                </div>
              )}
              {candidates.length > 0 && freeDevices.length === 0 && (
                <div className="dlg-device-warning" role="note">
                  <CircleAlert size={16} aria-hidden="true" />
                  <div>
                    <strong>没有空闲设备可用</strong>
                    <p>空闲设备才能用于新的登录：已绑定或已停用的设备可以先在「虚拟设备」页归档/释放，或新建设备后再来登录。</p>
                  </div>
                </div>
              )}
              {freeDevices.length > 0 && (
                <p className="dlg-muted">
                  只有空闲设备可以用于新的登录。已绑定账号的设备会保持原绑定，不会自动改绑。
                </p>
              )}
            </div>
            {error && (
              <p className="dlg-error" role="alert">
                <CircleAlert size={14} aria-hidden="true" />
                {error}
              </p>
            )}
            <footer className="dlg-actions">
              <button type="button" className="button" onClick={close}>
                取消
              </button>
              <button
                type="button"
                className="button button-primary"
                disabled={!selected || !inTauri()}
                onClick={() => void begin()}
              >
                开始登录（打开浏览器）
              </button>
            </footer>
          </>
        ) : (
          <>
            <div className="dlg-device-warning" role="note">
              <LoaderCircle size={16} className="vdv-spin" aria-hidden="true" />
              <div>
                <strong>等待在浏览器中完成登录…</strong>
                <p>
                  已用设备「{started?.deviceName || selected?.name}
                  」（设备号 {started?.deviceValue || selected?.deviceId}）打开 Trae 授权页。
                  在浏览器里登录并授权后，账号会自动加入账号池。
                </p>
              </div>
            </div>
            <footer className="dlg-actions">
              <button type="button" className="button" onClick={close}>
                取消等待
              </button>
            </footer>
          </>
        )}
      </div>
    </Modal>
  );
}

// --- add-account login method chooser -----------------------------------------

export type TraeLoginMethodDialogProps = {
  onClose: () => void;
  /** Official OAuth in the browser on a chosen free virtual device. */
  onVirtualDevice: () => void;
  /** Existing flow: backup/clear local Trae CN login, open the client to sign in. */
  onTraeClient: () => void;
};

/**
 * Shown when adding a Trae account: pick how the account logs in, which also
 * decides which device the service registers for it.
 */
export function TraeLoginMethodDialog({ onClose, onVirtualDevice, onTraeClient }: TraeLoginMethodDialogProps) {
  const [choice, setChoice] = useState<"virtual" | "client">("virtual");
  return (
    <Modal
      title="添加 Trae 账号"
      subtitle="选择登录方式。登录方式决定 Trae 服务端给这个账号登记的签到设备，加入账号池后无法再改。"
      onClose={onClose}
      width={520}
    >
      <div className="dlg-form">
        <div className="dlg-section">
          <div className="dlg-login-methods" role="radiogroup" aria-label="登录方式">
            <button
              type="button"
              role="radio"
              aria-checked={choice === "virtual"}
              className="dlg-login-method"
              data-selected={choice === "virtual"}
              onClick={() => setChoice("virtual")}
            >
              <Globe size={18} aria-hidden="true" />
              <span className="dlg-login-method-copy">
                <strong>虚拟设备登录（推荐）</strong>
                <span>用浏览器完成 Trae 官方授权，登录时把一台空闲虚拟设备的设备号登记给账号。不需要退出 Trae 客户端，也不改动本机 Trae 的登录态。</span>
                <span className="dlg-login-method-fit">适合：给新账号配置独立的虚拟设备，多账号各自用不同设备签到、跑模型请求。</span>
              </span>
              {choice === "virtual" && <Check size={16} aria-hidden="true" />}
            </button>
            <button
              type="button"
              role="radio"
              aria-checked={choice === "client"}
              className="dlg-login-method"
              data-selected={choice === "client"}
              onClick={() => setChoice("client")}
            >
              <MonitorSmartphone size={18} aria-hidden="true" />
              <span className="dlg-login-method-copy">
                <strong>Trae 客户端登录</strong>
                <span>先完全退出 Trae CN，A3 备份并清空本机 Trae 的登录态后打开 Trae CN，你在客户端里登录，A3 自动把账号加入账号池。</span>
                <span className="dlg-login-method-fit">适合：给本机 Trae 正在用的真实设备登记账号（服务端只认「本机设备」）。</span>
              </span>
              {choice === "client" && <Check size={16} aria-hidden="true" />}
            </button>
          </div>
          {choice === "client" && (
            <div className="dlg-device-warning" role="note">
              <CircleAlert size={16} aria-hidden="true" />
              <div>
                <strong>需要先完全退出 Trae CN</strong>
                <p>包括托盘和后台进程。登录成功后账号自动加入账号池，已保存的账号不会失效，当前使用账号不变。</p>
              </div>
            </div>
          )}
        </div>
        <footer className="dlg-actions">
          <button type="button" className="button" onClick={onClose}>
            取消
          </button>
          <button
            type="button"
            className="button button-primary"
            onClick={() => (choice === "virtual" ? onVirtualDevice() : onTraeClient())}
          >
            {choice === "virtual" ? "下一步：选择虚拟设备" : "下一步：打开 Trae 客户端登录"}
          </button>
        </footer>
      </div>
    </Modal>
  );
}

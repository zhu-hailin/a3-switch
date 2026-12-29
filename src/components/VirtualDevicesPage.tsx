import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  Archive,
  ArchiveRestore,
  Check,
  CircleAlert,
  Info,
  LockKeyhole,
  LoaderCircle,
  Pencil,
  PlayCircle,
  Plus,
  RefreshCw,
  Trash2,
  UserRound,
  X,
} from "lucide-react";
import {
  inTauri,
  virtualDevicesArchive,
  virtualDevicesAssignAll,
  virtualDevicesBind,
  virtualDevicesCreateSpare,
  virtualDevicesDelete,
  virtualDevicesDisable,
  virtualDevicesEnable,
  virtualDevicesOverview,
  virtualDevicesRename,
  virtualDevicesRestore,
  type DeviceAccountBrief,
  type DevicesOverview,
  type VirtualDeviceView,
} from "../bindings";
import {
  AssignSpareDialog,
  DeviceInfoDialog,
  NewDeviceDialog,
  stateText,
  todayText,
  todayTone,
} from "./DeviceDialogs";
import { PlatformGlyph, normalizePlatform, platformLabel } from "./PlatformGlyph";
import "./virtual-devices.css";

function errText(cause: unknown) {
  if (cause instanceof Error) return cause.message;
  if (typeof cause === "string") return cause;
  return "操作失败";
}

const today = () => new Date().toISOString().slice(0, 10);

const demoOverview: DevicesOverview = {
  today: today(),
  host: { platform: "windows", target: "windows-x86_64", osVersion: "Windows 11", deviceId: "4829105537201946" },
  accounts: [
    { uid: "demo-a", nickname: "我的", active: true, refreshable: true },
    { uid: "demo-b", nickname: "备用号", active: false, refreshable: true },
    { uid: "demo-c", nickname: "小号", active: false, refreshable: true },
  ],
  unbound: [{ uid: "demo-b", nickname: "备用号", active: false, refreshable: true }],
  devices: [
    {
      id: "d1",
      name: "办公电脑",
      deviceId: "4829105537201946",
      shortId: "201946",
      profile: { brand: "83DG", deviceType: "windows", osVersion: "Windows 11", appVersion: "default" },
      state: "active",
      boundUid: "demo-a",
      boundNickname: "我的",
      accountAvailable: true,
      createdAt: new Date(Date.now() - 86400_000 * 3).toISOString(),
      boundAt: new Date(Date.now() - 86400_000 * 3).toISOString(),
      disabledAt: null,
      disabledReason: null,
      disabledByNickname: null,
      archivedAt: null,
      archivedReason: null,
      claims: 12,
      lastClaimedDay: today(),
      lastReward: 120,
      today: {
        day: today(),
        uid: "demo-a",
        deviceId: "d1",
        checkedIn: true,
        didCheckedIn: true,
        outcome: "claimed",
        reward: 120,
        credits: 120,
        extraCredits: 30,
        message: "签到成功",
        attemptedAt: new Date().toISOString(),
      },
    },
    {
      id: "d2",
      name: "MacBook",
      deviceId: "7712309481293847",
      shortId: "293847",
      profile: { brand: "Apple", deviceType: "macos", osVersion: "macOS 15.2", appVersion: "default" },
      state: "active",
      boundUid: "demo-c",
      boundNickname: "小号",
      accountAvailable: true,
      createdAt: new Date(Date.now() - 86400_000 * 2).toISOString(),
      boundAt: new Date(Date.now() - 86400_000 * 2).toISOString(),
      disabledAt: null,
      disabledReason: null,
      disabledByNickname: null,
      archivedAt: null,
      archivedReason: null,
      claims: 3,
      lastClaimedDay: new Date(Date.now() - 86400_000).toISOString().slice(0, 10),
      lastReward: 100,
      today: null,
    },
  ],
};

// --- account list ---------------------------------------------------------------

function AccountRow({
  account,
  device,
  busy,
  onAssign,
  onInfo,
}: {
  account: DeviceAccountBrief;
  device: VirtualDeviceView | undefined;
  busy: boolean;
  onAssign: () => void;
  onInfo: () => void;
}) {
  const usable = device?.state === "active";
  let status: string;
  let tone: "ok" | "warn" | "plain";
  if (usable) {
    const t = todayTone(device);
    if (t === "warn") {
      status = todayText(device);
      tone = "warn";
    } else if (t === "ok") {
      status = todayText(device);
      tone = "ok";
    } else {
      status = "可签到";
      tone = "plain";
    }
  } else if (device) {
    status = "设备已停用";
    tone = "warn";
  } else {
    status = "未分配设备 · 暂不可签到";
    tone = "warn";
  }
  return (
    <li className="vdev-account">
      <span className="vdev-account-avatar" aria-hidden="true">
        {Array.from(account.nickname.trim() || "T")[0]?.toUpperCase()}
      </span>
      <div className="vdev-account-main">
        <div className="vdev-account-name">
          <strong>{account.nickname}</strong>
          {account.active && <span className="vdev-chip" data-tone="plain">当前使用</span>}
        </div>
        {device ? (
          <button type="button" className="vdev-device-link" onClick={onInfo} title="查看设备信息">
            <PlatformGlyph platform={device.profile.deviceType} size={14} />
            <span>{device.name}</span>
            <span className="vdev-device-link-meta">{platformLabel(device.profile.deviceType)}</span>
            <Info size={13} aria-hidden="true" />
          </button>
        ) : (
          <span className="vdev-no-device">还没有虚拟设备</span>
        )}
      </div>
      <div className="vdev-account-side">
        <span className="vdev-chip" data-tone={tone}>{status}</span>
        {!usable && (
          <button type="button" className="button button-primary vdev-small-button" disabled={busy} onClick={onAssign}>
            <Plus size={13} aria-hidden="true" />
            分配设备
          </button>
        )}
      </div>
    </li>
  );
}

// --- device card ------------------------------------------------------------------

function DeviceCard({
  device,
  busy,
  anyBusy,
  onInfo,
  onRename,
  onDisable,
  onEnable,
  onArchive,
  onRestore,
  onDelete,
  onAssign,
}: {
  device: VirtualDeviceView;
  busy: boolean;
  anyBusy: boolean;
  onInfo: () => void;
  onRename: (name: string) => Promise<boolean>;
  onDisable: (reason: string) => Promise<boolean>;
  onEnable: () => void;
  onArchive: (reason: string) => Promise<boolean>;
  onRestore: () => void;
  onDelete: () => void;
  onAssign: () => void;
}) {
  const platform = normalizePlatform(device.profile.deviceType);
  const [editing, setEditing] = useState<"none" | "rename" | "disable" | "archive">("none");
  const [draft, setDraft] = useState("");

  const start = (kind: "rename" | "disable" | "archive") => {
    setDraft(kind === "rename" ? device.name : "");
    setEditing(kind);
  };
  const cancel = () => setEditing("none");

  const submit = async (event: React.FormEvent) => {
    event.preventDefault();
    let ok = false;
    if (editing === "rename") {
      const name = draft.trim();
      if (!name || name === device.name) {
        cancel();
        return;
      }
      ok = await onRename(name);
    } else if (editing === "disable") {
      ok = await onDisable(draft.trim());
    } else if (editing === "archive") {
      ok = await onArchive(draft.trim());
    }
    if (ok) cancel();
  };

  const bound = device.boundNickname ?? (device.boundUid ? "已移除的账号" : null);

  return (
    <li className="vdev-card" data-state={device.state} data-platform={platform}>
      <div className="vdev-card-top">
        <span className="vdev-card-mark">
          <PlatformGlyph platform={platform} size={22} />
        </span>
        <div className="vdev-card-title">
          {editing === "rename" ? (
            <form className="vdev-inline" onSubmit={(event) => void submit(event)}>
              <input
                autoFocus
                value={draft}
                maxLength={32}
                aria-label="设备名称"
                onChange={(event) => setDraft(event.target.value)}
                onKeyDown={(event) => event.key === "Escape" && cancel()}
              />
              <button type="submit" className="button button-primary" disabled={busy}>保存</button>
              <button type="button" className="button button-quiet" onClick={cancel}>取消</button>
            </form>
          ) : (
            <>
              <strong>{device.name}</strong>
              <span className="vdev-chip" data-tone={device.state === "active" ? "ok" : device.state === "disabled" ? "warn" : "muted"}>
                {stateText(device.state)}
              </span>
            </>
          )}
        </div>
        <div className="vdev-card-tools">
          <button type="button" className="vdev-icon-button" title="查看设备信息" aria-label={`查看 ${device.name} 的信息`} onClick={onInfo}>
            <Info size={15} aria-hidden="true" />
          </button>
          {editing === "none" && (
            <button
              type="button"
              className="vdev-icon-button"
              title="改名"
              aria-label={`重命名 ${device.name}`}
              disabled={anyBusy || device.state === "archived"}
              onClick={() => start("rename")}
            >
              <Pencil size={14} aria-hidden="true" />
            </button>
          )}
        </div>
      </div>

      <div className="vdev-card-sub">
        <span>{platformLabel(platform)} · {device.profile.osVersion}</span>
        <span className="vdev-dot" aria-hidden="true">·</span>
        <code title={`设备标识 ${device.deviceId}`}>…{device.shortId}</code>
      </div>

      <div className="vdev-card-account">
        <UserRound size={14} aria-hidden="true" />
        {bound ? (
          <span>
            <span className="vdev-muted">分配给</span> {bound}
          </span>
        ) : (
          <span className="vdev-chip" data-tone="plain">空闲</span>
        )}
      </div>

      <div className="vdev-card-today">
        {device.state === "active" ? (
          <>
            <span className="vdev-chip" data-tone={todayTone(device)}>{todayText(device)}</span>
            {device.claims > 0 && <span className="vdev-muted">累计 {device.claims} 次</span>}
          </>
        ) : device.state === "disabled" ? (
          <span className="vdev-muted">
            已停用{device.disabledReason ? `：${device.disabledReason}` : ""} · 仍保留给该账号
          </span>
        ) : (
          <span className="vdev-muted">
            已归档{device.archivedReason ? `：${device.archivedReason}` : ""}
          </span>
        )}
      </div>

      {editing === "disable" && (
        <form className="vdev-inline vdev-inline-block" onSubmit={(event) => void submit(event)}>
          <input
            autoFocus
            value={draft}
            maxLength={80}
            placeholder="停用原因（可留空）"
            aria-label="停用原因"
            onChange={(event) => setDraft(event.target.value)}
            onKeyDown={(event) => event.key === "Escape" && cancel()}
          />
          <button type="submit" className="button button-primary" disabled={busy}>确认停用</button>
          <button type="button" className="button button-quiet" onClick={cancel}>取消</button>
        </form>
      )}
      {editing === "archive" && (
        <form className="vdev-inline vdev-inline-block" onSubmit={(event) => void submit(event)}>
          <input
            autoFocus
            value={draft}
            maxLength={80}
            placeholder="归档原因（可留空）"
            aria-label="归档原因"
            onChange={(event) => setDraft(event.target.value)}
            onKeyDown={(event) => event.key === "Escape" && cancel()}
          />
          <button type="submit" className="button vdev-danger" disabled={busy}>确认归档</button>
          <button type="button" className="button button-quiet" onClick={cancel}>取消</button>
        </form>
      )}

      {editing === "none" && (
        <div className="vdev-card-actions">
          {device.state === "active" && device.boundUid === null && (
            <button type="button" className="button button-primary vdev-small-button" disabled={anyBusy} onClick={onAssign}>
              分配给账号
            </button>
          )}
          {device.state === "active" && device.boundUid !== null && (
            <button type="button" className="button vdev-small-button" disabled={anyBusy} onClick={() => start("disable")}>
              <LockKeyhole size={13} aria-hidden="true" /> 停用
            </button>
          )}
          {device.state === "disabled" && (
            <button type="button" className="button button-primary vdev-small-button" disabled={anyBusy} onClick={onEnable}>
              <PlayCircle size={13} aria-hidden="true" /> 启用
            </button>
          )}
          {device.state === "archived" && (
            <button type="button" className="button button-primary vdev-small-button" disabled={anyBusy} onClick={onRestore}>
              <ArchiveRestore size={13} aria-hidden="true" /> 恢复
            </button>
          )}
          {device.state !== "archived" && (
            <button type="button" className="button button-quiet vdev-small-button vdev-danger-text" disabled={anyBusy} onClick={() => start("archive")}>
              <Archive size={13} aria-hidden="true" /> 归档
            </button>
          )}
          <button
            type="button"
            className="button button-quiet vdev-small-button vdev-danger-text"
            disabled={anyBusy}
            title="从设备池永久删除这台设备"
            onClick={onDelete}
          >
            <Trash2 size={13} aria-hidden="true" /> 删除
          </button>
          {busy && <LoaderCircle size={14} className="vdv-spin vdev-card-spin" aria-hidden="true" />}
        </div>
      )}
    </li>
  );
}

// --- page ---------------------------------------------------------------------------

type DialogState =
  | { kind: "none" }
  | { kind: "new" }
  | { kind: "assign"; device: VirtualDeviceView }
  | { kind: "assignAccount"; account: DeviceAccountBrief }
  | { kind: "info"; id: string; initial: VirtualDeviceView | null };

export function VirtualDevicesPage() {
  const demo = !inTauri();
  const [overview, setOverview] = useState<DevicesOverview | null>(demo ? demoOverview : null);
  const [loading, setLoading] = useState(!demo);
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [dialog, setDialog] = useState<DialogState>({ kind: "none" });
  const alive = useRef(true);
  const noticeTimer = useRef<number | undefined>(undefined);

  useEffect(() => {
    alive.current = true;
    return () => {
      alive.current = false;
      if (noticeTimer.current) window.clearTimeout(noticeTimer.current);
    };
  }, []);

  const flash = useCallback((text: string) => {
    setNotice(text);
    if (noticeTimer.current) window.clearTimeout(noticeTimer.current);
    noticeTimer.current = window.setTimeout(() => setNotice(null), 3600);
  }, []);

  const load = useCallback(async (quiet = false) => {
    if (demo) return;
    if (!quiet) setLoading(true);
    try {
      const next = await virtualDevicesOverview();
      if (!alive.current) return;
      setOverview(next);
      setError(null);
    } catch (cause) {
      if (alive.current && !quiet) setError(errText(cause));
    } finally {
      if (alive.current && !quiet) setLoading(false);
    }
  }, [demo]);

  useEffect(() => {
    void load();
    if (demo) return;
    const timer = window.setInterval(() => {
      if (!document.hidden && busy === null && dialog.kind === "none") void load(true);
    }, 15000);
    return () => window.clearInterval(timer);
  }, [demo, load, busy, dialog.kind]);

  const mutate = useCallback(async (key: string, action: () => Promise<DevicesOverview>, success?: string) => {
    if (demo) {
      flash("预览模式不会修改设备");
      return false;
    }
    setBusy(key);
    setError(null);
    try {
      const next = await action();
      if (!alive.current) return false;
      setOverview(next);
      if (success) flash(success);
      return true;
    } catch (cause) {
      if (alive.current) setError(errText(cause));
      return false;
    } finally {
      if (alive.current) setBusy(null);
    }
  }, [demo, flash]);

  const accountsWithoutDevice = useMemo(
    () =>
      (overview?.accounts ?? []).filter(
        (a) => !overview?.devices.some((d) => d.state !== "archived" && d.boundUid === a.uid),
      ),
    [overview],
  );

  if (loading && !overview) {
    return (
      <div className="page-content vdev-page">
        <p className="empty">正在读取设备…</p>
      </div>
    );
  }
  if (!overview) {
    return (
      <div className="page-content vdev-page">
        <p className="cloud-error" role="alert">{error ?? "读取设备失败"}</p>
        <button type="button" className="button" onClick={() => void load()}>重试</button>
      </div>
    );
  }

  const visibleDevices = overview.devices.filter((d) => d.state !== "archived");
  const archivedDevices = overview.devices.filter((d) => d.state === "archived");
  const busyAny = busy !== null;
  const accountDevices = overview.accounts.map((account) => ({
    account,
    device: overview.devices.find((d) => d.state !== "archived" && d.boundUid === account.uid),
  }));

  const sharedDeviceProps = (device: VirtualDeviceView) => ({
    device,
    busy: busy?.endsWith(device.id) ?? false,
    anyBusy: busyAny,
    onInfo: () => setDialog({ kind: "info", id: device.id, initial: device }),
    onRename: (name: string) => mutate(`rename:${device.id}`, () => virtualDevicesRename(device.id, name), "已改名"),
    onDisable: (reason: string) =>
      mutate(`disable:${device.id}`, () => virtualDevicesDisable(device.id, reason || undefined), "已停用"),
    onEnable: () => void mutate(`enable:${device.id}`, () => virtualDevicesEnable(device.id), "已重新启用"),
    onArchive: (reason: string) =>
      mutate(`archive:${device.id}`, () => virtualDevicesArchive(device.id, reason || undefined), "已归档"),
    onRestore: () => void mutate(`restore:${device.id}`, () => virtualDevicesRestore(device.id), "已恢复"),
    onDelete: () => {
      const owner = device.boundNickname ?? (device.boundUid ? "已移除的账号" : null);
      const hint = owner
        ? `确定永久删除设备「${device.name}」吗？\n它当前绑定给账号「${owner}」，删除后该账号会解除绑定、需要重新分配设备（并要求重新登录注册该设备才能签到）。此操作不可恢复。`
        : `确定永久删除设备「${device.name}」吗？删除后不可恢复，其设备号将不再可用。`;
      if (!window.confirm(hint)) return;
      void mutate(`delete:${device.id}`, () => virtualDevicesDelete(device.id), "已删除设备");
    },
    onAssign: () => setDialog({ kind: "assign", device }),
  });

  return (
    <div className="page-content vdev-page">
      <header className="page-heading vdev-heading">
        <h1>虚拟设备</h1>
        <div className="vdev-heading-actions">
          <button type="button" className="button" disabled={busyAny} onClick={() => void load()} title="刷新">
            <RefreshCw size={14} aria-hidden="true" />
            刷新
          </button>
          <button type="button" className="button button-primary" disabled={busyAny} onClick={() => setDialog({ kind: "new" })}>
            <Plus size={15} aria-hidden="true" />
            新建设备
          </button>
        </div>
      </header>

      {error && (
        <p className="cloud-error vdev-alert" role="alert">
          <CircleAlert size={14} aria-hidden="true" />
          <span>{error}</span>
          <button type="button" className="vdev-alert-close" aria-label="关闭" onClick={() => setError(null)}>
            <X size={13} aria-hidden="true" />
          </button>
        </p>
      )}
      {notice && (
        <p className="vdev-notice" role="status">
          <Check size={14} aria-hidden="true" />
          {notice}
        </p>
      )}

      <section className="vdev-section" aria-labelledby="vdev-accounts-title">
        <div className="vdev-section-head">
          <h2 id="vdev-accounts-title">Trae 账号</h2>
          {accountsWithoutDevice.length > 0 && (
            <button
              type="button"
              className="button vdev-small-button"
              disabled={busyAny}
              onClick={() => void mutate("assign-all", () => virtualDevicesAssignAll(), "已为全部账号分配设备")}
            >
              一键全部分配
            </button>
          )}
        </div>
        {accountDevices.length === 0 ? (
          <p className="vdev-empty">还没有 Trae 账号。到「账号切换」页添加账号后，再来为它分配虚拟设备。</p>
        ) : (
          <ul className="vdev-accounts">
            {accountDevices.map(({ account, device }) => (
              <AccountRow
                key={account.uid}
                account={account}
                device={device}
                busy={busyAny}
                onAssign={() => setDialog({ kind: "assignAccount", account })}
                onInfo={() => device && setDialog({ kind: "info", id: device.id, initial: device })}
              />
            ))}
          </ul>
        )}
      </section>

      <section className="vdev-section" aria-labelledby="vdev-devices-title">
        <div className="vdev-section-head">
          <h2 id="vdev-devices-title">设备</h2>
          <span className="vdev-count">{visibleDevices.length} 台</span>
        </div>
        {visibleDevices.length === 0 ? (
          <div className="vdev-empty-block">
            <p>还没有设备。点击右上角「新建设备」，选择 Windows 或 macOS。</p>
          </div>
        ) : (
          <ul className="vdev-cards">
            {visibleDevices.map((device) => (
              <DeviceCard key={device.id} {...sharedDeviceProps(device)} />
            ))}
          </ul>
        )}
        {archivedDevices.length > 0 && (
          <details className="vdev-archived">
            <summary>已归档 {archivedDevices.length} 台</summary>
            <ul className="vdev-cards">
              {archivedDevices.map((device) => (
                <DeviceCard key={device.id} {...sharedDeviceProps(device)} />
              ))}
            </ul>
          </details>
        )}
      </section>

      {dialog.kind === "new" && (
        <NewDeviceDialog
          devices={overview.devices}
          onClose={() => setDialog({ kind: "none" })}
          onDone={(next) => {
            setOverview(next);
            setDialog({ kind: "none" });
            flash("设备已创建");
          }}
        />
      )}
      {dialog.kind === "assign" && (
        <AssignSpareDialog
          device={dialog.device}
          accounts={overview.unbound}
          onClose={() => setDialog({ kind: "none" })}
          onDone={(next) => {
            setOverview(next);
            setDialog({ kind: "none" });
            flash("已分配");
          }}
        />
      )}
      {dialog.kind === "assignAccount" && (
        <NewDeviceDialog
          uid={dialog.account.uid}
          nickname={dialog.account.nickname}
          devices={overview.devices}
          onClose={() => setDialog({ kind: "none" })}
          onDone={(next) => {
            setOverview(next);
            setDialog({ kind: "none" });
            flash("已为账号分配虚拟设备");
          }}
        />
      )}
      {dialog.kind === "info" && (
        <DeviceInfoDialog
          deviceId={dialog.id}
          initial={dialog.initial}
          onClose={() => setDialog({ kind: "none" })}
          onUpdated={(next) => alive.current && setOverview(next)}
        />
      )}

      {demo && <p className="vdev-demo">浏览器预览：以上为示例数据。</p>}
    </div>
  );
}

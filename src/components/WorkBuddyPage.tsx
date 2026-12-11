import { useEffect, useState } from "react";
import {
  inTauri,
  workbuddyCheckinNow,
  workbuddyCheckinStatus,
  type ModelInfo,
  type ProviderConfig,
  type RelayStatus,
  type WorkBuddyCheckinStatus,
  type WorkBuddyStatus,
} from "../bindings";
import { ModelList } from "./ModelList";
import { ProviderMark } from "./icons";

type Props = {
  provider: ProviderConfig;
  status: RelayStatus | null;
  wb: WorkBuddyStatus | null;
  models: ModelInfo[];
  busy: string | null;
  onToggleEnabled: (enabled: boolean) => void;
  onToggleCheckin: (enabled: boolean) => void;
  onSelectModels: (ids: string[]) => void;
  onSaveAuth: (input: {
    accessToken: string;
    refreshToken: string;
    uid?: string;
    domain?: string;
  }) => Promise<void>;
};

/**
 * WorkBuddy detail page.
 *
 * Kept separate from `ProviderPage`: that one reports Trae's account, quota and
 * daily check-in, none of which exist for this upstream. Sharing the component
 * made the WorkBuddy page display Trae's numbers, which is worse than nothing.
 */
export function WorkBuddyPage({
  provider,
  status,
  wb,
  models,
  busy,
  onToggleEnabled,
  onToggleCheckin,
  onSelectModels,
  onSaveAuth,
}: Props) {
  const running = status?.running ?? false;
  const configured = wb?.configured ?? false;
  const endpoint = running
    ? `http://127.0.0.1:${status?.port ?? 15722}/wb/v1`
    : "服务已停止";

  const [accessToken, setAccessToken] = useState("");
  const [refreshToken, setRefreshToken] = useState("");
  const [uid, setUid] = useState("");
  const [domain, setDomain] = useState("");
  const [saving, setSaving] = useState(false);
  const [failure, setFailure] = useState("");
  const [checkinBusy, setCheckinBusy] = useState(false);
  const [checkinNote, setCheckinNote] = useState("");
  const [checkin, setCheckin] = useState<WorkBuddyCheckinStatus | null>(null);
  const lastCheckin = checkin?.outcome;

  useEffect(() => {
    if (!inTauri() || checkinBusy) return;
    let live = true;
    let timer: number | undefined;
    const sync = async () => {
      try {
        const result = await workbuddyCheckinStatus();
        if (live) setCheckin(result);
      } catch {
        if (live) setCheckin(null);
      } finally {
        if (live) timer = window.setTimeout(() => void sync(), 3000);
      }
    };
    void sync();
    return () => {
      live = false;
      window.clearTimeout(timer);
    };
  }, [checkinBusy]);

  const submit = async () => {
    setSaving(true);
    setFailure("");
    try {
      await onSaveAuth({
        accessToken: accessToken.trim(),
        refreshToken: refreshToken.trim(),
        uid: uid.trim() || undefined,
        domain: domain.trim() || undefined,
      });
      setAccessToken("");
      setRefreshToken("");
    } catch (error) {
      setFailure(String(error instanceof Error ? error.message : error));
    } finally {
      setSaving(false);
    }
  };

  const claim = async () => {
    setCheckinBusy(true);
    setCheckinNote("");
    try {
      await workbuddyCheckinNow();
    } catch (error) {
      setCheckinNote(String(error instanceof Error ? error.message : error));
    } finally {
      setCheckinBusy(false);
    }
  };

  return (
    <div className="page-content">
      <header className="page-heading">
        <div className="page-title">
          <ProviderMark id={provider.id} size={30} />
          <h1>{provider.name}</h1>
        </div>
        <div className="page-switches">
          <label className="switch-field">
            <span>自动每日签到</span>
            <input
              type="checkbox"
              role="switch"
              className="switch"
              checked={provider.autoCheckin}
              onChange={(event) => onToggleCheckin(event.target.checked)}
              disabled={busy === "provider"}
            />
          </label>
          <label className="switch-field">
            <span>启用供应商</span>
            <input
              type="checkbox"
              role="switch"
              className="switch"
              checked={provider.enabled}
              onChange={(event) => onToggleEnabled(event.target.checked)}
              disabled={busy === "provider"}
            />
          </label>
        </div>
      </header>

      <section className="section" aria-labelledby="wb-checkin-title">
        <div className="section-heading">
          <h2 id="wb-checkin-title">每日签到</h2>
          <button
            type="button"
            className="button"
            onClick={() => void claim()}
            disabled={checkinBusy || !configured}
          >
            {checkinBusy ? "签到中…" : "立即签到"}
          </button>
        </div>
        <dl className="settings-list">
          <div className="settings-row">
            <dt>今日签到</dt>
            <dd>
              {checkin?.checkedIn
                ? lastCheckin && !lastCheckin.already
                  ? <span>签到成功 · +{lastCheckin.credit} 积分</span>
                  : <span>今天已签到</span>
                : <span className="muted">{checkin ? "今天尚未签到" : "签到状态待确认"}</span>}
            </dd>
          </div>
          <div className="settings-row">
            <dt>连续天数</dt>
            <dd>{lastCheckin && !lastCheckin.already ? `${lastCheckin.streakDays} 天` : "—"}</dd>
          </div>
          <div className="settings-row">
            <dt>明日可得</dt>
            <dd>{lastCheckin && lastCheckin.tomorrowCredit > 0 ? `${lastCheckin.tomorrowCredit} 积分` : "—"}</dd>
          </div>
        </dl>
        {checkinNote ? <p className="notice">{checkinNote}</p> : null}
        <p className="muted">
          开启后，应用启动时和托盘常驻跨日后会自动尝试签到。签到结果以服务端确认为准。
        </p>
      </section>

      <section className="section" aria-labelledby="wb-account-title">
        <div className="section-heading">
          <h2 id="wb-account-title">账号与连接</h2>
        </div>
        <dl className="account-grid">
          <div>
            <dt>登录状态</dt>
            <dd>{configured ? "已配置" : <span className="muted">未配置</span>}</dd>
          </div>
          <div>
            <dt>网关</dt>
            <dd>
              <code>{wb?.baseUrl ?? "—"}</code>
            </dd>
          </div>
          <div>
            <dt>可用模型</dt>
            <dd>{configured ? `${wb?.models ?? 0} 个` : "—"}</dd>
          </div>
          <div>
            <dt>本机接口</dt>
            <dd>
              <code>{endpoint}</code>
            </dd>
          </div>
          <div>
            <dt>续期</dt>
            <dd>{configured ? "自动（401/403 时刷新）" : "—"}</dd>
          </div>
          <div>
            <dt>凭据文件</dt>
            <dd>
              <code className="path-text">{wb?.authFile ?? "—"}</code>
            </dd>
          </div>
        </dl>
        {wb?.failure ? (
          <p className="notice is-bad" role="alert">
            {wb.failure}
          </p>
        ) : null}
      </section>

      <section className="section" aria-labelledby="wb-auth-title">
        <div className="section-heading">
          <h2 id="wb-auth-title">{configured ? "更新凭据" : "填写凭据"}</h2>
        </div>
        <div className="credential-form">
          <label>
            <span>accessToken</span>
            <input
              type="password"
              value={accessToken}
              onChange={(event) => setAccessToken(event.target.value)}
              placeholder="从 WorkBuddy 客户端的请求头里取 Bearer"
              autoComplete="off"
              spellCheck={false}
            />
          </label>
          <label>
            <span>refreshToken</span>
            <input
              type="password"
              value={refreshToken}
              onChange={(event) => setRefreshToken(event.target.value)}
              placeholder="用于 token 过期后自动续期"
              autoComplete="off"
              spellCheck={false}
            />
          </label>
          <div className="credential-row">
            <label>
              <span>uid（可选）</span>
              <input
                value={uid}
                onChange={(event) => setUid(event.target.value)}
                autoComplete="off"
                spellCheck={false}
              />
            </label>
            <label>
              <span>domain（可选）</span>
              <input
                value={domain}
                onChange={(event) => setDomain(event.target.value)}
                placeholder="留空走国内站点"
                autoComplete="off"
                spellCheck={false}
              />
            </label>
          </div>
          <div className="credential-actions">
            <button
              type="button"
              className="button button-primary"
              onClick={() => void submit()}
              disabled={saving || !accessToken.trim() || !refreshToken.trim()}
            >
              {saving ? "验证中…" : "保存并验证"}
            </button>
            <span className="muted">
              保存后会立即拉取一次模型列表，成功即代表可用。
            </span>
          </div>
          {failure ? (
            <p className="notice is-bad" role="alert">
              {failure}
            </p>
          ) : null}
        </div>
      </section>

      <section className="section" aria-labelledby="wb-models-title">
        <ModelList
          models={models}
          selectedIds={provider.selectedModels}
          onSelect={onSelectModels}
          disabled={busy === "models"}
          provider={provider.name}
        />
      </section>
    </div>
  );
}

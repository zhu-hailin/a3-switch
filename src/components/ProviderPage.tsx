import type { ReactNode } from "react";
import type {
  CredentialInfo,
  ProviderConfig,
  RelayStatus,
} from "../bindings";
import type { CheckinView, UsageView } from "../App";
import { ProviderActivity } from "./ProviderActivity";
import { AccountPanel, CreditsPanel } from "./AccountCredits";
import { ProviderMark, providerName } from "./icons";

type Props = {
  onDetails: () => void;
  provider: ProviderConfig;
  credential: CredentialInfo | null;
  modelList: ReactNode;
  status: RelayStatus | null;
  busy: string | null;
  checkin: CheckinView | null;
  usage: UsageView | null;
  checkinBusy: boolean;
  onToggleEnabled: (enabled: boolean) => void;
  onToggleCheckin: (enabled: boolean) => void;
  onCheckinNow: () => void;
};

/**
 * Provider detail: account state, quota, check-in and the model picker.
 */
export function ProviderPage({
  provider,
  credential,
  modelList,
  status,
  busy,
  checkin,
  usage,
  checkinBusy,
  onDetails,
  onToggleEnabled,
  onToggleCheckin,
  onCheckinNow,
}: Props) {
  const providerTitle = (
    <div className="page-title">
      <ProviderMark id={provider.id} size={30} />
      <h1>{providerName(provider)}</h1>
    </div>
  );

  return (
    <div className="page-content">
      <div className="provider-intro">
      <header className="page-heading">
        {providerTitle}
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
      <ProviderActivity onDetails={onDetails} provider={provider.id} enabled={provider.enabled}
        running={!!status?.running} connected={!!credential?.userIdPresent} />
      </div>

      <AccountPanel
        login={credential?.userIdPresent ? "已登录" : "未接入"}
        expiresAt={credential?.expiresAt}
        refreshable={credential?.refreshable}
        source={credential?.source === "local-storage" ? "本机登录状态" : credential?.source === "cloud-account" ? "云端账号池" : credential?.source || "—"}
        gateway={String(provider.options?.baseUrl ?? "—")}
        status={status}
      />
      <CreditsPanel provider={provider.id} usage={usage} checked={checkin?.checkedIn}
        deviceChecked={checkin?.didCheckedIn === true}
        credits={checkin?.credits} streak={checkin?.streakDays} busy={checkinBusy} disabled={!credential || checkin?.enable === false}
        unavailable={checkin?.enable === false} onClaim={onCheckinNow} />

      {modelList}
    </div>
  );
}

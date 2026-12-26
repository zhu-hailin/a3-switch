import type { ReactNode } from "react";
import type {
  CredentialInfo,
  ProviderConfig,
  RelayStatus,
} from "../bindings";
import type { UsageView } from "../App";
import { ProviderActivity } from "./ProviderActivity";
import { AccountPanel, QuotaPanel } from "./AccountCredits";
import { ProviderMark, providerName } from "./icons";

type Props = {
  onDetails: () => void;
  provider: ProviderConfig;
  credential: CredentialInfo | null;
  modelList: ReactNode;
  status: RelayStatus | null;
  busy: string | null;
  usage: UsageView | null;
  onToggleEnabled: (enabled: boolean) => void;
};

/**
 * Provider detail: account state, quota, and the model picker.
 */
export function ProviderPage({
  provider,
  credential,
  modelList,
  status,
  busy,
  usage,
  onDetails,
  onToggleEnabled,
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
      <QuotaPanel provider={provider.id} usage={usage} />

      {modelList}
    </div>
  );
}

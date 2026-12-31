import { QUOTA_FULL, quantifyQuota } from "../quota";

function money(value: number) {
  return value.toLocaleString("zh-CN", {
    minimumFractionDigits: 2,
    maximumFractionDigits: 2,
  });
}

type Props = {
  balance: number;
  cached?: boolean;
  title?: string;
  className?: string;
};

/** Shared by account cards and provider quota panels. */
export function QuotaMeter({ balance, cached, title, className }: Props) {
  const quota = quantifyQuota(balance);
  if (!quota) return <span className="muted">—</span>;
  const ratio = Number(quota.percent.toFixed(1));
  const valueText = quota.overflowing
    ? `${money(quota.balance)} 积分，满额 ${money(QUOTA_FULL)}，溢出 ${money(quota.overflow)}`
    : `${money(quota.balance)} / ${money(QUOTA_FULL)} 积分`;

  return (
    <div className={"credit-balance" + (className ? " " + className : "")} title={title}>
      <span className="credit-amount">
        {cached && <span className="credit-cached">缓存</span>}
        <strong>{money(quota.balance)}</strong>
        <span className="muted"> / {money(QUOTA_FULL)}</span>
        {quota.overflowing && (
          <span className="credit-overflow" title={`超过满额 ${money(QUOTA_FULL)} 的部分`}>
            溢出 +{money(quota.overflow)}
          </span>
        )}
      </span>
      <div className="credit-meter" data-low={quota.percent <= 15}>
        <div
          className="credit-track"
          role="progressbar"
          aria-label="剩余额度"
          aria-valuemin={0}
          aria-valuemax={100}
          aria-valuenow={Number(quota.percent.toFixed(2))}
          aria-valuetext={valueText}
        >
          <div className="credit-fill" style={{ transform: `translateX(${quota.percent - 100}%)` }} />
        </div>
        <span className="credit-ratio">{ratio}%</span>
      </div>
    </div>
  );
}

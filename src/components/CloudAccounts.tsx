import { ProviderMark, providerLabel } from "./icons";

const providers = [
  { id: "trae", reason: "当前转接依赖本机 Trae 客户端的登录状态和设备信息。" },
  { id: "workbuddy", reason: "本地一键授权只校验已有登录状态，无法单独登录另一个账号。" },
];

export function CloudAccounts() {
  return (
    <div className="page-content">
      <header className="page-heading"><h1>云端账号</h1></header>
      <section className="section" aria-labelledby="cloud-status">
        <div className="section-heading"><h2 id="cloud-status">独立登录</h2></div>
        <dl className="settings-list">
          {providers.map(({ id, reason }) => (
            <div key={id} className="settings-row">
              <dt className="cloud-name"><ProviderMark id={id} />{providerLabel(id)}</dt>
              <dd>
                <strong>暂未接入</strong>
                <p className="muted">{reason}</p>
              </dd>
            </div>
          ))}
        </dl>
        <p className="muted">A3 暂不支持使用账号密码登录云端供应商。查看此页不会切换本机账号或消耗额度。</p>
      </section>
    </div>
  );
}

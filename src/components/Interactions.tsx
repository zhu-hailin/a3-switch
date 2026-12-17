import { useEffect, useState, type ReactNode } from "react";
import { ArrowLeft, ChevronLeft, Copy, List, Trash2 } from "lucide-react";
import { interactionClear, interactionDetail, interactionList, type Interaction, type InteractionPart, type InteractionRow } from "../bindings";
import { effortLabel } from "./effort";
import { providerLabel } from "./icons";
import { RunningStatus } from "./RunningStatus";
import "./interactions.css";

const ms = (n: number) => n < 1000 ? n + " ms" : (n / 1000).toFixed(2) + " s";
const bytes = (n: number) => n < 1024 ? n + " B" : (n / 1024).toFixed(1) + " KiB";
const clock = (n: number) => new Date(n).toLocaleTimeString("zh-CN", { hour12: false });
const reasons: Record<string, string> = {
  stop: "正常结束", end_turn: "正常结束", tool_use: "请求工具", tool_calls: "请求工具",
  length: "达到长度上限", max_tokens: "达到长度上限", stop_sequence: "命中停止序列",
  content_filter: "内容过滤", function_call: "调用函数",
};
const status = (r: InteractionRow) => r.error ? "失败" : !r.done ? r.phase : r.calls ? "工具调用 × " + r.calls : "已完成";

function Preview({ part, label }: { part: InteractionPart; label: string }) {
  const [open, setOpen] = useState(false);
  const [copied, setCopied] = useState("");
  let value = part.text;
  if (open && /^[\s]*[\[{]/.test(value)) {
    try { value = JSON.stringify(JSON.parse(value), null, 2); } catch { /* Partial JSON stays readable. */ }
  }
  return <details onToggle={e => setOpen(e.currentTarget.open)}>
    <summary>{label}{part.failed && " · 失败"}{part.clipped && " · 已截断"}</summary>
    {open && <div className="ix-preview">
      <button onClick={async () => {
        try { await navigator.clipboard.writeText(value); setCopied("已复制"); }
        catch { setCopied("复制失败"); }
      }}><Copy size={12}/>{copied || "复制"}</button>
      <pre>{value || "（空）"}</pre>
    </div>}
  </details>;
}

function Step({ title, at, children }: { title: string; at: number; children?: ReactNode }) {
  return <li><div className="ix-line"><b>{title}</b><time>{ms(at)}</time></div>{children}</li>;
}

function Timeline({ data: d, select }: { data: Interaction; select: (id: number) => void }) {
  const r = d.row;
  const elapsed = r.done ? r.elapsed : Math.max(r.elapsed, Date.now() - r.started);
  const back = d.first != null || d.thinking != null || r.calls > 0;
  return <>
    <div className="ix-route" data-live={!r.done} data-return={back}>
      <span>{r.source}</span><i/><strong>A3</strong><i/><span>{providerLabel(r.provider)}</span>
    </div>
    <div className="ix-body">
      <div className="ix-line"><b>{r.model}</b><time>#{r.id}</time></div>
      <p>{clock(r.started)} · {ms(elapsed)} · {r.exact ? "" : "≈"}{r.tokens} 输出 Token
        {elapsed > 0 && r.tokens > 0 && " · " + (1000 * r.tokens / elapsed).toFixed(1) + " Token/s"}</p>
      <ol>
        <Step title="收到客户端请求" at={0}>
          <p>{d.protocol} · {d.stream ? "流式" : "非流式"} · {bytes(d.bytes)}</p>
          <p>{d.requested} · {d.messages} 条消息 · {d.tools} 个工具</p>
          {d.parts.map((p,i) => p.kind === "input" || p.kind === "result" ?
            <Preview key={i} part={p} label={p.kind === "input" ? "本轮输入" : "工具结果 · " + p.id}/> : null)}
        </Step>
        {d.converted != null && <Step title="协议转换完成" at={d.converted}>
          <p>{d.protocol} → {providerLabel(r.provider)} · {r.model}{d.effort && " · 思考深度 " + effortLabel(d.effort)}</p>
        </Step>}
        {d.sent != null && <Step title="发送到上游" at={d.sent}>
          <p>{clock(r.started + d.sent)}{d.upstream != null && " · " + bytes(d.upstream)}
            {d.headers != null && " · 等待响应头 " + ms(d.headers - d.sent)}</p>
        </Step>}
        {d.headers != null && <Step title="收到响应头" at={d.headers}/>}
        {d.thinking != null && <Step title="模型思考" at={d.thinking}><p>{ms(d.thought_ms)} · {d.fragments} 个片段</p></Step>}
        {d.parts.map((p,i) => {
          if (p.kind === "text") return <Step key={i} title={p.at === d.first ? "首段正文" : "返回正文"} at={p.at}>
            <Preview part={p} label="回答内容"/></Step>;
          if (p.kind !== "call") return null;
          const link = d.links.find(l => l.id === p.id);
          return <Step key={i} title={"工具 · " + (p.name || "未收到工具名")} at={p.at}>
            <code>{p.id}</code><Preview part={p} label="调用参数"/>
            {link ? <><Preview part={link.result} label="工具结果"/>
              <button className="ix-link" onClick={() => select(link.request)}>查看回传请求 #{link.request} →</button></>
              : <p>尚未匹配到结果</p>}
          </Step>;
        })}
        {(r.done || r.error) && <Step title={r.error ? r.phase + " · " + (r.error.includes("取消") ? "连接中断或取消" : "失败") : "回合结束"} at={elapsed}>
          {r.error && <p className="ix-error">{r.error}</p>}
          {d.dropped && <p className="ix-error">检测到缺少工具名的片段</p>}
          {d.clipped && <p>记录已截断</p>}
          {r.done && <><p>输入 {d.input ?? "—"} · 输出 {r.exact ? r.tokens : "—"} Token</p>
            <p>上游 {d.raw == null ? "未上报" : JSON.stringify(d.raw)} → 客户端 {d.finish ?? "—"}</p>
            {d.raw && <p>{Object.prototype.hasOwnProperty.call(reasons, d.raw) ? reasons[d.raw] : "未知结束原因"}</p>}</>}
        </Step>}
      </ol>
      {!r.done && !r.error && <>
        <RunningStatus started={r.started} phase={r.phase} />
        {d.dropped && <p className="ix-error ix-running-note">检测到缺少工具名的片段</p>}
        {d.clipped && <p className="ix-running-note">记录已截断</p>}
      </>}
    </div>
  </>;
}

const filters = ["全部", "进行中", "工具调用", "失败"];
export function Interactions({ provider, onBack }: { provider: string; onBack: () => void }) {
  const [rows, setRows] = useState<InteractionRow[]>([]);
  const [data, setData] = useState<Interaction | null>(null);
  const [pin, setPin] = useState<number | null>(null);
  const [filter, setFilter] = useState(0);
  const [narrowDetail, show] = useState(false);
  const [epoch, refresh] = useState(0);
  const [error, setError] = useState(false);
  const [readError, setReadError] = useState(false);
  const [clearError, setClearError] = useState(false);
  const visible = rows.filter(r => [true, !r.done, r.calls > 0, !!r.error][filter]);
  const selected = pin ?? visible[0]?.id;
  useEffect(() => {
    let live = true;
    let timer: number;
    async function poll() {
      try {
        const next = await interactionList(provider);
        if (live) { setRows(next); setError(false); }
      } catch { if (live) setError(true); }
      if (live) timer = window.setTimeout(poll, 300);
    }
    void poll();
    return () => { live = false; clearTimeout(timer); };
  }, [provider, epoch]);
  const revision = rows.find(r => r.id === selected)?.revision;
  const changes = rows.map(r => r.id + ":" + r.calls + ":" + r.done).join(",");
  useEffect(() => {
    let live = true;
    if (selected == null || revision == null) { setData(null); return; }
    setReadError(false);
    interactionDetail(provider, selected).then(d => {
      if (live) { setData(d); setReadError(!d); }
    }).catch(() => { if (live) { setData(null); setReadError(true); } });
    return () => { live = false; };
  }, [provider, selected, revision, changes, epoch]);
  function select(id: number) { setPin(id); show(true); }
  function follow() { setPin(null); setFilter(0); }
  return <section className="ix" data-provider={provider} data-detail={narrowDetail}>
    <header>
      <button aria-label="返回供应商" onClick={onBack}><ArrowLeft size={19}/></button>
      <h1>{providerLabel(provider)} · 交互详情</h1>
      <button className="ix-follow" disabled={pin == null && !filter} onClick={follow}>
        {pin != null || filter ? "回到实时" : "● 实时更新"}
      </button>
      <button title="清空该供应商已结束的记录，保留进行中的请求" disabled={!rows.some(r=>r.done)} onClick={async () => {
        try { await interactionClear(provider); setClearError(false); setData(null); setRows([]); follow(); show(false); refresh(v => v+1); }
        catch { setClearError(true); }
      }}><Trash2 size={14}/>清空记录</button>
    </header>
    {(error || clearError) && <p className="ix-error">{error ? "暂时无法获取请求记录" : "清空失败，请重试"}</p>}
    <div className="ix-grid">
      <aside>
        <div className="ix-line"><b>最近请求</b>
          <select aria-label="筛选请求" value={filter} onChange={e=>{setFilter(+e.target.value);setPin(null);}}>
            {filters.map((s,i)=><option key={s} value={i}>{s}</option>)}
          </select>
        </div>
        <div className="ix-list">
          {visible.map(r=><button key={r.id} aria-pressed={selected===r.id} onClick={()=>select(r.id)}>
            <span className="ix-line"><b>{clock(r.started)}</b><small className={r.error ? "ix-error" : ""}>{status(r)}</small></span>
            <span title={r.model}>{r.model}</span>
            <span>{ms(r.elapsed)} · {r.exact ? "" : "≈"}{r.tokens} Token</span>
          </button>)}
          {!visible.length && <p>暂无请求</p>}
        </div>
      </aside>
      <article>
        <button className="ix-list-back" onClick={()=>show(false)}><ChevronLeft size={15}/><List size={14}/>请求列表</button>
        {data && data.row.id===selected ? <Timeline key={selected} data={data} select={id=>{setFilter(0); select(id);}}/> :
          readError && revision != null ? <button className="ix-empty" onClick={()=>refresh(v=>v+1)}>读取失败，点击重试</button> :
          <p className="ix-empty">{pin!=null && revision==null ? "该请求已移出记录" : selected!=null ? "正在读取交互详情…" : "等待客户端发起请求"}</p>}
      </article>
    </div>
  </section>;
}

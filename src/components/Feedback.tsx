import { createContext, useCallback, useContext, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { CircleAlert, CircleCheck, Info, TriangleAlert, X } from "lucide-react";
import "./feedback.css";

const icons = { error: CircleAlert, success: CircleCheck, info: Info, warning: TriangleAlert };
type Tone = keyof typeof icons;
type Notice = { id: number; tone: Tone; title: string; text: string; count: number };
type Question = { title: string; text: string; action: string; danger?: boolean };
type Pending = Question & { id: number; resolve: (answer: boolean) => void };
type Feedback = {
  notify: (tone: Tone, title: string, text?: string) => void;
  confirmAction: (question: Question) => Promise<boolean>;
};

const Context = createContext<Feedback | null>(null);
export function useFeedback() {
  const value = useContext(Context);
  if (!value) throw new Error("FeedbackProvider missing");
  return value;
}

function Notification({ item, remove }: { item: Notice; remove: (id: number) => void }) {
  const { title, text, tone, count } = item;
  const Icon = icons[tone];
  const [closing, setClosing] = useState(false);
  const [hover, setHover] = useState(false);
  const [focus, setFocus] = useState(false);
  const paused = hover || focus;

  useEffect(() => {
    if (closing || paused) return;
    const timer = window.setTimeout(() => setClosing(true), tone === "error" || text.length > 50 ? 6500 : 4000);
    return () => window.clearTimeout(timer);
  }, [closing, paused, count, tone, text]);

  useEffect(() => {
    if (!closing) return;
    const timer = window.setTimeout(() => remove(item.id), 240);
    return () => window.clearTimeout(timer);
  }, [closing, item.id, remove]);

  return (
    <div className="feedback-slot" data-closing={closing}>
      <div className="feedback-clip">
        <article className="feedback-note" data-tone={tone} role={tone === "error" ? "alert" : "status"}
          onMouseEnter={() => setHover(true)} onMouseLeave={() => setHover(false)}
          onFocus={() => setFocus(true)} onBlur={() => setFocus(false)}>
          <span className="feedback-icon"><Icon size={18} aria-hidden /></span>
          <div>
            <strong>{title}{count > 1 && <small> × {count}</small>}</strong>
            {text && <p>{text}</p>}
          </div>
          <button className="feedback-close" type="button" aria-label="关闭通知" onClick={() => setClosing(true)}>
            <X size={15} aria-hidden />
          </button>
        </article>
      </div>
    </div>
  );
}

function Confirmation({ question, answer }: { question: Pending; answer: (value: boolean) => void }) {
  const ref = useRef<HTMLDialogElement>(null);
  const [decision, setDecision] = useState<boolean | null>(null);
  useEffect(() => {
    if (decision === null) return;
    const timer = window.setTimeout(() => answer(decision), 145);
    return () => window.clearTimeout(timer);
  }, [decision, answer]);
  function choose(value: boolean) {
    if (decision !== null) return;
    if (window.matchMedia("(prefers-reduced-motion: reduce)").matches) answer(value);
    else setDecision(value);
  }
  useLayoutEffect(() => {
    const dialog = ref.current!;
    dialog.showModal();
    return () => dialog.close();
  }, []);
  return (
    <dialog className="feedback-dialog" data-closing={decision !== null} ref={ref} aria-labelledby="question-title" aria-describedby="question-body"
      onCancel={event => { event.preventDefault(); choose(false); }}
      onClick={event => { if (event.target === event.currentTarget) choose(false); }}>
      <div className="feedback-content">
        <header>
          <span className="feedback-icon" data-tone={question.danger ? "warning" : "info"}>
            {question.danger ? <TriangleAlert size={18} /> : <Info size={18} />}
          </span>
          <h2 id="question-title">{question.title}</h2>
          <button className="feedback-close" type="button" aria-label="关闭" onClick={() => choose(false)}><X size={16} /></button>
        </header>
        <p id="question-body">{question.text}</p>
        <footer>
          <button className="button" type="button" onClick={() => choose(false)}>取消</button>
          <button className="button button-primary" data-danger={question.danger} type="button" onClick={() => choose(true)}>{question.action}</button>
        </footer>
      </div>
    </dialog>
  );
}

export function FeedbackProvider({ children }: { children: ReactNode }) {
  const serial = useRef(0);
  const [items, setItems] = useState<Notice[]>([]);
  const [questions, setQuestions] = useState<Pending[]>([]);
  const feedback = useMemo<Feedback>(() => ({
    notify(tone, title, text = "") {
      const item = { id: ++serial.current, tone, title, text, count: 1 };
      setItems(current => {
        const match = current.find(n => n.tone === tone && n.title === title && n.text === text);
        return match ? current.map(n => n === match ? { ...item, count: n.count + 1 } : n) : [...current, item];
      });
    },
    confirmAction: question => new Promise(resolve => {
      const pending = { ...question, id: ++serial.current, resolve };
      setQuestions(current => [...current, pending]);
    }),
  }), []);
  const remove = useCallback((id: number) => setItems(current => current.filter(n => n.id !== id)), []);
  const question = questions[0];
  const answer = useCallback((value: boolean) => {
    question.resolve(value);
    setQuestions(current => current.slice(1));
  }, [question]);
  return (
    <Context.Provider value={feedback}>
      {children}
      {createPortal(<>
        <aside className="feedback-stack" aria-label="操作通知">
          {items.slice(0, 4).map(item => <Notification key={item.id} item={item}
            remove={remove} />)}
        </aside>
        {question && <Confirmation key={question.id} question={question} answer={answer} />}
      </>, document.body)}
    </Context.Provider>
  );
}

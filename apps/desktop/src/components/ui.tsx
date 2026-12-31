import { useEffect, useRef, useState, type Ref } from 'react';
import { clipboardWrite, MAX_CHAT, utf8Len } from '../lib/api';
import type { Msg, Toast } from '../lib/utils';

const circle = (cx: number, cy: number, r: number) => `M${cx - r} ${cy}a${r} ${r} 0 1 0 ${2 * r} 0a${r} ${r} 0 1 0 ${-2 * r} 0`;
const PATHS = {
  home: 'M3 10.5 12 3l9 7.5V20a1 1 0 0 1-1 1h-5v-6h-6v6H4a1 1 0 0 1-1-1z',
  monitor: 'M4 4h16a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2zM8 21h8M12 17v4',
  book: 'M5 4.5A1.5 1.5 0 0 1 6.5 3H19v15H6.5A1.5 1.5 0 0 0 5 19.5zM5 19.5A1.5 1.5 0 0 0 6.5 21H19v-3M9 8h6',
  clock: `${circle(12, 12, 9)}M12 7v5l3 2`,
  sliders: `M4 7h9M17 7h3M4 17h3M11 17h9${circle(15, 7, 2)}${circle(9, 17, 2)}`,
  copy: 'M11 9h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2h-8a2 2 0 0 1-2-2v-8a2 2 0 0 1 2-2zM5 15V5a2 2 0 0 1 2-2h8',
  link: 'M10 14a4 4 0 0 0 5.7 0l3-3a4 4 0 0 0-5.7-5.7l-1 1M14 10a4 4 0 0 0-5.7 0l-3 3a4 4 0 0 0 5.7 5.7l1-1',
  star: 'M12 3l2.8 5.7 6.2.9-4.5 4.4 1 6.2L12 17.3l-5.5 2.9 1-6.2L3 9.6l6.2-.9z',
  chat: 'M21 12a8 8 0 0 1-11.6 7.1L4 20l1-4.6A8 8 0 1 1 21 12z',
  x: 'M6 6l12 12M18 6 6 18',
  refresh: 'M20 11a8 8 0 1 0-2.3 5.7M20 4v7h-7',
  folder: 'M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z',
  plus: 'M12 5v14M5 12h14',
  out: 'M7 17 17 7M8 7h9v9',
  in: 'M17 7 7 17M16 17H7V8',
  search: `${circle(11, 11, 7)}M20 20l-3.5-3.5`,
  edit: 'M4 20h4L19 9l-4-4L4 16zM13.5 6.5l4 4',
  send: 'M4 12 20 4l-6 16-3-7z',
  eye: `M2 12s3.5-7 10-7 10 7 10 7-3.5 7-10 7S2 12 2 12z${circle(12, 12, 3)}`,
  eyeOff: `M2 12s3.5-7 10-7 10 7 10 7-3.5 7-10 7S2 12 2 12z${circle(12, 12, 3)}M3 3l18 18`,
  mouse: 'M12 3a6 6 0 0 1 6 6v6a6 6 0 0 1-12 0V9a6 6 0 0 1 6-6zM12 7v3',
  clipboard: 'M9 4h6v3H9zM9 5H6a1 1 0 0 0-1 1v14a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1V6a1 1 0 0 0-1-1h-3',
  file: 'M6 3h8l5 5v12a1 1 0 0 1-1 1H6a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1zM14 3v5h5',
  shield: 'M12 3l8 3v6c0 4.5-3.4 8-8 9-4.6-1-8-4.5-8-9V6z',
  // viewer toolbar
  gauge: 'M4 16a8 8 0 1 1 16 0M12 16l4-5',
  keyboard: 'M3 6h18v12H3zM7 10h.01M11 10h.01M15 10h.01M7 14h10',
  upload: 'M12 16V4M7 9l5-5 5 5M4 20h16',
  type: 'M5 7V5h14v2M12 5v14M9 19h6',
  camera: `M4 8h3l2-3h6l2 3h3v11H4z${circle(12, 13.5, 3.5)}`,
  activity: 'M3 12h4l3 7 4-14 3 7h4',
  expand: 'M4 9V4h5M20 9V4h-5M4 15v5h5M20 15v5h-5',
  shrink: 'M9 4v5H4M15 4v5h5M9 20v-5H4M15 20v-5h5',
  pin: 'M9 4h6l-1 6 4 3H6l4-3zM12 13v7',
  power: 'M12 3v9M6.3 7a8 8 0 1 0 11.4 0',
  check: 'M5 12l5 5 9-10',
};
export type IconName = keyof typeof PATHS;

export function Icon({ name, size = 18 }: { name: IconName; size?: number }) {
  return (
    <svg className="icon" width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor"
      strokeWidth={1.75} strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <path d={PATHS[name]} />
    </svg>
  );
}

export function Logo() {
  return (
    <svg className="logo" width="26" height="26" viewBox="0 0 26 26" aria-hidden="true">
      <rect x="1" y="5" width="15" height="11" rx="2.5" fill="none" stroke="currentColor" strokeWidth="1.8" />
      <rect x="10" y="10" width="15" height="11" rx="2.5" fill="var(--live)" />
      <path d="M15.2 12.4l2.5 6.2 1-2.6 2.6-1z" fill="var(--bg)" />
    </svg>
  );
}

export async function copyText(t: string) {
  try { await navigator.clipboard.writeText(t); } catch { await clipboardWrite(t); }
}

export function Copy({ text, label = 'Copy', icon = 'copy' }: { text: string; label?: string; icon?: IconName }) {
  const [state, setState] = useState<'' | 'ok' | 'fail'>('');
  useEffect(() => {
    if (!state) return;
    const t = setTimeout(() => setState(''), 1500);
    return () => clearTimeout(t);
  }, [state]);
  return (
    <button type="button" className="btn btn-quiet btn-sm" onClick={() => copyText(text).then(() => setState('ok'), () => setState('fail'))}>
      <Icon name={icon} size={15} />
      <span aria-live="polite">{state === 'ok' ? 'Copied' : state === 'fail' ? "Couldn't copy" : label}</span>
    </button>
  );
}

export function Switch({ checked, onChange, label, disabled, big }: {
  checked: boolean; onChange: (v: boolean) => void; label: string; disabled?: boolean; big?: boolean;
}) {
  return (
    <button type="button" role="switch" aria-checked={checked} aria-label={label} disabled={disabled}
      className={`switch${big ? ' switch-big' : ''}`} onClick={() => onChange(!checked)}>
      <span className="switch-thumb" aria-hidden="true" />
    </button>
  );
}

export function SecretInput({ value, onChange, id, placeholder, ref }: {
  value: string; onChange: (v: string) => void; id?: string; placeholder?: string; ref?: Ref<HTMLInputElement>;
}) {
  const [show, setShow] = useState(false);
  return (
    <div className="secret">
      <input id={id} ref={ref} type={show ? 'text' : 'password'} value={value} placeholder={placeholder}
        spellCheck={false} autoComplete="off" onChange={e => onChange(e.target.value)} />
      <button type="button" className="secret-eye" aria-label={show ? 'Hide' : 'Show'} aria-pressed={show}
        title={show ? 'Hide' : 'Show'} onClick={() => setShow(s => !s)}>
        <Icon name={show ? 'eyeOff' : 'eye'} size={16} />
      </button>
    </div>
  );
}

/** Two-step button for destructive actions: first click arms it, second confirms. */
export function ConfirmButton({ label, confirm, onConfirm }: { label: string; confirm: string; onConfirm: () => void }) {
  const [armed, setArmed] = useState(false);
  useEffect(() => {
    if (!armed) return;
    const t = setTimeout(() => setArmed(false), 4000);
    return () => clearTimeout(t);
  }, [armed]);
  return (
    <button type="button" className={`btn ${armed ? 'btn-danger' : 'btn-quiet'}`}
      onClick={() => (armed ? (setArmed(false), onConfirm()) : setArmed(true))}>
      {armed ? confirm : label}
    </button>
  );
}

export function Toasts({ toasts, dismiss }: { toasts: Toast[]; dismiss: (id: number) => void }) {
  return (
    <div className="toasts" role="status" aria-live="polite">
      {toasts.map(t => <ToastItem key={t.id} t={t} dismiss={dismiss} />)}
    </div>
  );
}

function ToastItem({ t, dismiss }: { t: Toast; dismiss: (id: number) => void }) {
  // Errors and toasts with a button stay longer: there's something to read or do.
  useEffect(() => {
    const timer = setTimeout(() => dismiss(t.id), t.tone === 'error' || t.action ? 10000 : 6000);
    return () => clearTimeout(timer);
  }, [t, dismiss]);
  return (
    <div className={`toast${t.tone ? ` toast-${t.tone}` : ''}`}>
      <div className="toast-text">
        <p>{t.text}</p>
        {t.detail && <p className="toast-detail" title={t.detail}>{t.detail}</p>}
      </div>
      {t.action && <button className="btn btn-sm" onClick={() => { t.action!.run(); dismiss(t.id); }}>{t.action.label}</button>}
      <button className="btn btn-quiet btn-icon" aria-label="Dismiss" onClick={() => dismiss(t.id)}><Icon name="x" size={14} /></button>
    </div>
  );
}

const msgTime = (t: number) => new Date(t).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });

/** Chat with the other side, for both the host banner and the viewer. `disabled` says why sending isn't possible. */
export function ChatPanel({ peer, msgs, onSend, onClose, disabled, className }: {
  peer: string; msgs: Msg[]; onSend: (t: string) => boolean | Promise<boolean>; onClose: () => void;
  disabled?: string | null; className: string;
}) {
  const [draft, setDraft] = useState('');
  const log = useRef<HTMLOListElement>(null);
  const tooLong = utf8Len(draft) > MAX_CHAT;
  // scrollTop, not scrollIntoView: that can scroll the page too (and returns a Promise in new Chromium).
  useEffect(() => {
    if (log.current) log.current.scrollTop = log.current.scrollHeight;
  }, [msgs.length]);

  const submit = async (e: { preventDefault(): void }) => {
    e.preventDefault();
    const t = draft.trim();
    if (t && !tooLong && !disabled && (await onSend(t))) setDraft('');
  };
  return (
    <aside className={`chat ${className}`} aria-label={`Chat with ${peer}`} onKeyDown={e => { if (e.key === 'Escape') onClose(); }}>
      <header className="chat-head">
        <h2>Chat with {peer}</h2>
        <button type="button" className="btn btn-quiet btn-icon" aria-label="Close chat" onClick={onClose}><Icon name="x" size={16} /></button>
      </header>
      <ol className="chat-log" ref={log} role="log" aria-live="polite">
        {msgs.length === 0 && <li className="chat-empty">Messages you send appear on {peer}'s screen.</li>}
        {msgs.map((m, i) => (
          <li key={i} className={`bubble${m.me ? ' me' : ''}`}>
            <p>{m.text}</p>
            <time>{m.me ? 'You' : peer}, {msgTime(m.at)}</time>
          </li>
        ))}
      </ol>
      <form className="chat-send" onSubmit={submit}>
        {disabled && <p className="chat-note">{disabled}</p>}
        {tooLong && <p className="chat-note error" role="alert">Too long to send. Messages are limited to {MAX_CHAT / 1024} KB.</p>}
        <textarea aria-label="Message" rows={1} autoFocus value={draft} placeholder="Type a message" disabled={!!disabled}
          onChange={e => setDraft(e.target.value)}
          onKeyDown={e => { if (e.key === 'Enter' && !e.shiftKey) submit(e); }} />
        <button type="submit" className="btn btn-primary" disabled={!!disabled || tooLong || !draft.trim()}>Send</button>
      </form>
    </aside>
  );
}

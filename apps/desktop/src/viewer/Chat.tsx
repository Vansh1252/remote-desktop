import { useEffect, useRef, useState } from 'react';
import type { Session } from '../rtc';
import { Icon, utf8Len } from './ui';

type Msg = { me: boolean; text: string; at: number };
const MAX = 4096;

// Chat history survives reconnects (the hook lives in the Viewer, not per session).
export function useChat(session: Session | null, open: boolean, onIncoming: (text: string) => void) {
  const [msgs, setMsgs] = useState<Msg[]>([]);
  const [unread, setUnread] = useState(0);
  const openRef = useRef(open), notify = useRef(onIncoming);
  openRef.current = open; notify.current = onIncoming;

  useEffect(() => { if (open) setUnread(0); }, [open]);
  useEffect(() => session?.onMessage(m => {
    if (m.t !== 'chat' || typeof m.text !== 'string') return;
    setMsgs(xs => [...xs, { me: false, text: m.text, at: Date.now() }]);
    if (!openRef.current) { setUnread(n => n + 1); notify.current(m.text); }
  }), [session]);

  const send = (text: string) => {
    if (!session?.send({ t: 'chat', text })) return false;
    setMsgs(xs => [...xs, { me: true, text, at: Date.now() }]);
    return true;
  };
  return { msgs, unread, send };
}

const time = (t: number) => new Date(t).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });

export function ChatPanel(p: {
  label: string; msgs: Msg[]; send: (t: string) => boolean; disabled: string | null; onClose: () => void;
}) {
  const [draft, setDraft] = useState('');
  const box = useRef<HTMLTextAreaElement>(null), list = useRef<HTMLOListElement>(null);
  const tooLong = utf8Len(draft) > MAX;

  useEffect(() => { box.current?.focus(); }, []);
  useEffect(() => { list.current?.lastElementChild?.scrollIntoView({ block: 'end' }); }, [p.msgs.length]);

  const submit = () => {
    const t = draft.trim();
    if (t && !tooLong && !p.disabled && p.send(t)) setDraft('');
  };

  return (
    <aside className="rv-panel rv-local" aria-label="Chat">
      <header className="rv-panel-head">
        <h2>Chat with {p.label}</h2>
        <button type="button" className="rv-icon-btn" onClick={p.onClose} aria-label="Close chat"><Icon name="x" /></button>
      </header>
      <ol className="rv-chat" ref={list}>
        {p.msgs.length === 0 && <li className="rv-empty">Messages you send appear on {p.label}'s screen.</li>}
        {p.msgs.map((m, i) => (
          <li key={i} className={`rv-bubble${m.me ? ' is-me' : ''}`}>
            <p>{m.text}</p>
            <time>{m.me ? 'You' : p.label}, {time(m.at)}</time>
          </li>
        ))}
      </ol>
      <form className="rv-compose" onSubmit={e => { e.preventDefault(); submit(); }}>
        {p.disabled && <p className="rv-note">{p.disabled}</p>}
        {tooLong && <p className="rv-note is-error">Too long to send. Messages are limited to 4 KB.</p>}
        <textarea ref={box} rows={2} value={draft} placeholder="Type a message" disabled={!!p.disabled}
          onChange={e => setDraft(e.target.value)}
          onKeyDown={e => { if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); submit(); } }} />
        <button type="submit" className="rv-btn rv-btn-primary" disabled={!!p.disabled || tooLong || !draft.trim()}>Send</button>
      </form>
    </aside>
  );
}

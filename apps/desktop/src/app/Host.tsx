// Everything about *this* PC being viewed: the red banner, the approval dialog, chat, and toasts.
import { useEffect, useRef, useState, type FormEvent } from 'react';
import type { HostStatus, Perms, Via } from '../api';
import { fmtDuration, useNow, type Toast } from './lib';
import { Icon, type IconName } from './ui';

type Session = NonNullable<HostStatus['session']>;
export type Msg = { me: boolean; text: string; at: number };
// So the user can tell a request from across the room from one across the world.
const viaText = (via: Via) => (via === 'internet' ? 'Over the internet' : 'On your network');

const PERMS: [keyof Perms, string, IconName][] = [
  ['control', 'Mouse & keyboard', 'mouse'],
  ['clipboard', 'Clipboard', 'clipboard'],
  ['files', 'File transfer', 'file'],
];

export function ControlBanner({ session, onDisconnect, onPerms, unread, chatOpen, onChat }: {
  session: Session; onDisconnect: () => void; onPerms: (p: Perms) => void; unread: number; chatOpen: boolean; onChat: () => void;
}) {
  const now = useNow();
  return (
    <div className="alarm" role="region" aria-label="Remote session">
      <span className="alarm-dot" aria-hidden="true" />
      <div className="alarm-who">
        <strong role="alert">{session.name} is controlling this PC</strong>
        <span className="alarm-meta"><span>{viaText(session.via)}, <span className="addr">{session.ip}</span></span><span className="alarm-time">{fmtDuration(now - session.since_ms)}</span></span>
      </div>
      <span className="grow" />
      <div className="perm-group" role="group" aria-label="Allow the viewer to use">
        {PERMS.map(([k, label, icon]) => (
          <button key={k} className="perm" aria-pressed={session.perms[k]} title={`${session.perms[k] ? 'Block' : 'Allow'} ${label.toLowerCase()}`}
            onClick={() => onPerms({ ...session.perms, [k]: !session.perms[k] })}>
            <Icon name={icon} size={15} />{label}
          </button>
        ))}
      </div>
      <button className="perm chat-btn" aria-pressed={chatOpen} onClick={onChat} aria-label={unread ? `Chat, ${unread} unread` : 'Chat'}>
        <Icon name="chat" size={15} />Chat{unread > 0 && <span className="badge" aria-hidden="true">{unread}</span>}
      </button>
      <button className="btn btn-alarm" onClick={onDisconnect}>Disconnect</button>
    </div>
  );
}

export function RequestModal({ req, onRespond }: { req: { name: string; ip: string; via: Via }; onRespond: (accept: boolean) => Promise<unknown> }) {
  const ref = useRef<HTMLDialogElement>(null);
  const declineRef = useRef<HTMLButtonElement>(null);
  const [start] = useState(Date.now);
  const [busy, setBusy] = useState(false);
  const now = useNow();
  const left = Math.max(0, 30 - Math.floor((now - start) / 1000));

  useEffect(() => {
    const d = ref.current!;
    if (!d.open) d.showModal();
    declineRef.current?.focus(); // safe default: Enter/Space on open never accepts by accident
    return () => d.close();
  }, []);
  const answer = (a: boolean) => {
    if (busy) return;
    setBusy(true);
    onRespond(a).finally(() => setBusy(false));
  };

  return (
    <dialog ref={ref} className="modal" aria-labelledby="req-title" aria-describedby="req-desc"
      onCancel={e => { e.preventDefault(); answer(false); }}>
      <span className="modal-icon" aria-hidden="true"><Icon name="shield" size={24} /></span>
      <h2 id="req-title">Connection request</h2>
      <p id="req-desc"><strong>{req.name}</strong> wants to view and control this PC.</p>
      <p className="muted small">{viaText(req.via)}, from <span className="addr">{req.ip}</span></p>
      <p className="muted small">Only accept if you know who this is. You can disconnect at any time.</p>
      <div className="countdown" aria-hidden="true"><span style={{ width: `${(left / 30) * 100}%` }} /></div>
      <p className="muted small">{left > 0 ? `Declines automatically in ${left} s` : 'Request expired'}</p>
      <div className="modal-actions">
        <button ref={declineRef} className="btn" disabled={busy} onClick={() => answer(false)}>Decline</button>
        <button className="btn btn-primary" disabled={busy || left === 0} onClick={() => answer(true)}>Accept</button>
      </div>
    </dialog>
  );
}

export function ChatPanel({ peer, msgs, onSend, onClose }: {
  peer: string; msgs: Msg[]; onSend: (t: string) => Promise<boolean>; onClose: () => void;
}) {
  const [text, setText] = useState('');
  const end = useRef<HTMLDivElement>(null);
  const input = useRef<HTMLInputElement>(null);
  useEffect(() => { input.current?.focus(); }, []);
  useEffect(() => { end.current?.scrollIntoView({ block: 'end' }); }, [msgs.length]);
  const submit = async (e: FormEvent) => {
    e.preventDefault();
    const t = text.trim();
    if (t && (await onSend(t))) setText('');
  };
  return (
    <aside className="chat" aria-label={`Chat with ${peer}`} onKeyDown={e => e.key === 'Escape' && onClose()}>
      <div className="chat-head">
        <strong>Chat with {peer}</strong>
        <span className="grow" />
        <button className="btn btn-quiet btn-icon" aria-label="Close chat" onClick={onClose}><Icon name="x" size={16} /></button>
      </div>
      <div className="chat-log" role="log" aria-live="polite">
        {msgs.length === 0 && <p className="muted empty">Messages you send appear on {peer}'s screen.</p>}
        {msgs.map((m, i) => (
          <div key={i} className={`bubble${m.me ? ' me' : ''}`}>
            <span className="sr-only">{m.me ? 'You' : peer}: </span>{m.text}
          </div>
        ))}
        <div ref={end} />
      </div>
      <form className="chat-send" onSubmit={submit}>
        <input ref={input} aria-label="Message" placeholder="Write a message" maxLength={4000} value={text} onChange={e => setText(e.target.value)} />
        <button className="btn btn-primary btn-icon" type="submit" aria-label="Send"><Icon name="send" size={16} /></button>
      </form>
    </aside>
  );
}

export function Toasts({ toasts, dismiss }: { toasts: Toast[]; dismiss: (id: number) => void }) {
  return (
    <div className="toasts" role="status" aria-live="polite">
      {toasts.map(t => (
        <div key={t.id} className={`toast${t.tone ? ` toast-${t.tone}` : ''}`}>
          <span className="toast-text">{t.text}</span>
          {t.action && <button className="btn btn-sm" onClick={() => { t.action!.run(); dismiss(t.id); }}>{t.action.label}</button>}
          <button className="btn btn-quiet btn-icon" aria-label="Dismiss" onClick={() => dismiss(t.id)}><Icon name="x" size={14} /></button>
        </div>
      ))}
    </div>
  );
}

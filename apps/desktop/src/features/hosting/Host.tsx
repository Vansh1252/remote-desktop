// *This* PC being viewed: the red banner and the approval dialog.
import { useEffect, useRef, useState } from 'react';
import { APPROVAL_S, type HostSession, type Pending, type Perms, type Via } from '../../lib/api';
import { fmtDuration, secondsLeft, useNow } from '../../lib/utils';
import { Icon, type IconName } from '../../components/ui';

// So the user can tell a request from across the room from one across the world.
const viaText = (via: Via) => (via === 'internet' ? 'Over the internet' : 'On your network');

const PERMS: [keyof Perms, string, IconName][] = [
  ['control', 'Mouse & keyboard', 'mouse'],
  ['clipboard', 'Clipboard', 'clipboard'],
  ['files', 'File transfer', 'file'],
];

export function ControlBanner({ session, onDisconnect, onPerms, unread, chatOpen, onChat }: {
  session: HostSession; onDisconnect: () => void; onPerms: (p: Perms) => void; unread: number; chatOpen: boolean; onChat: () => void;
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

export function RequestModal({ req, onRespond }: { req: Pending; onRespond: (accept: boolean) => Promise<unknown> }) {
  const ref = useRef<HTMLDialogElement>(null);
  const declineRef = useRef<HTMLButtonElement>(null);
  const [busy, setBusy] = useState(false);
  // Counts down to the host's own deadline, so Accept can't outlive the request.
  const now = useNow();
  const left = secondsLeft(req.expires_ms, now);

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
      <div className="countdown" aria-hidden="true"><span style={{ width: `${Math.min(1, left / APPROVAL_S) * 100}%` }} /></div>
      <p className="muted small">{left > 0 ? `Declines automatically in ${left} s` : 'Request expired'}</p>
      <div className="modal-actions">
        <button ref={declineRef} className="btn" disabled={busy} onClick={() => answer(false)}>Decline</button>
        <button className="btn btn-primary" disabled={busy || left === 0} onClick={() => answer(true)}>Accept</button>
      </div>
    </dialog>
  );
}

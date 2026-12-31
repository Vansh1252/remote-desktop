import { useState, type ReactNode } from 'react';
import { inApp, shareLink, type HostStatus, type Online } from '../../lib/api';
import { fmtId } from '../remote-session/rtc';
import { ConnectForm } from '../remote-session/Connect';
import type { Settings } from '../../lib/settings';
import { groupCode, withPort, type Target } from '../../lib/utils';
import { Copy, Icon, Switch } from '../../components/ui';

const CHIP: Record<Online['state'], [string, string]> = {
  online: ['Online', 'is-live'], connecting: ['Connecting', ''], error: ['Error', 'is-alarm'], off: ['Off', ''],
};

// AnyDesk-style "Your ID": reachable from anywhere through the connection server (PROTOCOL §5).
function IdBlock({ online, hasServer, goSettings }: { online: Online; hasServer: boolean; goSettings: () => void }) {
  const [chip, dot] = CHIP[online.state];
  const id = online.state === 'online' && online.id ? fmtId(online.id) : '';
  return (
    <div className="id-block">
      <div className="id-head">
        <span className="label">Your ID</span>
        <span className={`net-chip is-${online.state}`}><span className={`state-dot ${dot}`} aria-hidden="true" />{chip}</span>
      </div>
      {id && <div className="code-row"><span className="code">{id}</span><Copy text={id} /></div>}
      {online.state === 'error' ? <span className="hint error">Couldn't connect to the connection server: {online.error || 'unknown error'}</span>
        : online.state === 'connecting' ? <span className="hint">Connecting to the connection server…</span>
        : online.state === 'online' ? <span className="hint">Give someone this ID and the session code to connect from anywhere.</span>
        : <span className="hint">{hasServer ? 'Internet connections are off.' : 'Set a connection server to connect from anywhere, not just this network. '}
            {!hasServer && <button className="link" onClick={goSettings}>Set up</button>}</span>}
    </div>
  );
}

// mine: the signed-in account's devices (features/devices/MyDevices.tsx); null when signed out.
export default function Home({ status, engineErr, settings, name, onToggle, connect, goSettings, mine }: {
  status: HostStatus | null; engineErr: string; settings: Settings; name: string;
  onToggle: () => Promise<unknown>; connect: (t: Target) => string | null; goSettings: () => void; mine: ReactNode;
}) {
  const [busy, setBusy] = useState(false);
  const on = !!status?.hosting;
  const toggle = async () => { setBusy(true); await onToggle(); setBusy(false); };

  return (
    <div className="page">
      {inApp && <section className={`hero${on ? ' is-on' : ''}`} aria-labelledby="dev-title">
        <div className="hero-top">
          <span className="beacon" aria-hidden="true"><Icon name="monitor" size={22} /></span>
          <div className="hero-title">
            <h1 id="dev-title">{name}</h1>
            <p className="muted">{on
              ? 'Sharing. Anyone with the session code can ask to connect.'
              : busy && /Linux/.test(navigator.userAgent)
                ? 'If your desktop asks: choose the screen, turn on “Allow Remote Interaction”, then Share.'
                : 'Not sharing. Turn on sharing to let someone connect to this PC.'}</p>
          </div>
          <label className="hero-switch">
            <span>{busy ? (on ? 'Stopping…' : 'Starting…') : on ? 'Sharing on' : 'Sharing off'}</span>
            <Switch big checked={on} disabled={busy} onChange={toggle} label="Share this PC" />
          </label>
        </div>

        {on && status && (
          <div className="hero-body">
            <IdBlock online={status.online} hasServer={!!settings.server} goSettings={goSettings} />
            <div className="code-block">
              <span className="label">Session code</span>
              <div className="code-row">
                <span className="code">{groupCode(status.token)}</span>
                <Copy text={status.token} />
              </div>
              <span className="hint">It works once: a new code appears after each session.</span>
            </div>
            <div className="addr-block">
              <span className="label">Addresses</span>
              {status.addresses.length === 0
                ? <p className="muted">No network address found. Check that this PC is online.</p>
                : (
                  <ul className="addr-list">
                    {status.addresses.map(a => (
                      <li key={a}>
                        <span className="addr">{withPort(a, status.port)}</span>
                        <span className="grow" />
                        <Copy text={withPort(a, status.port)} />
                        <Copy text={shareLink(status, a)} label="Copy link" icon="link" />
                      </li>
                    ))}
                  </ul>
                )}
            </div>
          </div>
        )}

        <div className="hero-foot">
          <Icon name="shield" size={16} />
          <span>{settings.password
            ? 'Unattended access is on: anyone with your password can connect without asking.'
            : settings.requireApproval ? 'You approve every connection.' : 'Anyone with the session code connects without asking.'}</span>
          <button className="link" onClick={goSettings}>Change</button>
        </div>
        {engineErr && <p className="error" role="alert">The sharing service isn't responding: {engineErr}</p>}
      </section>}

      {mine}
      {!inApp && !mine && (
        <section className="card" aria-labelledby="in-title">
          <div className="card-head"><h2 id="in-title">Your PCs</h2></div>
          <p className="muted">Log in with the account you use on your PCs to see them here and connect without a code.</p>
          <div><button className="btn" onClick={goSettings}>Log in</button></div>
        </section>
      )}

      <section className="card" aria-labelledby="qc-title">
        <div className="card-head"><h2 id="qc-title">Connect to another PC</h2></div>
        <ConnectForm connect={connect} idPrefix="qc" />
      </section>
    </div>
  );
}

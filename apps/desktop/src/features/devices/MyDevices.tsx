// "Your devices" on Home: the signed-in account's other PCs (docs/PROTOCOL.md §5.3).
import { useEffect, useState } from 'react';
import { AccountError, myDevices, type MyDevice } from '../authentication/account';
import { errText, unseal } from '../../lib/api';
import type { Account } from '../../lib/settings';
import { ConfirmButton, Icon } from '../../components/ui';
import { fmtId } from '../remote-session/rtc';

const POLL_MS = 15000;

export type Mine = {
  devices: MyDevice[] | null; // null = not loaded yet
  error: { text: string; signedOut: boolean } | null;
  refresh: () => void;
};

/** The signed-in account's devices, refreshed every POLL_MS. Results of another (earlier) login are never shown. */
export function useMyDevices(account: Account | null): Mine {
  const [got, setGot] = useState<{ token: string; devices: MyDevice[] | null; error: Mine['error'] } | null>(null);
  const [run, setRun] = useState(0);
  const server = account?.server, token = account?.token;
  useEffect(() => {
    if (!server || !token) return;
    let stale = false;
    const load = () => unseal(token).then(t => myDevices(server, t)).then(
      devices => { if (!stale) setGot({ token, devices, error: null }); },
      e => {
        if (stale) return;
        const error = { text: errText(e), signedOut: e instanceof AccountError && e.signedOut };
        setGot(g => ({ token, devices: g?.token === token ? g.devices : null, error })); // keep the last list on a blip
      });
    load();
    const t = setInterval(load, POLL_MS);
    return () => { stale = true; clearInterval(t); };
  }, [server, token, run]);
  const mine = got && got.token === token ? got : null;
  return { devices: mine?.devices ?? null, error: mine?.error ?? null, refresh: () => setRun(n => n + 1) };
}

/** Home: the account's other PCs. `selfId`: this PC's device ID, left out of the list. */
export function MyDevices({ mine, selfId, open, remove, goSettings }: {
  mine: Mine; selfId: string | null; open: (d: MyDevice) => void; remove: (d: MyDevice) => void; goSettings: () => void;
}) {
  const others = mine.devices?.filter(d => d.id !== selfId) ?? null;
  return (
    <section className="card" aria-labelledby="my-title">
      <div className="card-head">
        <h2 id="my-title">Your devices</h2>
        <span className="grow" />
        <button className="btn btn-quiet btn-icon" title="Refresh" aria-label="Refresh your devices" onClick={mine.refresh}>
          <Icon name="refresh" size={15} />
        </button>
      </div>
      {mine.error && (
        <p className="error" role="alert">{mine.error.text}{' '}
          {mine.error.signedOut && <button className="link" onClick={goSettings}>Log in</button>}</p>
      )}
      {others === null ? (!mine.error && <p className="muted empty">Loading…</p>)
        : others.length === 0 ? (
          <p className="muted empty">No other PCs yet. Log in to this account on another PC and turn on sharing there.</p>
        ) : (
          <ul className="rows">
            {others.map(d => (
              <li key={d.id} className="row">
                <span className={`state-dot${d.online ? ' is-live' : ''}`} aria-hidden="true" />
                <span className="row-main">
                  <strong>{d.name || fmtId(d.id)}</strong>
                  <span className="muted"><span className="addr">{fmtId(d.id)}</span>, {d.online ? 'online' : 'offline'}</span>
                </span>
                {!d.online && <ConfirmButton label="Remove" confirm="Click again to remove" onConfirm={() => remove(d)} />}
                <button className="btn btn-sm" disabled={!d.online} title={d.online ? undefined : 'Turn on sharing on that PC first'}
                  onClick={() => open(d)}>Connect</button>
              </li>
            ))}
          </ul>
        )}
    </section>
  );
}

// "Your devices" on Home: the signed-in account's other PCs (docs/PROTOCOL.md §5.3).
import { useEffect, useState, type FormEvent } from 'react';
import { AccountError, myDevices, type MyDevice, type MyKey, type Revoked } from '../authentication/account';
import { errText, unseal } from '../../lib/api';
import type { Account } from '../../lib/settings';
import { ConfirmButton, Icon, SecretInput } from '../../components/ui';
import { fmtWhen } from '../../lib/utils';
import { fmtId } from '../remote-session/rtc';

const POLL_MS = 15000;

export type Mine = {
  devices: MyDevice[] | null; // null = not loaded yet
  keys: MyKey[]; // other PCs that logged in but aren't in `devices`
  revoked: Revoked | null; // the account's signed revoked list, as last loaded (checked against its key)
  error: { text: string; signedOut: boolean } | null;
  refresh: () => void;
};

/** The signed-in account's devices, refreshed every POLL_MS. Results of another (earlier) login are never shown. */
export function useMyDevices(account: Account | null): Mine {
  const [got, setGot] = useState<{ token: string; devices: MyDevice[] | null; keys: MyKey[]; revoked: Revoked | null; error: Mine['error'] } | null>(null);
  const [run, setRun] = useState(0);
  const server = account?.server, token = account?.token, accountPub = account?.accountPub;
  useEffect(() => {
    if (!server || !token || !accountPub) return;
    let stale = false;
    const load = () => unseal(token).then(t => myDevices(server, t, accountPub)).then(
      ({ devices, keys, revoked }) => { if (!stale) setGot({ token, devices, keys, revoked, error: null }); },
      e => {
        if (stale) return;
        const error = { text: errText(e), signedOut: e instanceof AccountError && e.signedOut };
        // Keep the last list on a blip.
        setGot(g => (g?.token === token ? { ...g, error } : { token, devices: null, keys: [], revoked: null, error }));
      });
    load();
    const t = setInterval(load, POLL_MS);
    return () => { stale = true; clearInterval(t); };
  }, [server, token, accountPub, run]);
  const mine = got && got.token === token ? got : null;
  return { devices: mine?.devices ?? null, keys: mine?.keys ?? [], revoked: mine?.revoked ?? null, error: mine?.error ?? null, refresh: () => setRun(n => n + 1) };
}

/**
 * Home: the account's other PCs, then those that only logged in (they can be locked out, not connected to).
 * `selfId`: this PC's device ID, left out of the list. `revoke`: lock a PC out with the account password (§5.3); `remove`: take a PC without a device key (an older login) off the list.
 */
export function MyDevices({ mine, selfId, open, revoke, remove, goSettings }: {
  mine: Mine; selfId: string | null; open: (d: MyDevice) => void; revoke: (d: MyDevice | MyKey, password: string) => Promise<void>;
  remove: (d: MyDevice) => void; goSettings: () => void;
}) {
  const others = mine.devices?.filter(d => d.id !== selfId) ?? null;
  const [locking, setLocking] = useState<string | null>(null); // the device (ID or key) whose lock-out form is open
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
                {d.device
                  ? <button className="btn btn-quiet btn-sm" aria-expanded={locking === d.id}
                    onClick={() => setLocking(l => (l === d.id ? null : d.id))}>Remove</button>
                  : !d.online && <ConfirmButton label="Remove" confirm="Click again to remove" onConfirm={() => remove(d)} />}
                <button className="btn btn-sm" disabled={!d.online} title={d.online ? undefined : 'Turn on sharing on that PC first'}
                  onClick={() => open(d)}>Connect</button>
                {locking === d.id && <LockOut name={d.name || fmtId(d.id)} revoke={pw => revoke(d, pw)} done={() => setLocking(null)} />}
              </li>
            ))}
          </ul>
        )}
      {mine.keys.length > 0 && (
        <>
          <p className="hint">These also logged in to your account, and may still be able to connect to your PCs. Remove any you
            lost or don't recognize.</p>
          <ul className="rows">
            {mine.keys.map(k => {
              const name = k.name || 'Unnamed PC';
              return (
                <li key={k.device} className="row">
                  <span className="state-dot" aria-hidden="true" />
                  <span className="row-main">
                    <strong>{name}</strong>
                    <span className="muted">Logged in {fmtWhen(k.since)}{k.signedIn ? ', not sharing' : ', logged out since'}</span>
                  </span>
                  <button className="btn btn-quiet btn-sm" aria-expanded={locking === k.device}
                    onClick={() => setLocking(l => (l === k.device ? null : k.device))}>Remove</button>
                  {locking === k.device && <LockOut name={name} revoke={pw => revoke(k, pw)} done={() => setLocking(null)} />}
                </li>
              );
            })}
          </ul>
        </>
      )}
    </section>
  );
}

/** Lock a PC out: the account password signs its device key onto the revoked list. */
function LockOut({ name, revoke, done }: { name: string; revoke: (password: string) => Promise<void>; done: () => void }) {
  const [pw, setPw] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const submit = async (e: FormEvent) => {
    e.preventDefault();
    setBusy(true);
    setError('');
    try {
      await revoke(pw);
      done();
    } catch (err) {
      setError(errText(err));
      setBusy(false);
    }
  };
  return (
    <form className="lock-out" onSubmit={submit}>
      <p className="hint">Lost, sold or stolen? Type your account password to lock <strong>{name}</strong> out: it's logged out, and
        your other PCs refuse it from now on. To use it again later, log in on it again.</p>
      <SecretInput value={pw} onChange={setPw} placeholder="Account password" />
      <div className="account-actions">
        <button className="btn btn-danger btn-sm" disabled={busy || !pw}>{busy ? 'Locking out…' : 'Lock out'}</button>
        <button type="button" className="btn btn-quiet btn-sm" onClick={done}>Cancel</button>
      </div>
      {error && <p className="error" role="alert">{error}</p>}
    </form>
  );
}

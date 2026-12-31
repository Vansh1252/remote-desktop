import { useEffect, useRef, useState, type FormEvent } from 'react';
import { discover, errText, inApp, type Peer } from '../../lib/api';
import { classify, fmtId, parseLink } from './rtc';
import { fmtWhen, peerAddress, type Device, type Recent, type Target } from '../../lib/utils';
import { Icon, SecretInput } from '../../components/ui';

export function ConnectForm({ connect, initial, idPrefix }: {
  connect: (t: Target) => string | null; initial?: Target | null; idPrefix: string;
}) {
  const [address, setAddress] = useState(fmtId(initial?.address ?? ''));
  const [code, setCode] = useState(initial?.code ?? '');
  const [error, setError] = useState('');
  const codeRef = useRef<HTMLInputElement>(null);
  useEffect(() => { if (initial?.address && !initial.code) codeRef.current?.focus(); }, [initial]);

  const submit = (e: FormEvent) => {
    e.preventDefault();
    const name = initial && classify(address).address === initial.address ? initial.name : undefined;
    setError(connect({ address, code, name }) ?? '');
  };
  return (
    <form className="connect-form" onSubmit={submit}>
      <div className="field">
        <label htmlFor={`${idPrefix}-addr`}>{inApp ? 'ID or address' : 'ID'}</label>
        <input id={`${idPrefix}-addr`} value={address} spellCheck={false} autoComplete="off" placeholder={inApp ? '123 456 789, 192.168.1.20 or a link' : '123 456 789'} inputMode={inApp ? undefined : 'numeric'}
          onChange={e => {
            const link = parseLink(e.target.value);
            if (link) { setAddress(link.address); setCode(link.code); } else setAddress(e.target.value);
            setError('');
          }} />
      </div>
      <div className="field">
        <label htmlFor={`${idPrefix}-code`}>Session code or password</label>
        <SecretInput id={`${idPrefix}-code`} ref={codeRef} value={code} onChange={v => { setCode(v); setError(''); }} />
      </div>
      <button className="btn btn-primary" type="submit">Connect</button>
      {error && <p className="error form-error" role="alert">{error}</p>}
    </form>
  );
}

export default function ConnectPage({ connect, prefill, recent, setRecent, book, openDevice, addDevice }: {
  connect: (t: Target) => string | null;
  prefill: { t: Target; n: number } | null;
  recent: Recent[];
  setRecent: (f: (r: Recent[]) => Recent[]) => void;
  book: Device[];
  openDevice: (address: string, name?: string) => void;
  addDevice: (d: { name: string; address: string }) => void;
}) {
  const [peers, setPeers] = useState<Peer[] | null>(null);
  const [scanning, setScanning] = useState(true);
  const [scanErr, setScanErr] = useState('');
  const [scanRun, setScanRun] = useState(0); // bumped by Refresh
  useEffect(() => {
    if (!inApp) return; // a browser can't look around the network
    let stale = false; // left the page (or rescanned): drop this result
    discover().then(p => { if (!stale) setPeers(p); }, e => { if (!stale) setScanErr(errText(e)); })
      .finally(() => { if (!stale) setScanning(false); });
    return () => { stale = true; };
  }, [scanRun]);
  const scan = () => { setScanning(true); setScanErr(''); setScanRun(n => n + 1); };
  const saved = (address: string) => book.some(d => d.address === address);

  return (
    <div className="page">
      <header className="page-head">
        <h1>Connect</h1>
        <p className="muted">{inApp ? 'Enter the ID or address and the session code shown on the other PC, or paste its link.' : 'Enter the ID and the session code shown on the other PC.'}</p>
      </header>

      <section className="card">
        <ConnectForm key={prefill?.n ?? 0} initial={prefill?.t} connect={connect} idPrefix="cp" />
      </section>

      {inApp && <section className="card" aria-labelledby="lan-title">
        <div className="card-head">
          <h2 id="lan-title">On your network</h2>
          <span className="grow" />
          <button className="btn btn-quiet btn-sm" onClick={scan} disabled={scanning}>
            <span className={scanning ? 'spin' : undefined}><Icon name="refresh" size={15} /></span>
            {scanning ? 'Scanning' : 'Refresh'}
          </button>
        </div>
        <div aria-live="polite">
          {scanErr ? <p className="error">Couldn't scan the network: {scanErr}</p>
            : peers === null || (scanning && peers.length === 0) ? <p className="muted empty">Looking for PCs that are sharing…</p>
            : peers.length === 0 ? <p className="muted empty">No PCs found. The other PC needs sharing turned on and must be on this network.</p>
            : (
              <ul className="rows">
                {peers.map(p => {
                  const a = peerAddress(p);
                  return (
                    <li key={a} className="row">
                      <span className="row-icon"><Icon name="monitor" /></span>
                      <span className="row-main"><strong>{p.name}</strong><span className="muted addr">{a}</span></span>
                      {!saved(a) && (
                        <button className="btn btn-quiet btn-sm" onClick={() => addDevice({ name: p.name, address: a })}>
                          <Icon name="star" size={15} />Save
                        </button>
                      )}
                      <button className="btn btn-sm" onClick={() => openDevice(a, p.name)}>Connect</button>
                    </li>
                  );
                })}
              </ul>
            )}
        </div>
      </section>}

      {recent.length > 0 && (
        <section className="card" aria-labelledby="recent-title">
          <div className="card-head"><h2 id="recent-title">Recent connections</h2></div>
          <ul className="rows">
            {recent.map(r => (
              <li key={r.address} className="row">
                <span className="row-icon"><Icon name="clock" /></span>
                <span className="row-main">
                  <strong>{r.name || fmtId(r.address)}</strong>
                  <span className="muted">{r.name ? `${fmtId(r.address)}, ` : ''}last used {fmtWhen(r.lastUsed)}</span>
                </span>
                {!saved(r.address) && (
                  <button className="btn btn-quiet btn-sm" onClick={() => addDevice({ name: r.name || fmtId(r.address), address: r.address })}>
                    <Icon name="star" size={15} />Save
                  </button>
                )}
                <button className="btn btn-quiet btn-icon" aria-label={`Remove ${fmtId(r.address)} from recent`} title="Remove"
                  onClick={() => setRecent(rs => rs.filter(x => x.address !== r.address))}><Icon name="x" size={15} /></button>
                <button className="btn btn-sm" onClick={() => openDevice(r.address, r.name)}>Connect</button>
              </li>
            ))}
          </ul>
        </section>
      )}
    </div>
  );
}

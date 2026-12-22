import { useCallback, useEffect, useRef, useState } from 'react';
import { errText, FILE_CHUNK } from '../../lib/api';
import { fmtSize } from '../../lib/utils';
import { Icon } from '../../components/ui';
import type { HostMsg, Session } from './rtc';

type Status = 'queued' | 'sending' | 'saving' | 'done' | 'failed' | 'cancelled';
export type Item = { id: number; file: File; sent: number; speed: number; status: Status; error?: string };
type FileDone = Extract<HostMsg, { t: 'file_done' }>;

// Disk reads are 1 MB (few, big awaits); the wire gets FILE_CHUNK slices of them.
const READ = 1 << 20, HIGH_WATER = 1 << 20, PROGRESS_MS = 200;
const CANCEL = 'cancel'; // abort reason for the user's Cancel; any other reason means the connection went away

// One file at a time: file_start -> binary chunks (backpressured) -> file_end -> wait for file_done.
// `session` is null whenever there's no usable connection (not connected, v1 host); `allowed` is the
// host's perms.files. Kept separate so a transfer stopped by the host says why, not "Connection lost".
export function useFiles(session: Session | null, allowed: boolean) {
  const [items, setItems] = useState<Item[]>([]);
  const nextId = useRef(1), running = useRef<{ id: number; ac: AbortController } | null>(null);
  const update = useCallback((id: number, patch: Partial<Item>) => setItems(xs => xs.map(x => (x.id === id ? { ...x, ...patch } : x))), []);

  const next = items.some(x => x.status === 'sending' || x.status === 'saving') ? undefined : items.find(x => x.status === 'queued');
  useEffect(() => {
    if (!session || !allowed || !next || running.current) return;
    const ac = new AbortController();
    running.current = { id: next.id, ac };
    run(session, next, update, ac.signal)
      .catch(err => ac.signal.reason === CANCEL ? { status: 'cancelled' as const } : { status: 'failed' as const, error: errText(err) })
      .then(patch => { running.current = null; update(next.id, patch); });
  }, [session, allowed, next, update]);
  // The session went away (or changed): the transfer on it can't finish.
  useEffect(() => {
    if (!session) return;
    return () => running.current?.ac.abort(new Error('Connection lost'));
  }, [session]);
  useEffect(() => {
    if (!allowed) running.current?.ac.abort(new Error('File transfer was turned off on the other PC'));
  }, [allowed]);

  return {
    items,
    add: (files: File[]) => setItems(xs => [...xs, ...files.map(file => ({ id: nextId.current++, file, sent: 0, speed: 0, status: 'queued' as const }))]),
    cancel: (id: number) => {
      if (running.current?.id === id) running.current.ac.abort(CANCEL);
      else setItems(xs => xs.map(x => (x.id === id && x.status === 'queued' ? { ...x, status: 'cancelled' } : x)));
    },
    // Re-queue under a new id: the host already discarded the old one.
    retry: (id: number) => setItems(xs => xs.map(x => (x.id === id ? { ...x, id: nextId.current++, sent: 0, speed: 0, status: 'queued', error: undefined } : x))),
    clear: () => setItems(xs => xs.filter(x => x.status === 'queued' || x.status === 'sending' || x.status === 'saving')),
  };
}

async function run(s: Session, item: Item, update: (id: number, p: Partial<Item>) => void, signal: AbortSignal): Promise<Partial<Item>> {
  const { id, file } = item;
  let answered = false, off = () => {};
  // The host can answer early (refused, too big), so listen from the start.
  const done = new Promise<FileDone>((res, rej) => {
    off = s.onMessage(m => { if (m.t === 'file_done' && m.id === id) { answered = true; res(m); } });
    signal.addEventListener('abort', () => rej(signal.reason), { once: true });
  });
  done.catch(() => {}); // awaited below; this only stops an "unhandled rejection" while still sending
  try {
    update(id, { status: 'sending' });
    if (!s.send({ t: 'file_start', id, name: file.name, size: file.size })) throw new Error('Connection lost');
    const t0 = performance.now(), rate = (n: number) => n / Math.max(0.001, (performance.now() - t0) / 1000);
    let lastUi = 0;
    for (let pos = 0; pos < file.size && !answered;) {
      const buf = new Uint8Array(await file.slice(pos, pos + READ).arrayBuffer());
      for (let o = 0; o < buf.length && !answered; o += FILE_CHUNK) {
        signal.throwIfAborted();
        await s.drain(HIGH_WATER);
        if (!s.sendBinary(buf.subarray(o, o + FILE_CHUNK))) throw new Error('Connection lost');
        const now = performance.now(), sent = pos + Math.min(o + FILE_CHUNK, buf.length);
        if (now - lastUi > PROGRESS_MS) { lastUi = now; update(id, { sent, speed: rate(sent) }); }
      }
      pos += buf.length;
    }
    signal.throwIfAborted();
    if (!answered) {
      s.send({ t: 'file_end', id });
      update(id, { status: 'saving', sent: file.size, speed: rate(file.size) });
    }
    const r = await done;
    return r.ok ? { status: 'done' } : { status: 'failed', error: r.error || 'The other PC refused the file' };
  } catch (err) {
    if (signal.reason === CANCEL) s.send({ t: 'file_cancel', id });
    throw err;
  } finally { off(); }
}

const LABEL: Record<Status, string> = {
  queued: 'Waiting', sending: 'Sending', saving: 'Saving on the other PC', done: 'Sent', failed: 'Failed', cancelled: 'Cancelled',
};

export function FilesPanel(p: {
  label: string; items: Item[]; disabled: string | null;
  add: (f: File[]) => void; cancel: (id: number) => void; retry: (id: number) => void; clear: () => void; onClose: () => void;
}) {
  const input = useRef<HTMLInputElement>(null);
  const finished = p.items.some(x => x.status === 'done' || x.status === 'failed' || x.status === 'cancelled');
  return (
    <aside className="rv-panel rv-local" aria-label="Files">
      <header className="rv-panel-head">
        <h2>Send files to {p.label}</h2>
        <button type="button" className="rv-icon-btn" onClick={p.onClose} aria-label="Close files"><Icon name="x" /></button>
      </header>
      <div className="rv-files-actions">
        <button type="button" className="rv-btn rv-btn-primary" disabled={!!p.disabled} onClick={() => input.current?.click()}>
          <Icon name="upload" size={16} /> Choose files
        </button>
        {finished && <button type="button" className="rv-btn rv-btn-quiet" onClick={p.clear}>Clear finished</button>}
        <input ref={input} type="file" multiple hidden onChange={e => { p.add(Array.from(e.target.files ?? [])); e.target.value = ''; }} />
      </div>
      <p className="rv-note">{p.disabled ?? `Or drop files onto the screen. They're saved to Downloads\\RemoteDesk on ${p.label}.`}</p>
      <ul className="rv-files">
        {p.items.map(x => {
          const pct = x.file.size ? Math.round((x.sent / x.file.size) * 100) : 100;
          const active = x.status === 'sending' || x.status === 'saving';
          return (
            <li key={x.id} className={`rv-file is-${x.status}`}>
              <div className="rv-file-row">
                <span className="rv-file-name" title={x.file.name}>{x.file.name}</span>
                {/* Not while saving: the host has the whole file by then and ignores file_cancel. */}
                {(x.status === 'queued' || x.status === 'sending') && (
                  <button type="button" className="rv-icon-btn" onClick={() => p.cancel(x.id)} aria-label={`Cancel ${x.file.name}`}><Icon name="x" size={16} /></button>
                )}
                {(x.status === 'failed' || x.status === 'cancelled') && !p.disabled && (
                  <button type="button" className="rv-btn rv-btn-quiet rv-btn-sm" onClick={() => p.retry(x.id)}>Retry</button>
                )}
              </div>
              {active && <progress max={100} value={pct} aria-label={`${x.file.name} progress`} />}
              <span className="rv-file-meta">
                {LABEL[x.status]}
                {x.status === 'sending' ? `, ${pct}% of ${fmtSize(x.file.size)}, ${fmtSize(Math.round(x.speed))}/s` : `, ${fmtSize(x.file.size)}`}
                {x.error && <span className="rv-file-err">. {x.error}</span>}
              </span>
            </li>
          );
        })}
      </ul>
    </aside>
  );
}

import { useEffect, useRef, useState } from 'react';
import type { HostMsg, Session } from '../rtc';
import { fmtBytes, Icon } from './ui';

type Status = 'queued' | 'sending' | 'saving' | 'done' | 'failed' | 'cancelled';
export type Item = { id: number; file: File; sent: number; speed: number; status: Status; error?: string };

const CHUNK = 16 * 1024, HIGH_WATER = 1 << 20;
const sleep = (ms: number) => new Promise(r => setTimeout(r, ms));

// One file at a time: file_start -> ≤16 KB binary chunks (backpressured) -> file_end -> wait for file_done.
// `session` is null whenever sending isn't possible (not connected, host perms.files off, v1 host).
export function useFiles(session: Session | null) {
  const [items, setItems] = useState<Item[]>([]);
  const nextId = useRef(1), busy = useRef(false), cancelled = useRef(new Set<number>());
  const update = (id: number, patch: Partial<Item>) => setItems(xs => xs.map(x => (x.id === id ? { ...x, ...patch } : x)));

  useEffect(() => {
    if (busy.current || !session) return;
    const item = items.find(x => x.status === 'queued');
    if (!item) return;
    busy.current = true;
    const finish = (patch: Partial<Item>) => { busy.current = false; update(item.id, patch); };
    run(session, item, update, () => cancelled.current.has(item.id))
      .then(finish, err => finish({ status: 'failed', error: err instanceof Error ? err.message : String(err) }));
  }, [items, session]);

  return {
    items,
    add: (files: File[]) => setItems(xs => [...xs, ...files.map(file => ({ id: nextId.current++, file, sent: 0, speed: 0, status: 'queued' as const }))]),
    cancel: (id: number) => {
      cancelled.current.add(id);
      setItems(xs => xs.map(x => (x.id === id && x.status === 'queued' ? { ...x, status: 'cancelled' } : x)));
    },
    // Re-queue under a new id: the host already discarded the old one.
    retry: (id: number) => setItems(xs => xs.map(x => (x.id === id ? { ...x, id: nextId.current++, sent: 0, speed: 0, status: 'queued', error: undefined } : x))),
    clear: () => setItems(xs => xs.filter(x => x.status === 'queued' || x.status === 'sending' || x.status === 'saving')),
  };
}

async function run(s: Session, item: Item, update: (id: number, p: Partial<Item>) => void, isCancelled: () => boolean): Promise<Partial<Item>> {
  const { id, file } = item;
  const done: { r: Extract<HostMsg, { t: 'file_done' }> | null } = { r: null };
  const off = s.onMessage(m => { if (m.t === 'file_done' && m.id === id) done.r = m; });
  const cancel = (): Partial<Item> => { s.send({ t: 'file_cancel', id }); return { status: 'cancelled' }; };
  try {
    update(id, { status: 'sending' });
    if (!s.send({ t: 'file_start', id, name: file.name, size: file.size })) throw new Error('Connection lost');
    const t0 = performance.now();
    let pos = 0, lastUi = 0;
    while (pos < file.size && !done.r) {
      if (isCancelled()) return cancel();
      const buf = await file.slice(pos, pos + CHUNK).arrayBuffer();
      await s.drain(HIGH_WATER);
      if (!s.sendBinary(buf)) throw new Error('Connection lost');
      pos += buf.byteLength;
      const now = performance.now();
      if (now - lastUi > 200) { lastUi = now; update(id, { sent: pos, speed: pos / Math.max(0.001, (now - t0) / 1000) }); }
    }
    if (!done.r) {
      s.send({ t: 'file_end', id });
      update(id, { status: 'saving', sent: file.size, speed: file.size / Math.max(0.001, (performance.now() - t0) / 1000) });
    }
    while (!done.r) {
      if (isCancelled()) return cancel();
      if (!s.isOpen()) throw new Error('Connection lost');
      await sleep(200);
    }
    const r = done.r;
    return r.ok ? { status: 'done' } : { status: 'failed', error: r.error || 'The other PC refused the file' };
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
                {(active || x.status === 'queued') && (
                  <button type="button" className="rv-icon-btn" onClick={() => p.cancel(x.id)} aria-label={`Cancel ${x.file.name}`}><Icon name="x" size={16} /></button>
                )}
                {(x.status === 'failed' || x.status === 'cancelled') && !p.disabled && (
                  <button type="button" className="rv-btn rv-btn-quiet rv-btn-sm" onClick={() => p.retry(x.id)}>Retry</button>
                )}
              </div>
              {active && <progress max={100} value={pct} aria-label={`${x.file.name} progress`} />}
              <span className="rv-file-meta">
                {LABEL[x.status]}
                {x.status === 'sending' ? `, ${pct}% of ${fmtBytes(x.file.size)}, ${fmtBytes(Math.round(x.speed))}/s` : `, ${fmtBytes(x.file.size)}`}
                {x.error && <span className="rv-file-err">. {x.error}</span>}
              </span>
            </li>
          );
        })}
      </ul>
    </aside>
  );
}

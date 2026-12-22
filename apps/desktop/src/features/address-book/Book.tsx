import { useState, type FormEvent } from 'react';
import { baseUrl, classify, fmtId } from '../remote-session/rtc';
import { seal } from '../../lib/api';
import { uid, type Device } from '../../lib/utils';
import { ConfirmButton, Icon, SecretInput } from '../../components/ui';

export default function Book({ book, setBook, openDevice }: {
  book: Device[]; setBook: (f: (b: Device[]) => Device[]) => void; openDevice: (address: string, name?: string) => void;
}) {
  const [q, setQ] = useState('');
  const [editing, setEditing] = useState<Device | null>(null);
  const needle = q.trim().toLowerCase();
  const list = book
    .filter(d => !needle || [d.name, d.address, fmtId(d.address), d.notes ?? ''].some(s => s.toLowerCase().includes(needle)))
    .sort((a, b) => Number(b.favorite) - Number(a.favorite) || a.name.localeCompare(b.name));
  const upsert = (d: Device) => setBook(b => (b.some(x => x.id === d.id) ? b.map(x => (x.id === d.id ? d : x)) : [...b, d]));

  return (
    <div className="page">
      <header className="page-head">
        <h1>Address book</h1>
        <p className="muted">PCs you connect to often. Save a password to connect in one click.</p>
        <div className="page-actions">
          <div className="search">
            <Icon name="search" size={16} />
            <input type="search" aria-label="Search address book" placeholder="Search" value={q} onChange={e => setQ(e.target.value)} />
          </div>
          <button className="btn btn-primary" onClick={() => setEditing({ id: uid(), name: '', address: '', favorite: false })}>
            <Icon name="plus" size={16} />Add device
          </button>
        </div>
      </header>

      {editing && (
        <Editor key={editing.id} device={editing} isNew={!book.some(d => d.id === editing.id)}
          onSave={d => { upsert(d); setEditing(null); }}
          onDelete={() => { setBook(b => b.filter(d => d.id !== editing.id)); setEditing(null); }}
          onCancel={() => setEditing(null)} />
      )}

      <section className="card">
        {book.length === 0 ? (
          <p className="muted empty">No saved devices yet. Add one here, or save one from Connect.</p>
        ) : list.length === 0 ? (
          <p className="muted empty">Nothing matches “{q}”.</p>
        ) : (
          <ul className="rows">
            {list.map(d => (
              <li key={d.id} className="row">
                <button className={`star${d.favorite ? ' is-on' : ''}`} aria-pressed={d.favorite}
                  aria-label={`Favorite ${d.name}`} title={d.favorite ? 'Remove from favorites' : 'Add to favorites'}
                  onClick={() => upsert({ ...d, favorite: !d.favorite })}><Icon name="star" size={16} /></button>
                <span className="row-main">
                  <strong>{d.name}</strong>
                  <span className="muted"><span className="addr">{fmtId(d.address)}</span>{d.secret ? ', password saved' : ''}</span>
                  {d.notes && <span className="row-notes">{d.notes}</span>}
                </span>
                <button className="btn btn-quiet btn-icon" aria-label={`Edit ${d.name}`} title="Edit" onClick={() => setEditing(d)}>
                  <Icon name="edit" size={15} />
                </button>
                <button className="btn btn-sm" onClick={() => openDevice(d.address, d.name)}>Connect</button>
              </li>
            ))}
          </ul>
        )}
      </section>
    </div>
  );
}

function Editor({ device, isNew, onSave, onDelete, onCancel }: {
  device: Device; isNew: boolean; onSave: (d: Device) => void; onDelete: () => void; onCancel: () => void;
}) {
  const [d, setD] = useState({ ...device, address: fmtId(device.address) });
  // The saved password stays sealed: never shown, only kept, replaced or forgotten.
  const [pw, setPw] = useState('');
  const [keep, setKeep] = useState(!!device.secret);
  const [error, setError] = useState('');
  const set = (p: Partial<Device>) => { setD(x => ({ ...x, ...p })); setError(''); };
  const submit = async (e: FormEvent) => {
    e.preventDefault();
    const name = d.name.trim(), { kind, address } = classify(d.address);
    if (kind === 'lan') try { baseUrl(address); } catch { return setError(`"${address}" isn't a valid ID or address.`); }
    let secret = keep ? device.secret : undefined;
    if (pw) try { secret = await seal(pw); } catch (err) { return setError(`Couldn't save the password: ${err}`); }
    onSave({ ...d, name: name || fmtId(address), address, secret, notes: d.notes?.trim() || undefined });
  };
  return (
    <form className="card editor" onSubmit={submit} onKeyDown={e => e.key === 'Escape' && onCancel()} aria-labelledby="ed-title">
      <h2 id="ed-title">{isNew ? 'Add device' : `Edit ${device.name}`}</h2>
      <div className="editor-grid">
        <div className="field">
          <label htmlFor="ed-name">Name</label>
          <input id="ed-name" autoFocus value={d.name} placeholder="Office PC" onChange={e => set({ name: e.target.value })} />
        </div>
        <div className="field">
          <label htmlFor="ed-addr">ID or address</label>
          <input id="ed-addr" value={d.address} spellCheck={false} placeholder="123 456 789 or 192.168.1.20" onChange={e => set({ address: e.target.value })} />
        </div>
        <div className="field">
          <label htmlFor="ed-pw">Password <span className="muted">(optional)</span></label>
          <SecretInput id="ed-pw" value={pw} onChange={v => { setPw(v); setError(''); }}
            placeholder={keep ? 'Saved (type to replace)' : undefined} />
          {keep && <button type="button" className="btn btn-quiet btn-sm" onClick={() => setKeep(false)}>Forget saved password</button>}
        </div>
        <label className="check">
          <input type="checkbox" checked={d.favorite} onChange={e => set({ favorite: e.target.checked })} />Favorite
        </label>
        <div className="field span-2">
          <label htmlFor="ed-notes">Notes</label>
          <textarea id="ed-notes" rows={2} value={d.notes ?? ''} onChange={e => set({ notes: e.target.value })} />
        </div>
      </div>
      {error && <p className="error" role="alert">{error}</p>}
      <div className="editor-actions">
        {!isNew && <ConfirmButton label="Delete" confirm="Click again to delete" onConfirm={onDelete} />}
        <span className="grow" />
        <button type="button" className="btn btn-quiet" onClick={onCancel}>Cancel</button>
        <button type="submit" className="btn btn-primary">Save</button>
      </div>
    </form>
  );
}

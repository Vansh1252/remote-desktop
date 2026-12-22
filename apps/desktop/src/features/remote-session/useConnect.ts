import { useState } from 'react';
import { uid, useStored, type Device, type HistoryEntry, type Recent, type Target } from '../../lib/utils';
import { baseUrl, classify, fmtId } from './rtc';

// Older versions stored the session code in each Recent entry.
const scrubRecent = (rs: Recent[]) => rs.map(({ address, name, lastUsed }) => ({ address, name, lastUsed }));

/**
 * Outgoing sessions: `connect` checks a target, records it in Recent and History and opens the Viewer on it
 * (`target`); `exitViewer` closes it. `server`: the connection server, needed to connect by ID.
 */
export function useConnect({ server, book, setHistory }: {
  server: string; book: Device[]; setHistory: (f: (h: HistoryEntry[]) => HistoryEntry[]) => void;
}) {
  const [recent, setRecent] = useStored<Recent[]>('remotedesk.recent', [], scrubRecent);
  const [target, setTarget] = useState<(Target & { histId: string }) | null>(null);

  const connect = (t: Target): string | null => {
    const { kind, address } = classify(t.address), code = t.code.trim();
    if (kind === 'id') {
      if (!server) return 'Connecting by ID needs a connection server. Set one in Settings, under Internet.';
    } else try { baseUrl(address); } catch {
      return address ? `"${address}" isn't a valid ID or address.` : 'Enter the ID or address of the other PC.';
    }
    if (!code && !t.account) return 'Enter the session code or password shown on the other PC.';
    const label = t.name || book.find(d => d.address === address)?.name;
    setRecent(r => [{ address, name: label, lastUsed: Date.now() }, ...r.filter(x => x.address !== address)].slice(0, 8));
    const histId = uid();
    setHistory(h => [{ id: histId, dir: 'out' as const, name: label || fmtId(address), address, start: Date.now() }, ...h].slice(0, 200));
    setTarget({ address, code, account: t.account, name: label, histId });
    return null;
  };
  const exitViewer = () => {
    const id = target?.histId;
    setHistory(h => h.map(x => (x.id === id ? { ...x, end: Date.now() } : x)));
    setTarget(null);
  };

  return { recent, setRecent, target, connect, exitViewer };
}

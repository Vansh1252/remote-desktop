// Shared data types (stored lists, toasts, chat) and small generic helpers.
import { useEffect, useState } from 'react';
import type { Member } from '../features/remote-session/rtc';
// '.ts' extension: rtc.test.ts runs this file directly in node.
import { DEFAULT_PORT, type Peer } from './api.ts';

// address: a LAN address, or a device ID stored as bare digits (see classify() in features/remote-session/rtc.ts).
// account: our account login (unsealed), for one of our own PCs: connects without a code.
export type Target = { address: string; code: string; name?: string; account?: Member };
// No secret: a stale code replayed from here would only count toward the host's lockout.
export type Recent = { address: string; name?: string; lastUsed: number };
export type Device = { id: string; name: string; address: string; secret?: string; favorite: boolean; notes?: string };
export type HistoryEntry = { id: string; dir: 'in' | 'out'; name: string; address: string; start: number; end?: number };
export type Toast = {
  id: number; text: string; detail?: string; tone?: 'error' | 'live' | 'alarm'; action?: { label: string; run: () => void };
};
export type ToastFn = (t: Omit<Toast, 'id'>) => void;
export type Msg = { me: boolean; text: string; at: number };
// Chat log kept per session: the other side is untrusted and could otherwise flood memory.
const MAX_LOG = 500;
export const addMsg = (me: boolean, text: string) => (xs: Msg[]): Msg[] => [...xs.slice(1 - MAX_LOG), { me, text, at: Date.now() }];

/** localStorage-backed state. `clean` fixes up what older versions stored; the result is written back right away. */
export function useStored<T>(key: string, init: T, clean: (v: T) => T = v => v) {
  const [v, setV] = useState<T>(() => {
    try { const s = localStorage.getItem(key); return s ? clean(JSON.parse(s)) : init; } catch { return init; }
  });
  useEffect(() => { localStorage.setItem(key, JSON.stringify(v)); }, [key, v]);
  return [v, setV] as const;
}

/** Current time, re-rendering every second while `on`. */
export function useNow(on = true) {
  const [n, setN] = useState(Date.now);
  useEffect(() => {
    if (!on) return;
    const t = setInterval(() => setN(Date.now()), 1000);
    return () => clearInterval(t);
  }, [on]);
  return n;
}

/** Whole seconds until `expiresMs`, rounded up so it reads 0 only once it has actually expired. */
export const secondsLeft = (expiresMs: number, now: number) => Math.max(0, Math.ceil((expiresMs - now) / 1000));

const pad = (n: number) => String(n).padStart(2, '0');
export const fmtDuration = (ms: number) => {
  const s = Math.max(0, Math.floor(ms / 1000)), h = Math.floor(s / 3600), m = Math.floor((s % 3600) / 60);
  return h ? `${h}:${pad(m)}:${pad(s % 60)}` : `${m}:${pad(s % 60)}`;
};
export const fmtWhen = (t: number) => new Date(t).toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' });
export const fmtSize = (b: number) =>
  b < 1024 ? `${b} B` : b < 1048576 ? `${(b / 1024).toFixed(1)} KB` : b < 1073741824 ? `${(b / 1048576).toFixed(1)} MB` : `${(b / 1073741824).toFixed(2)} GB`;
export const groupCode = (c: string) => c.match(/.{1,4}/g)?.join(' ') ?? c;
/** "addr" or "addr:port" in the form baseUrl() accepts (brackets for IPv6 with a port). */
export const withPort = (addr: string, port: number) =>
  port === DEFAULT_PORT ? addr : `${addr.includes(':') ? `[${addr}]` : addr}:${port}`;
export const peerAddress = (p: Peer) => withPort(p.address, p.port);
export const uid = () => crypto.randomUUID();

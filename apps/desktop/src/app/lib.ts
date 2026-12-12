import { useEffect, useState } from 'react';
import { DEFAULT_PORT, type HostOptions, type Peer, type Quality } from '../api';

export type Page = 'home' | 'connect' | 'book' | 'history' | 'settings';
export type Theme = 'dark' | 'light' | 'system';
// ponytail: unattended password + saved device passwords live in localStorage (plain text, per-user profile).
// Move to the OS keychain via a Tauri command if this ever leaves trusted single-user PCs.
// server: connection server base URL, already normalized by serverUrl(); '' = internet off.
export type Settings = {
  deviceName: string; password: string; requireApproval: boolean; autoStart: boolean; quality: Quality; theme: Theme; server: string;
};
export const DEFAULT_SETTINGS: Settings = {
  deviceName: '', password: '', requireApproval: true, autoStart: false, quality: 'balanced', theme: 'dark', server: '',
};
// address: a LAN address, or a device ID stored as bare digits (see classify() in rtc.ts).
export type Target = { address: string; code: string; name?: string };
export type Recent = Target & { lastUsed: number };
export type Device = { id: string; name: string; address: string; secret?: string; favorite: boolean; notes?: string };
export type Session = { id: string; dir: 'in' | 'out'; name: string; address: string; start: number; end?: number };
export type Toast = { id: number; text: string; tone?: 'error' | 'live' | 'alarm'; action?: { label: string; run: () => void } };
export type ToastFn = (t: Omit<Toast, 'id'>) => void;

export function useStored<T>(key: string, init: T) {
  const [v, setV] = useState<T>(() => {
    try { const s = localStorage.getItem(key); return s ? JSON.parse(s) : init; } catch { return init; }
  });
  useEffect(() => localStorage.setItem(key, JSON.stringify(v)), [key, v]);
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

export const hostOpts = (s: Settings, fallbackName?: string): HostOptions => ({
  device_name: s.deviceName || fallbackName || 'RemoteDesk PC',
  password: s.password || null,
  require_approval: s.requireApproval,
  server: s.server || null,
});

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

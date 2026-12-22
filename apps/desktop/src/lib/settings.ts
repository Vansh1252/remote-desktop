// The stored app settings, their defaults, and how they map to the engine's host options.
import type { HostOptions, Quality } from './api';

export type Theme = 'dark' | 'light' | 'system';
// password and Device.secret are stored sealed (lib/api.ts seal: DPAPI), never in plain text.
// server: connection server base URL, already normalized by serverUrl(); '' = internet off.
// quality: 'auto' = Balanced on the LAN, Fastest over the internet (by ID).
// account: signed in on `account.server` (§5.3); token and key sealed. Only used while that is still `server`.
export type Settings = {
  deviceName: string; password: string; requireApproval: boolean; autoStart: boolean; quality: Quality | 'auto'; theme: Theme; server: string;
  account: Account | null;
};
export type Account = { email: string; server: string; token: string; key: string };
export const DEFAULT_SETTINGS: Settings = {
  deviceName: '', password: '', requireApproval: true, autoStart: false, quality: 'auto', theme: 'dark', server: '', account: null,
};

export const hostOpts = (s: Settings, fallbackName?: string): HostOptions => ({
  device_name: s.deviceName || fallbackName || 'RemoteDesk PC',
  password: s.password || null,
  require_approval: s.requireApproval,
  server: s.server || null,
  account: s.account && s.account.server === s.server ? { token: s.account.token, key: s.account.key } : null,
});

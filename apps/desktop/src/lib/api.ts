// Typed wrappers for the Tauri commands/events. Contract: docs/PROTOCOL.md §4. Don't change without updating both sides.
import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import { download, webDeviceName, webStatus } from './web.ts';

/** The desktop app; false = a plain browser (web.ts), which can only view and control other PCs. */
export const inApp = '__TAURI_INTERNALS__' in globalThis;

export type Perms = { control: boolean; clipboard: boolean; files: boolean };
// server: connection server base URL (§5); null = internet off.
// account: the login (§5.3), token and device_seed sealed like password; null = signed out.
export type HostOptions = {
  device_name: string; password: string | null; require_approval: boolean; server: string | null; account: { token: string; account_pub: string; device_seed: string; cert: string; revoked: string[] } | null;
};
export type Via = 'lan' | 'internet';
export type Online = { state: 'off' | 'connecting' | 'online' | 'error'; id: string | null; error: string | null };
// expires_ms: unix ms when the host declines the request by itself.
// id: answers exactly this request (a click can't land on a newer one that replaced it).
export type Pending = { id: number; name: string; ip: string; via: Via; expires_ms: number };
export type HostSession = { name: string; ip: string; via: Via; since_ms: number; perms: Perms };
export type HostStatus = {
  hosting: boolean;
  token: string;
  addresses: string[];
  port: number;
  device_name: string;
  online: Online;
  pending: Pending | null;
  session: HostSession | null;
};
export type Peer = { name: string; address: string; port: number };
export type HostEvent =
  | ({ kind: 'request' } & Pending)
  | { kind: 'request_closed' }
  | { kind: 'stopped' }
  | { kind: 'connected'; name: string; ip: string; via: Via }
  | { kind: 'disconnected' }
  | { kind: 'chat'; text: string }
  | { kind: 'file'; name: string; path: string; size: number }
  | ({ kind: 'online' } & Online)
  | { kind: 'wrong_secrets'; count: number; passwords_paused: boolean };
// text: null when the clipboard's change counter still equals `since`, or it holds no text.
export type Clip = { seq: number; text: string | null };

export const startHosting = (opts: HostOptions) => invoke<HostStatus>('start_hosting', { opts });
export const updateHostOptions = async (opts: HostOptions) => { if (inApp) await invoke<void>('update_host_options', { opts }); };
export const stopHosting = () => invoke<void>('stop_hosting');
export const hostStatus = async () => (inApp ? invoke<HostStatus>('host_status') : webStatus());
export const disconnectViewer = () => invoke<void>('disconnect_viewer');
export const respondRequest = (id: number, accept: boolean) => invoke<void>('respond_request', { id, accept });
export const setPermissions = (perms: Perms) => invoke<void>('set_permissions', { perms });
export const sendChat = (text: string) => invoke<void>('send_chat', { text });
export const discover = () => invoke<Peer[]>('discover');
export const deviceName = async () => (inApp ? invoke<string>('device_name') : webDeviceName());
// Saved passwords at rest: sealed by the engine (host/src/vault.rs), readable only by this account on this PC. unseal passes
// plain text through.
// shortcut: a browser has nothing like it, so there they stay as they are in its storage, protected by the device's lock and
// disk encryption only; ask for the password on each visit if browsers on shared computers become a use.
export const seal = async (text: string) => (inApp ? invoke<string>('seal', { text }) : text);
export const unseal = async (text: string) => (inApp ? invoke<string>('unseal', { text }) : text);
export const isSealed = (s: string) => /^(dpapi|sealed):/.test(s);
export const clipboardRead = (since: number | null) => invoke<Clip>('clipboard_read', { since });
export const clipboardWrite = async (text: string) => (inApp ? invoke<void>('clipboard_write', { text }) : navigator.clipboard.writeText(text));
// Raw bytes as the invoke body: no base64, no JSON.
export const saveScreenshot = async (png: Uint8Array) => (inApp ? invoke<string>('save_screenshot', png) : download(png));
export const openFolder = (which: 'received' | 'screenshots') => invoke<void>('open_folder', { which });
export const onHostEvent = async (f: (e: HostEvent) => void): Promise<UnlistenFn> =>
  (inApp ? listen<HostEvent>('host-event', e => f(e.payload)) : () => {});

// The code goes after the #: browsers never send that part, so the plain-HTTP page load doesn't carry it.
export const shareLink = (s: HostStatus, addr: string) =>
  `http://${addr.includes(':') ? `[${addr}]` : addr}:${s.port}/#token=${s.token}`;
export const errText = (e: unknown) => (e instanceof Error ? e.message : String(e));

// ---- Limits and presets from docs/PROTOCOL.md. host/ has the same numbers: change both together. ----
export const DEFAULT_PORT = 8080; // §1 (the host takes the first free port in 8080–8089)
export const APPROVAL_S = 30; // §1: a request nobody answers is declined after this
export const MAX_MSG = 262144; // §3: serialized UTF-8 bytes per data-channel message
export const MAX_CHAT = 4096; // §3: chat text, UTF-8 bytes
export const FILE_CHUNK = 16384; // §3: binary file chunk

export type Quality = 'quality' | 'balanced' | 'speed';
// §3, best first: the auto-downgrade steps down this list.
export const QUALITIES: { q: Quality; label: string; hint: string }[] = [
  { q: 'quality', label: 'Best quality', hint: '12 Mbps, 60 fps. Sharpest text.' },
  { q: 'balanced', label: 'Balanced', hint: '6 Mbps, 60 fps' },
  { q: 'speed', label: 'Fastest', hint: '2.5 Mbps, 30 fps. For slow networks.' },
];

export const utf8Len = (s: string) => new TextEncoder().encode(s).length;
// §3: check the serialized message, not the raw text: JSON escaping can grow text up to 6x.
export const fitsMsg = (m: object) => utf8Len(JSON.stringify(m)) <= MAX_MSG;

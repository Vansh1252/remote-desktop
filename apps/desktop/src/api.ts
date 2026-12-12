// Typed wrappers for the Tauri commands/events. Contract: docs/PROTOCOL.md §4. Don't change without updating both sides.
import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';

export type Perms = { control: boolean; clipboard: boolean; files: boolean };
// server: connection server base URL (§5); null = internet off.
export type HostOptions = { device_name: string; password: string | null; require_approval: boolean; server: string | null };
export type Via = 'lan' | 'internet';
export type Online = { state: 'off' | 'connecting' | 'online' | 'error'; id: string | null; error: string | null };
export type HostStatus = {
  hosting: boolean;
  token: string;
  addresses: string[];
  port: number;
  device_name: string;
  online: Online;
  pending: { name: string; ip: string; via: Via } | null;
  session: { name: string; ip: string; via: Via; since_ms: number; perms: Perms } | null;
};
export type Peer = { name: string; address: string; port: number };
export type HostEvent =
  | { kind: 'request'; name: string; ip: string; via: Via }
  | { kind: 'connected'; name: string; ip: string; via: Via }
  | { kind: 'disconnected' }
  | { kind: 'chat'; text: string }
  | { kind: 'file'; name: string; path: string; size: number }
  | ({ kind: 'online' } & Online);

export const startHosting = (opts: HostOptions) => invoke<HostStatus>('start_hosting', { opts });
export const updateHostOptions = (opts: HostOptions) => invoke<void>('update_host_options', { opts });
export const stopHosting = () => invoke<void>('stop_hosting');
export const hostStatus = () => invoke<HostStatus>('host_status');
export const disconnectViewer = () => invoke<void>('disconnect_viewer');
export const respondRequest = (accept: boolean) => invoke<void>('respond_request', { accept });
export const setPermissions = (perms: Perms) => invoke<void>('set_permissions', { perms });
export const sendChat = (text: string) => invoke<void>('send_chat', { text });
export const discover = () => invoke<Peer[]>('discover');
export const deviceName = () => invoke<string>('device_name');
export const clipboardRead = () => invoke<string>('clipboard_read');
export const clipboardWrite = (text: string) => invoke<void>('clipboard_write', { text });
export const saveScreenshot = (pngBase64: string) => invoke<string>('save_screenshot', { pngBase64 });
export const openFolder = (which: 'received' | 'screenshots') => invoke<void>('open_folder', { which });
export const onHostEvent = (f: (e: HostEvent) => void): Promise<UnlistenFn> => listen<HostEvent>('host-event', e => f(e.payload));

export const DEFAULT_PORT = 8080;
export const shareLink = (s: HostStatus, addr: string) =>
  `http://${addr.includes(':') ? `[${addr}]` : addr}:${s.port}/?token=${s.token}`;
export const errText = (e: unknown) => (e instanceof Error ? e.message : String(e));

export type Quality = 'quality' | 'balanced' | 'speed';

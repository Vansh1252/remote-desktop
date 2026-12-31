// RemoteDesk in a plain browser (phones, tablets, Linux, Mac), served by the connection server (docs/DEPLOY.md): it can
// view and control PCs, not share this device. What the desktop app asks its Rust side for, api.ts gets from here.
import type { HostStatus } from './api';

/** A name for this device, for the other PC's approval prompt and the account's device list. */
export function webDeviceName(ua = navigator.userAgent, touchPoints = navigator.maxTouchPoints): string {
  if (/iPhone/.test(ua)) return 'iPhone';
  if (/iPad/.test(ua) || (/Macintosh/.test(ua) && touchPoints > 1)) return 'iPad'; // iPads say they're Macs
  if (/Android/.test(ua)) return /Mobile/.test(ua) ? 'Android phone' : 'Android tablet';
  if (/CrOS/.test(ua)) return 'Chromebook';
  if (/Macintosh/.test(ua)) return 'Mac';
  if (/Windows/.test(ua)) return 'Windows PC';
  return /Linux/.test(ua) ? 'Linux PC' : 'Browser';
}

/** Never sharing: a browser can't. */
export const webStatus = (): HostStatus => ({
  hosting: false, token: '', addresses: [], port: 0, device_name: webDeviceName(),
  online: { state: 'off', id: null, error: null }, pending: null, session: null,
});

/** Saves `png` as a download; its file name. */
export function download(png: Uint8Array): string {
  const a = document.createElement('a');
  a.href = URL.createObjectURL(new Blob([png as Uint8Array<ArrayBuffer>], { type: 'image/png' }));
  a.download = `RemoteDesk ${new Date().toISOString().slice(0, 19).replace('T', ' ').replace(/:/g, '-')}.png`;
  a.click();
  setTimeout(() => URL.revokeObjectURL(a.href), 60_000); // iOS reads it only once the user confirms
  return a.download;
}

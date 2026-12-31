import { useEffect, useRef } from 'react';
import { inApp, seal, unseal, updateHostOptions } from '../../lib/api';
import { DEFAULT_SETTINGS, hostOpts, type Settings } from '../../lib/settings';
import { useStored } from '../../lib/utils';
import { logOut } from '../authentication/account';

// Settings the engine must accept (and validate) before they're saved.
const HOST_KEYS: (keyof Settings)[] = ['deviceName', 'password', 'requireApproval', 'server', 'account'];

/**
 * The saved settings (over the defaults), `updateSettings` to change them, and the theme they pick.
 * `engineName`: the engine's device name (the fallback for hostOpts); `refresh`: re-reads the host status.
 */
export function useSettings(engineName: string | undefined, refresh: () => void) {
  const [storedSettings, setSettings] = useStored<Settings>('remotedesk.settings', DEFAULT_SETTINGS);
  // In a browser the connection server is the one that served this page.
  const settings: Settings = { ...DEFAULT_SETTINGS, ...storedSettings, ...(!inApp && { server: location.origin }) };
  const latest = useRef(settings); // for async flows: a login takes seconds, and Settings may change meanwhile
  useEffect(() => { latest.current = settings; });

  // The engine checks host options even when not sharing (e.g. a too-short password) and rejects with the
  // message to show; only accepted values are saved, so the next Start sharing can't fail on them.
  // Applied to the latest settings, not this render's: callers may have awaited (a login) since. A function
  // patch is built from those latest settings too.
  const updateSettings = async (p: Partial<Settings> | ((cur: Settings) => Partial<Settings>)) => {
    const cur = latest.current, patch = typeof p === 'function' ? p(cur) : p, applied = { ...patch };
    if ('server' in patch && patch.server !== cur.server) applied.account = null; // the login belongs to the old server
    const next = { ...cur, ...applied };
    if (HOST_KEYS.some(k => k in patch)) {
      await updateHostOptions(hostOpts(next, engineName));
      refresh();
    }
    if (patch.password) applied.password = await seal(patch.password); // the engine took it in the clear; we keep it sealed
    setSettings(s => ({ ...s, ...applied }));
    const old = cur.account;
    if (old && !next.account) unseal(old.token).then(t => logOut(old.server, t), () => {});
  };

  useEffect(() => {
    const mq = matchMedia('(prefers-color-scheme: light)');
    const apply = () => {
      document.documentElement.dataset.theme = settings.theme === 'system' ? (mq.matches ? 'light' : 'dark') : settings.theme;
    };
    apply();
    mq.addEventListener('change', apply);
    return () => mq.removeEventListener('change', apply);
  }, [settings.theme]);

  return { settings, setSettings, updateSettings };
}

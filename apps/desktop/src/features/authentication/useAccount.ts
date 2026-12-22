import { useEffect, useEffectEvent } from 'react';
import { seal, unseal } from '../../lib/api';
import type { Settings } from '../../lib/settings';
import type { Target, ToastFn } from '../../lib/utils';
import { useMyDevices } from '../devices/MyDevices';
import { removeDevice, type Login, type MyDevice } from './account';

/**
 * The signed-in account (if any) and its devices: sign in/out, and connect to or remove one of its PCs.
 * `updateSettings`: features/settings/useSettings.ts; `hosting`: sharing is on; `connect`: features/remote-session/useConnect.ts.
 */
export function useAccount({ settings, updateSettings, hosting, toast, fail, connect }: {
  settings: Settings; updateSettings: (p: Partial<Settings>) => Promise<void>; hosting: boolean;
  toast: ToastFn; fail: (e: unknown) => void; connect: (t: Target) => string | null;
}) {
  // A login is for the server it was made on; changing the server logs out (updateSettings).
  const account = settings.account?.server === settings.server ? settings.account : null;
  const mine = useMyDevices(account);

  // The login arrives in the clear; it's sealed before it's stored or handed to the engine (which unseals it).
  // `server`: the one it was made on (Settings may have changed since).
  const signIn = async (email: string, l: Login, server: string) => {
    const [token, key] = await Promise.all([seal(l.token), seal(l.key)]);
    await updateSettings({ account: { email, server, token, key } });
    toast({ text: `Signed in as ${email}`, detail: hosting ? undefined : 'Turn on sharing so your other PCs can reach this one.' });
  };
  const signOut = () => updateSettings({ account: null }).then(() => toast({ text: 'Logged out' }));
  // The server ended this login (removed from another PC, or 50 newer logins): drop it, so the engine stops
  // registering with it and Settings offers to log in again.
  const loginEnded = useEffectEvent(() => updateSettings({ account: null }).then(
    () => toast({ text: 'You were logged out', tone: 'error', detail: 'Log in again in Settings to see your other PCs.' }), fail));
  const signedOut = !!mine.error?.signedOut;
  useEffect(() => { if (signedOut) loginEnded(); }, [signedOut]);

  // One of our own PCs: connect with the account key, no code (PROTOCOL §5.3).
  const openMine = (d: MyDevice) => {
    if (!account) return;
    unseal(account.key).then(key => {
      const err = connect({ address: d.id, code: '', key, name: d.name || undefined });
      if (err) toast({ text: err, tone: 'error' });
    }, fail);
  };
  const removeMine = (d: MyDevice) => {
    if (!account) return;
    unseal(account.token).then(t => removeDevice(account.server, t, d.id)).then(mine.refresh, fail);
  };

  return { account, mine, signIn, signOut, openMine, removeMine };
}

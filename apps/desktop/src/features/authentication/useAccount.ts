import { useEffect, useEffectEvent } from 'react';
import { inApp, seal, unseal } from '../../lib/api';
import { usableAccount, type Settings } from '../../lib/settings';
import { useStored, type Target, type ToastFn } from '../../lib/utils';
import { useMyDevices } from '../devices/MyDevices';
import { fmtId } from '../remote-session/rtc';
import { AccountError, accountPubOf, deriveLogin, removeDevice, revokeDevices, revokeNext, type Login, type MyDevice, type MyKey, type Revoked } from './account';

/**
 * The signed-in account (if any) and its devices: sign in/out, and connect to or remove one of its PCs.
 * `updateSettings`: features/settings/useSettings.ts; `hosting`: sharing is on; `connect`: features/remote-session/useConnect.ts.
 */
export function useAccount({ settings, updateSettings, hosting, toast, fail, connect }: {
  settings: Settings; updateSettings: (p: Partial<Settings> | ((cur: Settings) => Partial<Settings>)) => Promise<void>; hosting: boolean;
  toast: ToastFn; fail: (e: unknown) => void; connect: (t: Target) => string | null;
}) {
  // A login is for the server it was made on; changing the server logs out (updateSettings).
  const account = usableAccount(settings.account, settings.server);
  const mine = useMyDevices(account);
  // The newest revoked list we know: the stored one, or a newer one just loaded (both signature-checked).
  const revoked = (mine.revoked?.v ?? 0) > (account?.revoked?.v ?? 0) ? mine.revoked : account?.revoked ?? null;

  // The login arrives in the clear; it's sealed before it's stored or handed to the engine (which unseals it).
  // `server`: the one it was made on (Settings may have changed since). `changed`: it's a new password for the same account.
  const signIn = async (email: string, l: Login, server: string, changed = false) => {
    const [token, deviceSeed] = await Promise.all([seal(l.token), seal(l.deviceSeed)]);
    await updateSettings({ account: { email, server, token, accountPub: l.accountPub, deviceSeed, cert: l.cert, revoked: l.revoked } });
    toast(changed ? { text: 'Password changed', detail: 'Log in with it on your other PCs: they were logged out.' }
      : { text: `Signed in as ${email}`, detail: hosting || !inApp ? undefined : 'Turn on sharing so your other PCs can reach this one.' });
  };
  const signOut = () => updateSettings({ account: null }).then(() => toast({ text: 'Logged out' }));
  // The server ended this login (removed or password changed on another PC, or 50 newer logins): drop it, so the engine
  // stops registering with it and Settings offers to log in again. Only that login: a password change here ends it too,
  // and its replacement may just have been saved.
  const loginEnded = useEffectEvent(() => {
    const ended = account?.token;
    let dropped = false;
    updateSettings(({ account: a }) => ((dropped = !!a && a.token === ended) ? { account: null } : {})).then(
      () => { if (dropped) toast({ text: 'You were logged out', tone: 'error', detail: 'Log in again in Settings to see your other PCs.' }); }, fail);
  });
  // Device ID -> the device key it had when we last connected to it.
  const [knownKeys, setKnownKeys] = useStored<Record<string, string>>('remotedesk.deviceKeys', {});
  const signedOut = !!mine.error?.signedOut;
  useEffect(() => { if (signedOut) loginEnded(); }, [signedOut]);

  // Store a revoked list and hand it to the engine, so this PC refuses those PCs too (as host and viewer). Onto
  // the latest settings: only the same login (not one logged out or replaced meanwhile), never an older list.
  const keepRevoked = (list: Revoked | null) => updateSettings(({ account: a }) =>
    a && list && a.cert === account?.cert && list.v > (a.revoked?.v ?? 0) ? { account: { ...a, revoked: list } } : {});
  const storeRevoked = useEffectEvent(() => { keepRevoked(revoked).catch(fail); });
  const revokedV = revoked?.v ?? 0;
  useEffect(() => { storeRevoked(); }, [revokedV]);

  // One of our own PCs: connect with our device key, no code (PROTOCOL §5.3). Which PC has which ID is only the server's
  // word, so say when it changes.
  const openMine = (d: MyDevice) => {
    if (!account) return;
    unseal(account.deviceSeed).then(deviceSeed => {
      const m = { accountPub: account.accountPub, deviceSeed, cert: account.cert, revoked: revoked?.revoked ?? [], host: d.device ?? undefined };
      const err = connect({ address: d.id, code: '', account: m, name: d.name || undefined });
      if (err) return toast({ text: err, tone: 'error' });
      if (!d.device) return;
      const known = knownKeys[d.id], key = d.device;
      if (known && known !== key) {
        toast({ text: `${d.name || fmtId(d.id)} has a new login`, tone: 'error', detail: "That's normal if you logged in on it again. If you didn't, check that this is the PC you meant." });
      }
      setKnownKeys(k => ({ ...k, [d.id]: key }));
    }, fail);
  };
  // Lock a PC out: the password's account key signs its device key onto the revoked list. Throws for the form.
  const revokeMine = async (d: MyDevice | MyKey, password: string) => {
    if (!account || !d.device) return;
    const { signSeed } = await deriveLogin(account.email, password);
    if (accountPubOf(signSeed) !== account.accountPub) throw new AccountError('Wrong password.');
    const list = revokeNext(signSeed, revoked, d.device);
    await revokeDevices(account.server, await unseal(account.token), list);
    await keepRevoked(list);
    mine.refresh();
    toast({ text: `${d.name || 'That PC'} is locked out`, detail: 'It was logged out, and your PCs refuse it from now on.' });
  };
  const removeMine = (d: MyDevice) => {
    if (!account) return;
    unseal(account.token).then(t => removeDevice(account.server, t, d.id)).then(mine.refresh, fail);
  };

  return { account, mine, signIn, signOut, openMine, revokeMine, removeMine };
}

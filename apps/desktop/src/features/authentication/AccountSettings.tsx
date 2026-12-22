// Accounts (docs/PROTOCOL.md §5.3): sign in here and on your other PCs; they list each other and connect without a code.
import { useState, type FormEvent } from 'react';
import { logIn, MIN_ACCOUNT_PASSWORD, normEmail, signUp, type Login } from './account';
import { errText } from '../../lib/api';
import type { Account } from '../../lib/settings';
import { SecretInput } from '../../components/ui';

/** Settings: log in, create an account, or log out. `signIn` saves the login (sealed) and gives it to the engine. */
export function AccountSettings({ account, server, signIn, signOut }: {
  account: Account | null; server: string; signIn: (email: string, l: Login, server: string) => Promise<void>; signOut: () => Promise<void>;
}) {
  const [mode, setMode] = useState<'login' | 'signup'>('login');
  const [email, setEmail] = useState('');
  const [pw, setPw] = useState('');
  const [pw2, setPw2] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');

  if (account && account.server === server) {
    return (
      <div className="account-in">
        <p><strong className="ok">Signed in as {account.email}.</strong> Your PCs signed in to this account connect to each other without a code.
          This PC appears on them while sharing is on.</p>
        <button className="btn" onClick={() => signOut().catch(e => setError(errText(e)))}>Log out</button>
        {error && <p className="error" role="alert">{error}</p>}
      </div>
    );
  }
  if (!server) {
    return <p className="muted">Accounts live on your connection server. <button className="link" onClick={() => document.getElementById('sg-net')?.scrollIntoView({ behavior: 'smooth' })}>
      Set one up</button> first.</p>;
  }

  const submit = async (e: FormEvent) => {
    e.preventDefault();
    if (!/^[^\s@]+@[^\s@]+$/.test(email.trim())) return setError("That doesn't look like an email address.");
    if (mode === 'signup' && pw !== pw2) return setError("The passwords don't match.");
    setBusy(true);
    setError('');
    try {
      const login = await (mode === 'signup' ? signUp : logIn)(server, email, pw);
      await signIn(normEmail(email), login, server);
      setPw(''); setPw2('');
    } catch (err) {
      setError(errText(err));
    } finally {
      setBusy(false);
    }
  };
  const field = (s: string) => (v: string) => { (s === 'pw' ? setPw : setPw2)(v); setError(''); };
  return (
    <form className="account-form" onSubmit={submit}>
      <div className="field">
        <label htmlFor="acct-email">Email</label>
        <input id="acct-email" type="email" autoComplete="username" spellCheck={false} value={email}
          onChange={e => { setEmail(e.target.value); setError(''); }} />
      </div>
      <div className="field">
        <label htmlFor="acct-pw">Password</label>
        <SecretInput id="acct-pw" value={pw} onChange={field('pw')}
          placeholder={mode === 'signup' ? `At least ${MIN_ACCOUNT_PASSWORD} characters` : undefined} />
      </div>
      {mode === 'signup' && (
        <div className="field">
          <label htmlFor="acct-pw2">Password again</label>
          <SecretInput id="acct-pw2" value={pw2} onChange={field('pw2')} />
        </div>
      )}
      {mode === 'signup' && (
        <p className="hint">There's no password reset: the server never sees your password, so nobody can recover it.
          Anyone with it can control your signed-in PCs without asking.</p>
      )}
      {error && <p className="error" role="alert">{error}</p>}
      <div className="account-actions">
        <button className="btn btn-primary" type="submit" disabled={busy || !email || !pw}>
          {busy ? 'Please wait…' : mode === 'signup' ? 'Create account' : 'Log in'}
        </button>
        <button className="btn btn-quiet" type="button" disabled={busy}
          onClick={() => { setMode(m => (m === 'login' ? 'signup' : 'login')); setError(''); setPw2(''); }}>
          {mode === 'login' ? 'Create an account instead' : 'I have an account'}
        </button>
      </div>
    </form>
  );
}

// Accounts (docs/PROTOCOL.md §5.3): sign in here and on your other PCs; they list each other and connect without a code.
import { useState, type FormEvent } from 'react';
import { changePassword, deleteAccount, logIn, MIN_ACCOUNT_PASSWORD, normEmail, signUp, type Login } from './account';
import { errText, inApp } from '../../lib/api';
import type { Account } from '../../lib/settings';
import { SecretInput } from '../../components/ui';

type SignIn = (email: string, l: Login, server: string, changed?: boolean) => Promise<void>;

/** Settings: log in, create an account, or manage it. `name`: this PC's, shown on the account's other PCs. `signIn` saves the login (sealed) and gives it to the engine. */
export function AccountSettings({ account, server, name, signIn, signOut }: {
  account: Account | null; server: string; name: string; signIn: SignIn; signOut: () => Promise<void>;
}) {
  const [mode, setMode] = useState<'login' | 'signup'>('login');
  const [email, setEmail] = useState('');
  const [pw, setPw] = useState('');
  const [pw2, setPw2] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');

  if (account && account.server === server) return <SignedIn account={account} name={name} signIn={signIn} signOut={signOut} />;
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
      const login = await (mode === 'signup' ? signUp : logIn)(server, email, pw, name);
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

/** Signed in: log out, change the password, or delete the account (both ask for the current password). */
function SignedIn({ account, name, signIn, signOut }: { account: Account; name: string; signIn: SignIn; signOut: () => Promise<void> }) {
  const [form, setForm] = useState<'password' | 'delete' | null>(null);
  const [pw, setPw] = useState('');
  const [next, setNext] = useState('');
  const [next2, setNext2] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const show = (f: typeof form) => { setForm(f); setPw(''); setNext(''); setNext2(''); setError(''); };
  const field = (set: (v: string) => void) => (v: string) => { set(v); setError(''); };

  const submit = async (e: FormEvent) => {
    e.preventDefault();
    if (form === 'password' && next !== next2) return setError("The new passwords don't match.");
    setBusy(true);
    setError('');
    try {
      if (form === 'password') {
        await signIn(account.email, await changePassword(account.server, account.email, pw, next, name), account.server, true);
        show(null);
      } else {
        await deleteAccount(account.server, account.email, pw);
        await signOut();
      }
    } catch (err) {
      setError(errText(err));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="account-in">
      <p><strong className="ok">Signed in as {account.email}.</strong> Your PCs signed in to this account connect to each other without a code.
        {inApp ? 'This PC appears on them while sharing is on.' : ''}</p>
      {form === null ? (
        <div className="account-actions">
          <button className="btn" onClick={() => signOut().catch(e => setError(errText(e)))}>Log out</button>
          <button className="btn btn-quiet" onClick={() => show('password')}>Change password</button>
          <button className="btn btn-quiet" onClick={() => show('delete')}>Delete account</button>
        </div>
      ) : (
        <form className="account-form" onSubmit={submit}>
          <p className="hint">{form === 'password'
            ? "Your other PCs are logged out and can't be reached through your account until someone logs in on each of them with the new password."
            : "Deletes the account from the connection server and logs out all your PCs. This can't be undone."}</p>
          <div className="field">
            <label htmlFor="acct-cur">Current password</label>
            <SecretInput id="acct-cur" value={pw} onChange={field(setPw)} />
          </div>
          {form === 'password' && (
            <>
              <div className="field">
                <label htmlFor="acct-new">New password</label>
                <SecretInput id="acct-new" value={next} onChange={field(setNext)} placeholder={`At least ${MIN_ACCOUNT_PASSWORD} characters`} />
              </div>
              <div className="field">
                <label htmlFor="acct-new2">New password again</label>
                <SecretInput id="acct-new2" value={next2} onChange={field(setNext2)} />
              </div>
            </>
          )}
          <div className="account-actions">
            <button className={`btn ${form === 'delete' ? 'btn-danger' : 'btn-primary'}`} type="submit" disabled={busy || !pw || (form === 'password' && !next)}>
              {busy ? 'Please wait…' : form === 'password' ? 'Change password' : 'Delete account'}
            </button>
            <button className="btn btn-quiet" type="button" disabled={busy} onClick={() => show(null)}>Cancel</button>
          </div>
        </form>
      )}
      {error && <p className="error" role="alert">{error}</p>}
    </div>
  );
}

import { useState, type FormEvent, type ReactNode } from 'react';
import { errText, inApp, openFolder, QUALITIES, type Quality } from '../../lib/api';
import { serverUrl } from '../remote-session/rtc';
import type { Settings, Theme } from '../../lib/settings';
import type { ToastFn } from '../../lib/utils';
import { Icon, SecretInput, Switch } from '../../components/ui';

function Row({ id, title, desc, children }: { id: string; title: string; desc?: ReactNode; children: ReactNode }) {
  return (
    <div className="set-row">
      <div className="set-text">
        <div id={id} className="set-title">{title}</div>
        {desc && <div className="set-desc">{desc}</div>}
      </div>
      <div className="set-control">{children}</div>
    </div>
  );
}

function Segmented<T extends string>({ name, labelledBy, value, options, onChange }: {
  name: string; labelledBy: string; value: T; options: [T, string][]; onChange: (v: T) => void;
}) {
  return (
    <div className="segmented" role="radiogroup" aria-labelledby={labelledBy}>
      {options.map(([v, label]) => (
        <label key={v} className={v === value ? 'is-on' : undefined}>
          <input type="radio" name={name} value={v} checked={v === value} onChange={() => onChange(v)} />
          {label}
        </label>
      ))}
    </div>
  );
}

const QUALITY_OPTIONS: [Quality | 'auto', string][] = [['auto', 'Automatic'], ...QUALITIES.map(x => [x.q, x.label] as [Quality, string])];

// `update` rejects with the engine's message when it refuses a host option; nothing is saved then.
// account: the Account section (features/authentication/AccountSettings.tsx).
export default function SettingsPage({ settings, update, toast, fail, account }: {
  settings: Settings; update: (p: Partial<Settings>) => Promise<void>; toast: ToastFn; fail: (e: unknown) => void; account: ReactNode;
}) {
  const [name, setName] = useState(settings.deviceName);
  const [pw, setPw] = useState('');
  const [pwErr, setPwErr] = useState('');
  const [server, setServer] = useState(settings.server);
  const [serverErr, setServerErr] = useState('');

  const saveName = (e?: FormEvent) => {
    e?.preventDefault();
    const n = name.trim();
    if (!n) return setName(settings.deviceName);
    if (n !== settings.deviceName) update({ deviceName: n }).then(() => toast({ text: 'Device name saved' }), fail);
  };
  const savePw = (e: FormEvent) => {
    e.preventDefault();
    update({ password: pw }).then(() => { setPw(''); toast({ text: 'Unattended access password saved' }); }, err => setPwErr(errText(err)));
  };

  const saveServer = (e: FormEvent) => {
    e.preventDefault();
    let url: string;
    try { url = serverUrl(server); } catch (err) { return setServerErr(errText(err)); }
    setServer(url);
    if (url === settings.server) return;
    update({ server: url }).then(() => toast({ text: url ? 'Connection server saved' : 'Connection server removed. Internet connections are off.' }),
      err => setServerErr(errText(err)));
  };

  return (
    <div className="page">
      <header className="page-head"><h1>Settings</h1></header>

      <section className="card set-group" aria-labelledby="sg-account">
        <h2 id="sg-account">Account</h2>
        {account}
      </section>

      <section className="card set-group" aria-labelledby="sg-device">
        <h2 id="sg-device">This device</h2>
        <Row id="s-name" title="Device name" desc={inApp ? 'Shown to people who connect to this PC and on their network list.' : 'Shown on the PCs you connect to.'}>
          <form onSubmit={saveName}>
            <input aria-labelledby="s-name" value={name} onChange={e => setName(e.target.value)} onBlur={() => saveName()} maxLength={64} />
          </form>
        </Row>
        {inApp && (
          <Row id="s-auto" title="Start sharing when RemoteDesk opens">
            <Switch label="Start sharing when RemoteDesk opens" checked={settings.autoStart} onChange={v => update({ autoStart: v })} />
          </Row>
        )}
      </section>

      {inApp && <section className="card set-group" aria-labelledby="sg-security">
        <h2 id="sg-security">Security</h2>
        <Row id="s-approve" title="Ask before accepting connections"
          desc="Someone with the session code waits until you click Accept.">
          <Switch label="Ask before accepting connections" checked={settings.requireApproval} onChange={v => update({ requireApproval: v }).catch(fail)} />
        </Row>
        <Row id="s-pw" title="Unattended access password"
          desc={<>
            {settings.password ? <strong className="ok">A password is set.</strong> : 'No password set.'}{' '}
            Anyone who knows this password can connect and control this PC without your approval, while sharing is on.
          </>}>
          <form className="pw-form" onSubmit={savePw}>
            <SecretInput value={pw} onChange={v => { setPw(v); setPwErr(''); }} placeholder={settings.password ? 'New password' : 'At least 12 characters'} />
            <button className="btn" type="submit">{settings.password ? 'Change' : 'Set password'}</button>
            {settings.password && (
              <button className="btn btn-quiet" type="button"
                onClick={() => update({ password: '' }).then(() => toast({ text: 'Unattended access password removed' }), fail)}>Remove</button>
            )}
          </form>
          {pwErr && <p className="error" role="alert">{pwErr}</p>}
        </Row>
      </section>}

      {inApp && <section className="card set-group" aria-labelledby="sg-net">
        <h2 id="sg-net">Internet</h2>
        <Row id="s-server" title="Connection server"
          desc={<>Needed to connect over the internet by device ID, both ways, and for your account. Changing it logs you out.
            Leave empty to use only your local network.
            Set up your own: see docs/DEPLOY.md.</>}>
          <form className="pw-form" onSubmit={saveServer}>
            <input aria-labelledby="s-server" inputMode="url" value={server} spellCheck={false} autoComplete="off"
              placeholder="https://connect.example.com" onChange={e => { setServer(e.target.value); setServerErr(''); }} />
            <button className="btn" type="submit">Save</button>
          </form>
          {serverErr && <p className="error" role="alert">{serverErr}</p>}
        </Row>
      </section>}

      <section className="card set-group" aria-labelledby="sg-view">
        <h2 id="sg-view">Viewing</h2>
        <Row id="s-quality" title="Default connection quality"
          desc="Automatic uses Balanced on your network and Fastest over the internet. You can still change it during a session.">
          <Segmented<Quality | 'auto'> name="quality" labelledBy="s-quality" value={settings.quality} onChange={v => update({ quality: v })}
            options={QUALITY_OPTIONS} />
        </Row>
        <Row id="s-theme" title="Theme">
          <Segmented<Theme> name="theme" labelledBy="s-theme" value={settings.theme} onChange={v => update({ theme: v })}
            options={[['dark', 'Dark'], ['light', 'Light'], ['system', 'System']]} />
        </Row>
      </section>

      {inApp && <section className="card set-group" aria-labelledby="sg-files">
        <h2 id="sg-files">Folders</h2>
        <Row id="s-recv" title="Received files" desc="Files sent to this PC during a session.">
          <button className="btn" onClick={() => openFolder('received').catch(fail)}><Icon name="folder" size={16} />Open folder</button>
        </Row>
        <Row id="s-shots" title="Screenshots" desc="Screenshots you take while viewing another PC.">
          <button className="btn" onClick={() => openFolder('screenshots').catch(fail)}><Icon name="folder" size={16} />Open folder</button>
        </Row>
      </section>}
    </div>
  );
}

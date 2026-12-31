import { useCallback, useEffect, useEffectEvent, useState } from 'react';
import { ChatPanel, Icon, Logo, Toasts, type IconName } from '../components/ui';
import Book from '../features/address-book/Book';
import { AccountSettings } from '../features/authentication/AccountSettings';
import { useAccount } from '../features/authentication/useAccount';
import { MyDevices } from '../features/devices/MyDevices';
import History from '../features/history/History';
import Home from '../features/hosting/Home';
import { ControlBanner, RequestModal } from '../features/hosting/Host';
import { useHosting } from '../features/hosting/useHosting';
import ConnectPage from '../features/remote-session/Connect';
import { fmtId } from '../features/remote-session/rtc';
import { useConnect } from '../features/remote-session/useConnect';
import Viewer from '../features/remote-session/Viewer';
import SettingsPage from '../features/settings/Settings';
import { useSettings } from '../features/settings/useSettings';
import { deviceName, disconnectViewer, errText, inApp, isSealed, respondRequest, seal, setPermissions, startHosting, stopHosting, unseal } from '../lib/api';
import { hostOpts } from '../lib/settings';
import { uid, useStored, type Device, type HistoryEntry, type Target, type Toast } from '../lib/utils';

type Page = 'home' | 'connect' | 'book' | 'history' | 'settings';
const NAV: [Page, string, IconName][] = [
  ['home', 'Home', 'home'],
  ['connect', 'Connect', 'monitor'],
  ['book', 'Address book', 'book'],
  ['history', 'History', 'clock'],
  ['settings', 'Settings', 'sliders'],
];
let toastSeq = 0;

export default function App() {
  const [book, setBook] = useStored<Device[]>('remotedesk.book', []);
  const [history, setHistory] = useStored<HistoryEntry[]>('remotedesk.history', []);
  const [page, setPage] = useState<Page>('home');
  const [prefill, setPrefill] = useState<{ t: Target; n: number } | null>(null);
  const [toasts, setToasts] = useState<Toast[]>([]);

  const toast = useCallback((t: Omit<Toast, 'id'>) => setToasts(ts => [...ts.slice(-3), { ...t, id: ++toastSeq }]), []);
  const dismiss = useCallback((id: number) => setToasts(ts => ts.filter(t => t.id !== id)), []);
  const fail = useCallback((e: unknown) => toast({ text: errText(e), tone: 'error' }), [toast]);

  const { status, engineErr, gotStatus, refresh, chat, chatOpen, setChatOpen, unread, setUnread, sendMsg } = useHosting({ toast, fail, setHistory });
  const { settings, setSettings, updateSettings } = useSettings(status?.device_name, refresh);
  const { recent, setRecent, target, connect, exitViewer } = useConnect({ server: settings.server, book, setHistory });
  const { account, mine, signIn, signOut, openMine, revokeMine, removeMine } = useAccount({
    settings, updateSettings, hosting: !!status?.hosting, toast, fail, connect,
  });

  const name = settings.deviceName || status?.device_name || 'This PC';
  // This PC's ID, remembered: while not sharing the engine has none, and the PC mustn't list itself.
  const [lastId, setLastId] = useStored<string | null>('remotedesk.selfId', null);
  const selfId = status?.online.id ?? lastId;
  useEffect(() => { if (selfId && selfId !== lastId) setLastId(selfId); }, [selfId, lastId, setLastId]);
  const session = status?.session ?? null;

  // First run: default device name from the OS, then optional auto-start. Reads the settings as loaded.
  const firstRun = useEffectEvent(async () => {
    // Older versions saved passwords in plain text: seal them now.
    const pw = settings.password;
    if (pw && !isSealed(pw)) seal(pw).then(p => setSettings(s => (s.password === pw ? { ...s, password: p } : s)), () => {});
    for (const d of book) {
      const plain = d.secret;
      if (plain && !isSealed(plain)) seal(plain).then(p => setBook(b => b.map(x => (x.secret === plain ? { ...x, secret: p } : x))), () => {});
    }
    let n = settings.deviceName;
    if (!n) {
      n = await deviceName().catch(() => '');
      if (n) setSettings(s => ({ ...s, deviceName: n }));
    }
    if (settings.autoStart) startHosting(hostOpts({ ...settings, deviceName: n })).then(gotStatus, fail);
  });
  useEffect(() => { firstRun(); }, []);

  const nav = (p: Page) => { setPrefill(null); setPage(p); };
  const goConnect = (t: Target) => { setPrefill(p => ({ t, n: (p?.n ?? 0) + 1 })); setPage('connect'); };

  const toggleSharing = () => status?.hosting
    ? stopHosting().then(refresh, fail)
    : startHosting(hostOpts(settings, status?.device_name)).then(gotStatus, fail);

  // One of our own online PCs → connect with the account key; a saved password → connect now; otherwise open
  // Connect with the address filled and the code field focused.
  const openDevice = (address: string, deviceLabel?: string) => {
    const d = book.find(x => x.address === address);
    const own = mine.devices?.find(x => x.id === address && x.online);
    if (own) openMine({ ...own, name: deviceLabel ?? d?.name ?? own.name });
    else if (d?.secret) {
      unseal(d.secret).then(code => { const err = connect({ address, code, name: d.name }); if (err) toast({ text: err, tone: 'error' }); }, fail);
    } else goConnect({ address, code: '', name: deviceLabel ?? d?.name });
  };
  const addDevice = (d: { name: string; address: string }) => {
    if (book.some(x => x.address === d.address)) return toast({ text: `${fmtId(d.address)} is already in your address book` });
    setBook(b => [...b, { id: uid(), name: d.name, address: d.address, favorite: false }]);
    toast({ text: `Saved ${d.name} to your address book`, action: { label: 'Open', run: () => nav('book') } });
  };

  const sideState = session ? 'alarm' : status?.hosting ? 'live' : 'off';
  const ongoingIn = session ? history.find(h => h.dir === 'in' && !h.end)?.id : undefined;

  return (
    <div className={`app${session ? ' is-controlled' : ''}`}>
      {session && (
        <ControlBanner session={session} unread={unread} chatOpen={chatOpen}
          onDisconnect={() => disconnectViewer().then(refresh, fail)}
          onPerms={p => setPermissions(p).then(refresh, fail)}
          onChat={() => { setChatOpen(o => !o); setUnread(0); }} />
      )}
      {target ? (
        <div className="viewer-wrap">
          <Viewer address={target.address} server={settings.server} code={target.code} account={target.account}
            label={target.name || fmtId(target.address)}
            myName={name} quality={settings.quality} toast={toast} onExit={exitViewer} />
        </div>
      ) : (
        <div className="shell">
          <nav className="side" aria-label="Main">
            <div className="brand"><Logo />RemoteDesk</div>
            <ul className="nav">
              {NAV.map(([id, label, icon]) => (
                <li key={id}>
                  <button className="nav-item" aria-current={page === id ? 'page' : undefined} onClick={() => nav(id)}>
                    <Icon name={icon} />{label}
                  </button>
                </li>
              ))}
            </ul>
            <span className="grow" />
            <button className="side-device" onClick={() => nav('home')} title="This device">
              <span className={`state-dot is-${sideState}`} aria-hidden="true" />
              <span className="side-device-text">
                <strong>{name}</strong>
                <span>{!inApp ? 'Viewing only' : session ? 'Being controlled' : status?.hosting ? 'Sharing' : engineErr ? 'Sharing unavailable' : 'Not sharing'}</span>
              </span>
            </button>
          </nav>
          <main className="main">
            {page === 'home' && (
              <Home status={status} engineErr={engineErr} settings={settings} name={name}
                onToggle={toggleSharing} connect={connect} goSettings={() => nav('settings')}
                mine={account && <MyDevices mine={mine} selfId={selfId} open={openMine} revoke={revokeMine} remove={removeMine}
                  goSettings={() => nav('settings')} />} />
            )}
            {page === 'connect' && (
              <ConnectPage connect={connect} prefill={prefill} recent={recent} setRecent={setRecent}
                book={book} openDevice={openDevice} addDevice={addDevice} />
            )}
            {page === 'book' && <Book book={book} setBook={setBook} openDevice={openDevice} />}
            {page === 'history' && <History history={history} clear={() => setHistory([])} ongoing={ongoingIn} openDevice={openDevice} />}
            {page === 'settings' && <SettingsPage settings={settings} update={updateSettings} toast={toast} fail={fail}
              account={<AccountSettings account={account} server={settings.server} name={name} signIn={signIn} signOut={signOut} />} />}
          </main>
        </div>
      )}
      {session && chatOpen && (
        <ChatPanel className="chat-float" peer={session.name} msgs={chat} onSend={sendMsg} onClose={() => setChatOpen(false)} />
      )}
      {status?.pending && (
        <RequestModal key={status.pending.id} req={status.pending}
          onRespond={a => respondRequest(status.pending!.id, a).then(refresh, fail)} />
      )}
      <Toasts toasts={toasts} dismiss={dismiss} />
    </div>
  );
}

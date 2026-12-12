import { useCallback, useEffect, useState } from 'react';
import {
  deviceName, disconnectViewer, errText, hostStatus, onHostEvent, openFolder, respondRequest, sendChat, setPermissions,
  startHosting, stopHosting, updateHostOptions, type HostStatus,
} from './api';
import { baseUrl, classify, fmtId } from './rtc';
import Viewer from './Viewer';
import Book from './app/Book';
import ConnectPage from './app/Connect';
import History from './app/History';
import Home from './app/Home';
import { ChatPanel, ControlBanner, RequestModal, Toasts, type Msg } from './app/Host';
import {
  DEFAULT_SETTINGS, fmtSize, hostOpts, uid, useStored,
  type Device, type Page, type Recent, type Session, type Settings, type Target, type Toast,
} from './app/lib';
import SettingsPage from './app/Settings';
import { Icon, Logo, type IconName } from './app/ui';

const NAV: [Page, string, IconName][] = [
  ['home', 'Home', 'home'],
  ['connect', 'Connect', 'monitor'],
  ['book', 'Address book', 'book'],
  ['history', 'History', 'clock'],
  ['settings', 'Settings', 'sliders'],
];
let toastSeq = 0;

export default function App() {
  const [storedSettings, setSettings] = useStored<Settings>('remotedesk.settings', DEFAULT_SETTINGS);
  const settings = { ...DEFAULT_SETTINGS, ...storedSettings };
  const [recent, setRecent] = useStored<Recent[]>('remotedesk.recent', []);
  const [book, setBook] = useStored<Device[]>('remotedesk.book', []);
  const [history, setHistory] = useStored<Session[]>('remotedesk.history', []);
  const [status, setStatus] = useState<HostStatus | null>(null);
  const [engineErr, setEngineErr] = useState('');
  const [page, setPage] = useState<Page>('home');
  const [prefill, setPrefill] = useState<{ t: Target; n: number } | null>(null);
  const [target, setTarget] = useState<(Target & { histId: string }) | null>(null);
  const [toasts, setToasts] = useState<Toast[]>([]);
  const [chat, setChat] = useState<Msg[]>([]);
  const [chatOpen, setChatOpen] = useState(false);
  const [readAt, setReadAt] = useState(0);

  const name = settings.deviceName || status?.device_name || 'This PC';
  const session = status?.session ?? null;

  const toast = useCallback((t: Omit<Toast, 'id'>) => {
    const id = ++toastSeq;
    setToasts(ts => [...ts.slice(-3), { ...t, id }]);
    setTimeout(() => setToasts(ts => ts.filter(x => x.id !== id)), t.tone === 'error' ? 10000 : 6000);
  }, []);
  const fail = useCallback((e: unknown) => toast({ text: errText(e), tone: 'error' }), [toast]);
  const refresh = useCallback(() => hostStatus().then(s => { setStatus(s); setEngineErr(''); }, e => setEngineErr(errText(e))), []);

  // Polled on every screen so the "being controlled" banner and approval dialog can't be hidden by the Viewer.
  useEffect(() => {
    refresh();
    const t = setInterval(refresh, 1000);
    return () => clearInterval(t);
  }, [refresh]);

  // First run: default device name from the OS, then optional auto-start.
  useEffect(() => {
    (async () => {
      let n = settings.deviceName;
      if (!n) {
        n = await deviceName().catch(() => '');
        if (n) setSettings(s => ({ ...s, deviceName: n }));
      }
      if (settings.autoStart) startHosting(hostOpts({ ...settings, deviceName: n })).then(setStatus, fail);
    })();
  }, []);

  useEffect(() => {
    const mq = matchMedia('(prefers-color-scheme: light)');
    const apply = () => {
      document.documentElement.dataset.theme = settings.theme === 'system' ? (mq.matches ? 'light' : 'dark') : settings.theme;
    };
    apply();
    mq.addEventListener('change', apply);
    return () => mq.removeEventListener('change', apply);
  }, [settings.theme]);

  useEffect(() => {
    const closeOpenIncoming = (h: Session[], end: number) => h.map(x => (x.dir === 'in' && !x.end ? { ...x, end } : x));
    const un = onHostEvent(e => {
      switch (e.kind) {
        case 'request': refresh(); break;
        // Apply right away; the 1 s poll would show it too, just later.
        case 'online': setStatus(s => s && { ...s, online: { state: e.state, id: e.id, error: e.error } }); break;
        case 'connected': {
          const now = Date.now();
          setHistory(h => [{ id: uid(), dir: 'in' as const, name: e.name, address: e.ip, start: now }, ...closeOpenIncoming(h, now)].slice(0, 200));
          setChat([]);
          toast({ text: `${e.name} connected to this PC`, tone: 'alarm' });
          refresh();
          break;
        }
        case 'disconnected':
          setHistory(h => closeOpenIncoming(h, Date.now()));
          setChatOpen(false);
          toast({ text: 'Remote session ended' });
          refresh();
          break;
        case 'chat': setChat(c => [...c, { me: false, text: e.text, at: Date.now() }]); break;
        case 'file':
          toast({ text: `Received ${e.name} (${fmtSize(e.size)})`, action: { label: 'Show in folder', run: () => { openFolder('received').catch(fail); } } });
          break;
      }
    });
    un.catch(() => {}); // not running inside Tauri (plain browser dev): no events, nothing to do
    return () => { un.then(f => f(), () => {}); };
  }, [refresh, toast, fail, setHistory]);

  useEffect(() => { if (chatOpen) setReadAt(Date.now()); }, [chatOpen, chat.length]);
  const unread = chat.filter(m => !m.me && m.at > readAt).length;

  const nav = (p: Page) => { setPrefill(null); setPage(p); };
  const goConnect = (t: Target) => { setPrefill(p => ({ t, n: (p?.n ?? 0) + 1 })); setPage('connect'); };

  const updateSettings = (patch: Partial<Settings>) => {
    const next = { ...settings, ...patch };
    setSettings(next);
    if (status?.hosting && ('deviceName' in patch || 'password' in patch || 'requireApproval' in patch || 'server' in patch))
      updateHostOptions(hostOpts(next, status.device_name)).then(refresh, fail);
  };

  const toggleSharing = () => status?.hosting
    ? stopHosting().then(refresh, fail)
    : startHosting(hostOpts(settings, status?.device_name)).then(s => { setStatus(s); setEngineErr(''); }, fail);

  const connect = (t: Target): string | null => {
    const { kind, address } = classify(t.address), code = t.code.trim();
    if (kind === 'id') {
      if (!settings.server) return 'Connecting by ID needs a connection server. Set one in Settings, under Internet.';
    } else try { baseUrl(address); } catch {
      return address ? `"${address}" isn't a valid ID or address.` : 'Enter the ID or address of the other PC.';
    }
    if (!code) return 'Enter the session code or password shown on the other PC.';
    const label = t.name || book.find(d => d.address === address)?.name;
    setRecent(r => [{ address, code, name: label, lastUsed: Date.now() }, ...r.filter(x => x.address !== address)].slice(0, 8));
    const histId = uid();
    setHistory(h => [{ id: histId, dir: 'out' as const, name: label || fmtId(address), address, start: Date.now() }, ...h].slice(0, 200));
    setTarget({ address, code, name: label, histId });
    return null;
  };
  const exitViewer = () => {
    const id = target?.histId;
    setHistory(h => h.map(x => (x.id === id ? { ...x, end: Date.now() } : x)));
    setTarget(null);
  };
  // Saved password → connect now; otherwise open Connect with the address filled and the code field focused.
  const openDevice = (address: string, deviceLabel?: string) => {
    const d = book.find(x => x.address === address);
    if (d?.secret) { const err = connect({ address, code: d.secret, name: d.name }); if (err) toast({ text: err, tone: 'error' }); }
    else goConnect({ address, code: '', name: deviceLabel ?? d?.name });
  };
  const addDevice = (d: { name: string; address: string }) => {
    if (book.some(x => x.address === d.address)) return toast({ text: `${fmtId(d.address)} is already in your address book` });
    setBook(b => [...b, { id: uid(), name: d.name, address: d.address, favorite: false }]);
    toast({ text: `Saved ${d.name} to your address book`, action: { label: 'Open', run: () => nav('book') } });
  };
  const sendMsg = (text: string) => sendChat(text).then(() => {
    setChat(c => [...c, { me: true, text, at: Date.now() }]);
    return true;
  }, e => { fail(e); return false; });

  const sideState = session ? 'alarm' : status?.hosting ? 'live' : 'off';
  const ongoingIn = session ? history.find(h => h.dir === 'in' && !h.end)?.id : undefined;

  return (
    <div className={`app${session ? ' is-controlled' : ''}`}>
      {session && (
        <ControlBanner session={session} unread={unread} chatOpen={chatOpen}
          onDisconnect={() => disconnectViewer().then(refresh, fail)}
          onPerms={p => setPermissions(p).then(refresh, fail)}
          onChat={() => setChatOpen(o => !o)} />
      )}
      {target ? (
        <div className="viewer-wrap">
          <Viewer address={target.address} server={settings.server} code={target.code} label={target.name || fmtId(target.address)}
            myName={name} quality={settings.quality} onExit={exitViewer} />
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
                <span>{session ? 'Being controlled' : status?.hosting ? 'Sharing' : engineErr ? 'Sharing unavailable' : 'Not sharing'}</span>
              </span>
            </button>
          </nav>
          <main className="main">
            {page === 'home' && (
              <Home status={status} engineErr={engineErr} settings={settings} name={name}
                onToggle={toggleSharing} connect={connect} goSettings={() => nav('settings')} />
            )}
            {page === 'connect' && (
              <ConnectPage connect={connect} prefill={prefill} recent={recent} setRecent={setRecent}
                book={book} openDevice={openDevice} addDevice={addDevice} />
            )}
            {page === 'book' && <Book book={book} setBook={setBook} openDevice={openDevice} />}
            {page === 'history' && <History history={history} clear={() => setHistory([])} ongoing={ongoingIn} openDevice={openDevice} />}
            {page === 'settings' && <SettingsPage settings={settings} update={updateSettings} toast={toast} fail={fail} />}
          </main>
        </div>
      )}
      {session && chatOpen && <ChatPanel peer={session.name} msgs={chat} onSend={sendMsg} onClose={() => setChatOpen(false)} />}
      {status?.pending && (
        <RequestModal key={`${status.pending.name}|${status.pending.ip}`} req={status.pending}
          onRespond={a => respondRequest(a).then(refresh, fail)} />
      )}
      <Toasts toasts={toasts} dismiss={id => setToasts(ts => ts.filter(t => t.id !== id))} />
    </div>
  );
}

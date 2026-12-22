import { useCallback, useEffect, useEffectEvent, useState } from 'react';
import {
  deviceName, disconnectViewer, errText, hostStatus, isSealed, onHostEvent, openFolder, respondRequest, seal, sendChat,
  setPermissions, startHosting, stopHosting, unseal, updateHostOptions, type HostEvent, type HostStatus,
} from './api';
import { baseUrl, classify, fmtId } from './rtc';
import Viewer from './Viewer';
import Book from './app/Book';
import ConnectPage from './app/Connect';
import History from './app/History';
import Home from './app/Home';
import { ControlBanner, RequestModal } from './app/Host';
import {
  addMsg, DEFAULT_SETTINGS, fmtSize, hostOpts, uid, useStored,
  type Device, type HistoryEntry, type Msg, type Page, type Recent, type Settings, type Target, type Toast,
} from './app/lib';
import SettingsPage from './app/Settings';
import { ChatPanel, Icon, Logo, Toasts, type IconName } from './app/ui';

const NAV: [Page, string, IconName][] = [
  ['home', 'Home', 'home'],
  ['connect', 'Connect', 'monitor'],
  ['book', 'Address book', 'book'],
  ['history', 'History', 'clock'],
  ['settings', 'Settings', 'sliders'],
];
// Host events report every status change; this poll only catches one that got lost, and only while sharing.
const STATUS_POLL_MS = 15000;
// Settings the engine must accept (and validate) before they're saved.
const HOST_KEYS: (keyof Settings)[] = ['deviceName', 'password', 'requireApproval', 'server'];
// Older versions stored the session code in each Recent entry.
const scrubRecent = (rs: Recent[]) => rs.map(({ address, name, lastUsed }) => ({ address, name, lastUsed }));
let toastSeq = 0;

export default function App() {
  const [storedSettings, setSettings] = useStored<Settings>('remotedesk.settings', DEFAULT_SETTINGS);
  const settings = { ...DEFAULT_SETTINGS, ...storedSettings };
  const [recent, setRecent] = useStored<Recent[]>('remotedesk.recent', [], scrubRecent);
  const [book, setBook] = useStored<Device[]>('remotedesk.book', []);
  const [history, setHistory] = useStored<HistoryEntry[]>('remotedesk.history', []);
  const [status, setStatus] = useState<HostStatus | null>(null);
  const [engineErr, setEngineErr] = useState('');
  const [page, setPage] = useState<Page>('home');
  const [prefill, setPrefill] = useState<{ t: Target; n: number } | null>(null);
  const [target, setTarget] = useState<(Target & { histId: string }) | null>(null);
  const [toasts, setToasts] = useState<Toast[]>([]);
  const [chat, setChat] = useState<Msg[]>([]);
  const [chatOpen, setChatOpen] = useState(false);
  const [unread, setUnread] = useState(0);

  const name = settings.deviceName || status?.device_name || 'This PC';
  const session = status?.session ?? null;

  const toast = useCallback((t: Omit<Toast, 'id'>) => setToasts(ts => [...ts.slice(-3), { ...t, id: ++toastSeq }]), []);
  const dismiss = useCallback((id: number) => setToasts(ts => ts.filter(t => t.id !== id)), []);
  const fail = useCallback((e: unknown) => toast({ text: errText(e), tone: 'error' }), [toast]);
  const gotStatus = useCallback((s: HostStatus) => { setStatus(s); setEngineErr(''); }, []);
  const refresh = useCallback(() => hostStatus().then(gotStatus, e => setEngineErr(errText(e))), [gotStatus]);

  const onEvent = useEffectEvent((e: HostEvent) => {
    const closeOpenIncoming = (h: HistoryEntry[], end: number) => h.map(x => (x.dir === 'in' && !x.end ? { ...x, end } : x));
    switch (e.kind) {
      case 'connected': {
        const now = Date.now();
        setHistory(h => [{ id: uid(), dir: 'in' as const, name: e.name, address: e.ip, start: now }, ...closeOpenIncoming(h, now)].slice(0, 200));
        setChat([]);
        setUnread(0);
        toast({ text: `${e.name} connected to this PC`, tone: 'alarm' });
        break;
      }
      case 'disconnected':
        setHistory(h => closeOpenIncoming(h, Date.now()));
        setChatOpen(false);
        toast({ text: 'Remote session ended' });
        break;
      case 'chat':
        setChat(addMsg(false, e.text));
        if (!chatOpen) setUnread(n => n + 1);
        return;
      case 'file':
        toast({ text: `Received ${e.name} (${fmtSize(e.size)})`, action: { label: 'Show in folder', run: () => { openFolder('received').catch(fail); } } });
        return;
      case 'wrong_secrets':
        toast({
          text: `${e.count} wrong codes or passwords in the last minute`, tone: 'error',
          detail: e.passwords_paused
            ? 'Someone may be guessing. Password logins are paused for a minute; the session code still works.'
            : "Someone may be guessing. Stop sharing if you don't expect anyone.",
        });
        return;
    }
    refresh(); // every other event changed the status
  });

  // Subscribed on every screen so the "being controlled" banner and approval dialog can't be hidden by the Viewer.
  useEffect(() => {
    const un = onHostEvent(e => onEvent(e));
    un.catch(() => {}); // not running inside Tauri (plain browser dev): no events, nothing to do
    refresh(); // after subscribing, so a change in between isn't missed
    return () => { un.then(f => f(), () => {}); };
  }, [refresh]);

  const hosting = !!status?.hosting;
  useEffect(() => {
    if (!hosting) return;
    const t = setInterval(refresh, STATUS_POLL_MS);
    return () => clearInterval(t);
  }, [hosting, refresh]);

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

  useEffect(() => {
    const mq = matchMedia('(prefers-color-scheme: light)');
    const apply = () => {
      document.documentElement.dataset.theme = settings.theme === 'system' ? (mq.matches ? 'light' : 'dark') : settings.theme;
    };
    apply();
    mq.addEventListener('change', apply);
    return () => mq.removeEventListener('change', apply);
  }, [settings.theme]);

  const nav = (p: Page) => { setPrefill(null); setPage(p); };
  const goConnect = (t: Target) => { setPrefill(p => ({ t, n: (p?.n ?? 0) + 1 })); setPage('connect'); };

  // The engine checks host options even when not sharing (e.g. a too-short password) and rejects with the
  // message to show; only accepted values are saved, so the next Start sharing can't fail on them.
  const updateSettings = async (patch: Partial<Settings>) => {
    const next = { ...settings, ...patch };
    if (HOST_KEYS.some(k => k in patch)) {
      await updateHostOptions(hostOpts(next, status?.device_name));
      refresh();
    }
    if (patch.password) next.password = await seal(patch.password); // the engine took it in the clear; we keep it sealed
    setSettings(next);
  };

  const toggleSharing = () => status?.hosting
    ? stopHosting().then(refresh, fail)
    : startHosting(hostOpts(settings, status?.device_name)).then(gotStatus, fail);

  const connect = (t: Target): string | null => {
    const { kind, address } = classify(t.address), code = t.code.trim();
    if (kind === 'id') {
      if (!settings.server) return 'Connecting by ID needs a connection server. Set one in Settings, under Internet.';
    } else try { baseUrl(address); } catch {
      return address ? `"${address}" isn't a valid ID or address.` : 'Enter the ID or address of the other PC.';
    }
    if (!code) return 'Enter the session code or password shown on the other PC.';
    const label = t.name || book.find(d => d.address === address)?.name;
    setRecent(r => [{ address, name: label, lastUsed: Date.now() }, ...r.filter(x => x.address !== address)].slice(0, 8));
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
    if (d?.secret) {
      unseal(d.secret).then(code => { const err = connect({ address, code, name: d.name }); if (err) toast({ text: err, tone: 'error' }); }, fail);
    } else goConnect({ address, code: '', name: deviceLabel ?? d?.name });
  };
  const addDevice = (d: { name: string; address: string }) => {
    if (book.some(x => x.address === d.address)) return toast({ text: `${fmtId(d.address)} is already in your address book` });
    setBook(b => [...b, { id: uid(), name: d.name, address: d.address, favorite: false }]);
    toast({ text: `Saved ${d.name} to your address book`, action: { label: 'Open', run: () => nav('book') } });
  };
  const sendMsg = (text: string) => sendChat(text).then(() => {
    setChat(addMsg(true, text));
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
          onChat={() => { setChatOpen(o => !o); setUnread(0); }} />
      )}
      {target ? (
        <div className="viewer-wrap">
          <Viewer address={target.address} server={settings.server} code={target.code} label={target.name || fmtId(target.address)}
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

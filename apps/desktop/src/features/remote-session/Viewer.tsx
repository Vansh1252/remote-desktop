import { useEffect, useEffectEvent, useRef, useState, type DragEvent } from 'react';
import { APPROVAL_S, clipboardRead, clipboardWrite, errText, fitsMsg, inApp, openFolder, QUALITIES, saveScreenshot, type Perms, type Quality } from '../../lib/api';
import { fmtDuration, useNow, type ToastFn } from '../../lib/utils';
import { ChatPanel, Icon } from '../../components/ui';
import {
  adaptQuality, classify, connect, fmtId, fromNorm, linkQuality,
  type Failure, type Hello, type HostMsg, type Member, type Phase, type Session, type Stats,
} from './rtc';
import { Menu, Option } from './Menu';
import { useChat } from './Chat';
import { FilesPanel, useFiles } from './Files';
import { Keyboard } from './Keyboard';
import { NO_ZOOM, zoomBy, type Point } from './touch';
import './Viewer.css';

type Kb = { lock?: () => Promise<void>; unlock?: () => void };
const kb = (navigator as unknown as { keyboard?: Kb }).keyboard;

const MAX_RETRIES = 4, RETRY_BASE_MS = 1000; // auto-reconnect backoff: 1, 2, 4, 8 s
// offline/timeout too: a host whose internet blipped re-registers within seconds.
const TRANSIENT: Failure['kind'][] = ['network', 'unreachable', 'other', 'offline', 'timeout'];
const CLIP_POLL_MS = 1000; // cheap: clipboard_read only returns text when the clipboard changed
// Ctrl+Alt+Del can't be injected from user mode, so these are the useful system shortcuts instead.
const COMBOS = [
  { label: 'Start menu', hint: 'Win', keys: ['MetaLeft'] },
  { label: 'Switch windows', hint: 'Alt+Tab', keys: ['AltLeft', 'Tab'] },
  { label: 'Start menu, classic', hint: 'Ctrl+Esc', keys: ['ControlLeft', 'Escape'] },
  { label: 'Task Manager', hint: 'Ctrl+Shift+Esc', keys: ['ControlLeft', 'ShiftLeft', 'Escape'] },
  { label: 'Close window', hint: 'Alt+F4', keys: ['AltLeft', 'F4'] },
  { label: 'Screenshot on the other PC', hint: 'PrtSc', keys: ['PrintScreen'] },
];
// On a Mac; Session.keys turns the left Ctrl into Command.
const MAC_COMBOS = [
  { label: 'Spotlight', hint: '⌘ Space', keys: ['ControlLeft', 'Space'] },
  { label: 'Switch apps', hint: '⌘ Tab', keys: ['ControlLeft', 'Tab'] },
  { label: 'Mission Control', hint: '⌃ ↑', keys: ['ControlRight', 'ArrowUp'] },
  { label: 'Force quit', hint: '⌥ ⌘ Esc', keys: ['AltLeft', 'ControlLeft', 'Escape'] },
  { label: 'Close window', hint: '⌘ W', keys: ['ControlLeft', 'KeyW'] },
  { label: 'Screenshot on the other Mac', hint: '⇧ ⌘ 3', keys: ['ShiftLeft', 'ControlLeft', 'Digit3'] },
];
// A phone's keyboard has none of these.
const TOUCH_KEYS = [
  { label: 'Escape', hint: 'Esc', keys: ['Escape'] },
  { label: 'Next field', hint: 'Tab', keys: ['Tab'] },
  { label: 'Copy', hint: 'Ctrl+C', keys: ['ControlLeft', 'KeyC'] },
  { label: 'Paste', hint: 'Ctrl+V', keys: ['ControlLeft', 'KeyV'] },
  { label: 'Undo', hint: 'Ctrl+Z', keys: ['ControlLeft', 'KeyZ'] },
];
const touchScreen = matchMedia('(pointer: coarse)').matches;
const PERM_NAME: Record<keyof Perms, string> = { control: 'remote control', clipboard: 'clipboard sync', files: 'file transfer' };
const qualityLabel = (q: Quality) => QUALITIES.find(x => x.q === q)?.label ?? q;

function Elapsed({ since }: { since: number }) {
  const now = useNow();
  return <span className="rv-timer" title="Session length">{fmtDuration(now - since)}</span>;
}

// The pointer shapes a host may send (Windows' standard cursors), applied while you control.
const HOST_CURSORS = new Set(['default', 'text', 'pointer', 'wait', 'progress', 'crosshair', 'not-allowed', 'help', 'move',
  'ew-resize', 'ns-resize', 'nwse-resize', 'nesw-resize']);

// address: a LAN address or a device ID (bare digits); server: connection server for IDs.
// quality: 'auto' = Balanced on the LAN, Fastest by ID (internet links are often slower).
export default function Viewer(props: {
  address: string; server: string; code: string; label: string; myName: string; quality: Quality | 'auto'; toast: ToastFn; onExit: () => void;
  account?: Member; // one of our own PCs (§5.3): connect with our account login instead of `code`
}) {
  const { address, server, code, account, label, myName, toast, onExit } = props;
  const byId = classify(address).kind === 'id';
  const video = useRef<HTMLVideoElement>(null), stage = useRef<HTMLDivElement>(null), screen = useRef<HTMLDivElement>(null);
  const cursorEl = useRef<SVGSVGElement>(null), bar = useRef<HTMLDivElement>(null);

  // resume: the host's single-use token (§1) for an auto-reconnect; null = use the code.
  const [attempt, setAttempt] = useState<{ n: number; resume: string | null }>({ n: 0, resume: null });
  const [phase, setPhase] = useState<Phase>('connecting');
  const [failure, setFailure] = useState<Failure | null>(null);
  const [session, setSession] = useState<Session | null>(null);
  const [stats, setStats] = useState<Stats | null>(null);
  const [hello, setHello] = useState<Hello | null>(null);
  const [perms, setPerms] = useState<Perms | null>(null);
  const [monitor, setMonitor] = useState(0);
  const [quality, setQuality] = useState<Quality>(props.quality === 'auto' ? (byId ? 'speed' : 'balanced') : props.quality);
  const [viewOnly, setViewOnly] = useState(false);
  const [clipSync, setClipSync] = useState(true);
  const [scale, setScale] = useState<'fit' | 'original'>('fit');
  const [vsize, setVsize] = useState({ w: 0, h: 0 });
  const [open, setOpen] = useState<string | null>(null);
  const [panel, setPanel] = useState<'chat' | 'files' | null>(null);
  const [fs, setFs] = useState(false);
  const [barShown, setBarShown] = useState(true);
  const [pinned, setPinned] = useState(false);
  const [since, setSince] = useState<number | null>(null);
  const [retry, setRetry] = useState(0); // attempt number of a scheduled auto-reconnect, 0 = none
  const [dropping, setDropping] = useState(false);
  const [flash, setFlash] = useState(0);
  const [typing, setTyping] = useState(false); // the phone's keyboard is up
  const [unread, setUnread] = useState(0); // chat messages that arrived while the panel was closed

  const keyboard = useRef<HTMLTextAreaElement>(null), zoom = useRef(NO_ZOOM);
  const cur = useRef<{ x: number; y: number; v: boolean } | null>(null), dragDepth = useRef(0);
  const resume = useRef<string | null>(null), lossStreak = useRef(0);
  // Clipboard echo guard: the last host text we wrote locally, and a counter that marks reads it raced with.
  const lastClip = useRef<string | null>(null), clipGen = useRef(0);

  // Host pointer overlay: inverse of the letterbox mapping, on the same box the video fills (Fit and 1:1 alike).
  const placeCursor = () => {
    const el = cursorEl.current, scr = screen.current, v = video.current, c = cur.current;
    if (!el || !scr || !v) return;
    const p = c?.v ? fromNorm(c.x, c.y, scr.clientWidth, scr.clientHeight, v.videoWidth, v.videoHeight) : null;
    el.style.visibility = p ? 'visible' : 'hidden';
    if (p) el.style.transform = `translate(${p.x}px, ${p.y}px)`;
  };

  // Two fingers zoom the picture (touch.ts). Set directly like the cursor: it follows the fingers, no render needed.
  const pinch = (from: Point, to: Point, factor: number) => {
    const el = screen.current, box = stage.current?.getBoundingClientRect();
    if (!el || !box) return;
    const at = (p: Point) => ({ x: p.x - box.left, y: p.y - box.top });
    const z = zoom.current = zoomBy(zoom.current, at(from), at(to), factor, el.clientWidth, el.clientHeight);
    el.style.transform = z.s > 1 ? `translate(${z.x}px, ${z.y}px) scale(${z.s})` : '';
  };

  // ---- derived permissions ----
  const live = phase === 'connected' || phase === 'interrupted';
  const OLD = `${label} runs an older RemoteDesk that doesn't support this.`;
  const controlAllowed = perms?.control ?? true; // v1 hosts have no perms: input is all they do
  const controlling = !viewOnly && controlAllowed;
  const onMac = hello?.os === 'macos';
  const clipReason = !live ? 'Not connected.' : !hello ? OLD : !perms?.clipboard ? `${label} has turned off clipboard sync.` : null;
  const clipOn = clipSync && !clipReason && phase === 'connected';
  const filesReason = phase !== 'connected' ? 'Not connected.' : !hello ? OLD : !perms?.files ? `${label} has turned off file transfer.` : null;
  const chatReason = phase !== 'connected' ? 'Not connected.' : !hello ? OLD : null;

  // ---- session ----
  const onPhase = useEffectEvent((p: Phase, f: Failure | undefined, s: Session | null) => {
    setPhase(p);
    setFailure(f ?? null);
    if (p === 'connected') { setSession(s); setRetry(0); setSince(t => t ?? Date.now()); }
    if (p !== 'failed') return;
    if (f?.kind === 'auth' && attempt.resume) {
      // The host no longer knows our resume token (expired, or the session was ended there): use the code,
      // which may ask its user again.
      resume.current = null;
      setAttempt(a => ({ n: a.n + 1, resume: null }));
      return;
    }
    // Only an established session that dropped is retried, never on 401/403/429 or a host-ended session.
    setRetry(r => (since !== null && f && TRANSIENT.includes(f.kind) && r < MAX_RETRIES ? r + 1 : 0));
  });

  const onHostMsg = useEffectEvent((m: HostMsg, s: Session | null) => {
    switch (m.t) {
      case 'hello':
        setHello(m); setMonitor(m.monitor); setPerms(m.perms);
        resume.current = m.resume ?? null;
        if (m.quality !== quality) s?.send({ t: 'quality', q: quality });
        break;
      case 'perms':
        if (perms) (Object.keys(PERM_NAME) as (keyof Perms)[]).forEach(k => {
          if (perms[k] !== m.perms[k]) toast({ text: `${label} turned ${m.perms[k] ? 'on' : 'off'} ${PERM_NAME[k]}` });
        });
        setPerms(m.perms);
        break;
      case 'monitor': setMonitor(m.i); break;
      case 'cursor':
        cur.current = m; placeCursor();
        // Only names from the list: a host-supplied url() would make us fetch it.
        screen.current?.style.setProperty('--host-cursor', HOST_CURSORS.has(m.s ?? '') ? m.s! : 'default');
        break;
      case 'clip':
        // Only while this window has focus: the host must not swap what the user copied in another app
        // (paste hijack). Copy on the remote happens while focused here, so that still syncs.
        if (clipOn && document.hasFocus() && typeof m.text === 'string') {
          clipGen.current++;
          lastClip.current = m.text; // so the poll doesn't echo it back
          clipboardWrite(m.text).catch(() => {});
        }
        break;
    }
  });

  // Sustained loss: step quality down one preset (a v1 host can't change it).
  const onStats = useEffectEvent((st: Stats, s: Session | null) => {
    setStats(st);
    if (!hello) return;
    const { streak, down } = adaptQuality(lossStreak.current, st.lossPct, quality);
    lossStreak.current = streak;
    if (!down) return;
    setQuality(down);
    s?.send({ t: 'quality', q: down });
    toast({ text: `Switched to ${qualityLabel(down)}`, detail: `The link to ${label} is losing packets.` });
  });

  useEffect(() => {
    cur.current = null; placeCursor();
    let s: Session | null = null; // set right below; rtc reports 'connecting' before connect() returns
    s = connect({
      video: video.current!, stage: stage.current!, code: attempt.resume ?? code, resume: !!attempt.resume, account, name: myName,
      to: byId ? { kind: 'id', id: address, server } : { kind: 'lan', address },
      onState: (p, f) => onPhase(p, f, s),
      onStats: st => onStats(st, s),
      onPinch: pinch,
    });
    const off = s.onMessage(m => onHostMsg(m, s));
    if (!document.activeElement || document.activeElement === document.body) stage.current!.focus(); // don't steal focus from chat on reconnect
    return () => {
      off(); s.close();
      setSession(null); setStats(null); setHello(null); setPerms(null);
    };
  }, [address, byId, server, code, account, myName, attempt]);

  // ---- auto-reconnect (backoff) ----
  useEffect(() => {
    if (!retry || phase !== 'failed') return;
    const t = setTimeout(() => setAttempt(a => ({ n: a.n + 1, resume: resume.current })), RETRY_BASE_MS * 2 ** (retry - 1));
    return () => clearTimeout(t);
  }, [retry, phase]);
  // The resume token first: the session code is spent once a session it let in connected (§1). If the host no
  // longer takes the token, onPhase falls back to the code (or password).
  const reconnect = () => { setRetry(0); setAttempt(a => ({ n: a.n + 1, resume: resume.current })); };
  const retryNow = () => setAttempt(a => ({ n: a.n + 1, resume: resume.current }));
  const stopRetrying = () => setRetry(0);

  useEffect(() => { session?.setInput(controlling); }, [session, controlling]);

  const openChat = () => { setOpen(null); setPanel('chat'); setUnread(0); };
  const chat = useChat(session, panel === 'chat', text => {
    setUnread(n => n + 1);
    toast({ text: `${label}: ${text.length > 140 ? text.slice(0, 140) + '…' : text}`, action: { label: 'Reply', run: openChat } });
  });
  // A transfer rides out 'interrupted' (ICE often recovers, the channel buffers meanwhile); losing the session aborts it.
  const files = useFiles(live && hello ? session : null, !!perms?.files);
  const filesBusy = files.items.filter(x => x.status === 'queued' || x.status === 'sending' || x.status === 'saving').length;

  // ---- clipboard sync: push local changes; host changes are written in onHostMsg ----
  // Read only while this window has focus, so the host gets what you copied to paste there (the latest copy,
  // when you come back), not a live feed of everything you copy in other apps while the session sits open.
  useEffect(() => {
    if (!clipOn || !session || !inApp) return; // a browser asks the user on every read: see pasteHere
    let stop = false, busy = false, since: number | null = null; // null: the first read is the baseline, never pushed
    const same = (a: string, b: string) => a.replace(/\r\n/g, '\n') === b.replace(/\r\n/g, '\n');
    const tick = async () => {
      if (busy || !document.hasFocus()) return;
      busy = true;
      const gen = clipGen.current;
      try {
        const { seq, text } = await clipboardRead(since);
        if (stop || gen !== clipGen.current) return; // host text landed mid-read: re-read from the old seq
        const baseline = since === null;
        since = seq;
        if (baseline || text === null || (lastClip.current !== null && same(text, lastClip.current))) return;
        const m = { t: 'clip', text };
        if (!fitsMsg(m)) return toast({ text: 'Clipboard not synced', detail: 'The copied text is too large to send.', tone: 'error' });
        lastClip.current = text;
        session.send(m);
      } catch { /* clipboard busy, or not running inside Tauri */ } finally { busy = false; }
    };
    tick();
    const id = setInterval(tick, CLIP_POLL_MS);
    return () => { stop = true; clearInterval(id); };
  }, [clipOn, session, toast]);

  // In a browser: send what this device copied and paste it there. Only from a click, or the browser refuses.
  const pasteHere = async () => {
    try {
      const text = await navigator.clipboard.readText();
      if (!text) return toast({ text: 'Nothing to paste', detail: 'Copy some text on this device first.' });
      const m = { t: 'clip', text };
      if (!fitsMsg(m)) return toast({ text: 'Not pasted', detail: 'The copied text is too large to send.', tone: 'error' });
      lastClip.current = text;
      session?.send(m);
      session?.keys(['ControlLeft', 'KeyV']);
    } catch { toast({ text: "Couldn't read this device's clipboard", detail: 'Allow it when the browser asks.', tone: 'error' }); }
  };

  // ---- video geometry ----
  useEffect(() => {
    const v = video.current!;
    const onResize = () => { setVsize({ w: v.videoWidth, h: v.videoHeight }); placeCursor(); };
    v.addEventListener('resize', onResize);
    // A turned phone: the same zoom, back within the new edges.
    const ro = new ResizeObserver(() => { placeCursor(); pinch({ x: 0, y: 0 }, { x: 0, y: 0 }, 1); });
    ro.observe(screen.current!);
    return () => { v.removeEventListener('resize', onResize); ro.disconnect(); };
  }, []);

  // ---- fullscreen + keyboard lock ----
  useEffect(() => {
    const onFs = () => {
      setFs(!!document.fullscreenElement);
      setBarShown(true);
      if (!document.fullscreenElement) kb?.unlock?.();
    };
    document.addEventListener('fullscreenchange', onFs);
    return () => {
      document.removeEventListener('fullscreenchange', onFs);
      if (document.fullscreenElement) document.exitFullscreen().catch(() => {});
    };
  }, []);
  const toggleFullscreen = async () => {
    if (document.fullscreenElement) return document.exitFullscreen();
    try {
      await document.documentElement.requestFullscreen();
      stage.current?.focus();
      await kb?.lock?.();
    } catch (err) { console.warn('fullscreen/keyboard lock:', err); }
  };

  const toggleKeyboard = () => {
    if (typing) keyboard.current?.blur();
    else keyboard.current?.focus({ preventScroll: true }); // in the click itself: iOS only opens the keyboard then
  };

  // ---- menus: one open at a time; outside click / Escape closes ----
  useEffect(() => {
    if (!open) return;
    const onDown = (e: PointerEvent) => { if (!(e.target instanceof Element && e.target.closest('.rv-menu'))) setOpen(null); };
    const onEsc = (e: KeyboardEvent) => { if (e.key === 'Escape') { setOpen(null); stage.current?.focus({ preventScroll: true }); } };
    document.addEventListener('pointerdown', onDown, true);
    window.addEventListener('keydown', onEsc);
    return () => { document.removeEventListener('pointerdown', onDown, true); window.removeEventListener('keydown', onEsc); };
  }, [open]);
  const pick = (fn: () => void) => { fn(); setOpen(null); stage.current?.focus({ preventScroll: true }); };
  const closePanel = () => { setPanel(null); stage.current?.focus({ preventScroll: true }); };
  const togglePanel = (p: 'chat' | 'files') => {
    if (panel === p) return closePanel();
    if (p === 'chat') return openChat();
    setOpen(null);
    setPanel(p);
  };

  // ---- screenshot: current frame at native resolution ----
  const shoot = async () => {
    const v = video.current;
    if (!v?.videoWidth) return;
    const c = document.createElement('canvas');
    c.width = v.videoWidth; c.height = v.videoHeight;
    c.getContext('2d')!.drawImage(v, 0, 0);
    setFlash(f => f + 1);
    try {
      // toBlob encodes off the main thread; the bytes go to Rust as the raw invoke body.
      const png = await new Promise<Blob | null>(res => c.toBlob(res, 'image/png'));
      if (!png) throw new Error('The frame could not be encoded.');
      const path = await saveScreenshot(new Uint8Array(await png.arrayBuffer()));
      toast({ text: 'Screenshot saved', detail: path, action: inApp ? { label: 'Open folder', run: () => { openFolder('screenshots').catch(e => toast({ text: errText(e), tone: 'error' })); } } : undefined });
    } catch (e) { toast({ text: "Couldn't save the screenshot", detail: errText(e), tone: 'error' }); }
  };

  // ---- drag & drop files onto the screen ----
  const hasFiles = (e: DragEvent) => e.dataTransfer.types.includes('Files');
  const drop = {
    onDragEnter: (e: DragEvent) => { if (!hasFiles(e)) return; e.preventDefault(); dragDepth.current++; setDropping(true); },
    onDragOver: (e: DragEvent) => { if (!hasFiles(e)) return; e.preventDefault(); e.dataTransfer.dropEffect = filesReason ? 'none' : 'copy'; },
    onDragLeave: () => { if (--dragDepth.current <= 0) { dragDepth.current = 0; setDropping(false); } },
    onDrop: (e: DragEvent) => {
      if (!hasFiles(e)) return;
      e.preventDefault();
      dragDepth.current = 0; setDropping(false);
      if (filesReason) return toast({ text: "Can't send files", detail: filesReason, tone: 'error' });
      files.add(Array.from(e.dataTransfer.files));
      setPanel('files');
    },
  };

  // ---- status ----
  const q = phase === 'connected' && stats ? linkQuality(stats) : null;
  const dot = phase === 'connected' ? (q ?? 'good') : phase === 'failed' ? 'down' : 'pending';
  const route = stats?.route === 'relayed' ? 'Relayed' : stats?.route === 'direct' ? 'Direct' : '';
  const dotTitle = q && stats
    ? `Connection ${q}${stats.rtt != null ? `, ${stats.rtt} ms` : ''}, ${stats.lossPct.toFixed(1)}% packet loss${route ? `, ${route.toLowerCase()}` : ''}`
    : phase === 'interrupted' ? 'Connection interrupted' : phase === 'failed' ? 'Not connected' : 'Connecting';
  const barVisible = !fs || pinned || barShown || open !== null;

  const failText = (f: Failure | null): [string, string] => {
    switch (f?.kind) {
      case 'auth': return account
        ? ['Not signed in to your account', `${label} isn't signed in to your account anymore, or this device was locked out of it. Log in again, or connect with its session code.`]
        : ['Wrong code or password', `Check the session code or password for ${label}. A session code works once: ${label} shows a new one after each session. Both PCs need the same RemoteDesk version.`];
      case 'intercepted': return ['Connection not trusted', `The reply didn't prove it came from ${label}: something between the two PCs may be intercepting it, or ${label} runs an older RemoteDesk. Not connected.`];
      case 'declined': return [`${label} didn't accept`, `The request was declined, or nobody answered within ${APPROVAL_S} seconds.`];
      case 'locked': return ['Too many wrong attempts', `${label} is blocking new attempts from this device for a minute. Try again after that.`];
      case 'unreachable': return byId
        ? ["Can't reach the connection server", inApp ? `Check this PC's internet connection and the server set in Settings (${server}).` : "Check this device's internet connection."]
        : [`Can't reach ${label}`, `Make sure it's sharing and on the same network as this PC (${address}).`];
      case 'offline': return ["That device isn't online", `Make sure ${label} is sharing and connected to the internet, and check the ID.`];
      case 'timeout': return [`${label} didn't answer`, 'It is registered but sent no reply in time. Try again.'];
      case 'network': return since !== null
        ? ['Connection lost', `The network link to ${label} dropped.`]
        : [`Couldn't connect to ${label}`, 'The request was accepted, but no video link could be set up. A firewall may be blocking it.'];
      case 'ended': return ['Session ended', `${label} ended the session, or another device connected to it.`];
      default: return [`Couldn't connect to ${label}`, f?.detail ?? ''];
    }
  };

  const cover = () => {
    if (retry && phase !== 'waiting') return (
      <div className="rv-cover-card">
        <span className="rv-spinner" aria-hidden="true" />
        <p className="rv-cover-title">Connection lost</p>
        <p className="rv-cover-body">Reconnecting to {label}, attempt {retry} of {MAX_RETRIES}…</p>
        <div className="rv-cover-actions">
          {phase === 'failed' && <button type="button" className="rv-btn rv-btn-primary" onClick={retryNow}>Reconnect now</button>}
          <button type="button" className="rv-btn" onClick={stopRetrying}>Stop</button>
        </div>
      </div>
    );
    if (phase === 'connecting' || phase === 'waiting') return (
      <div className="rv-cover-card">
        <span className="rv-spinner" aria-hidden="true" />
        <p className="rv-cover-title">{phase === 'waiting' ? `Waiting for ${label} to accept…` : `Connecting to ${label}…`}</p>
        <p className="rv-cover-body">{phase === 'waiting'
          ? `They see a request from ${myName || 'this device'}. It expires after ${APPROVAL_S} seconds.`
          : fmtId(address)}</p>
        <div className="rv-cover-actions"><button type="button" className="rv-btn" onClick={onExit}>Cancel</button></div>
      </div>
    );
    const [title, body] = failText(failure);
    const terminal = failure?.kind === 'auth';
    return (
      <div className="rv-cover-card">
        <p className="rv-cover-title">{title}</p>
        {body && <p className="rv-cover-body">{body}</p>}
        <div className="rv-cover-actions">
          <button type="button" className={`rv-btn${terminal ? '' : ' rv-btn-primary'}`} onClick={reconnect}>Reconnect</button>
          <button type="button" className={`rv-btn${terminal ? ' rv-btn-primary' : ''}`} onClick={onExit}>Back</button>
        </div>
      </div>
    );
  };

  const qLabel = qualityLabel(quality);
  const fmtRate = (k: number) => (k >= 1000 ? `${(k / 1000).toFixed(1)} Mbps` : `${k} kbps`);

  return (
    <div
      className={`rv${fs ? ' is-fs' : ''}${barVisible ? '' : ' bar-hidden'}`}
      onMouseMove={fs ? e => {
        const b = bar.current?.getBoundingClientRect();
        const show = e.clientY < 8 || (barShown && !!b && e.clientY < b.bottom + 24);
        if (show !== barShown) setBarShown(show); // only on change: this fires on every mouse move
      } : undefined}
    >
      <div className="rv-bar rv-local" ref={bar}>
        <div className="rv-who" title={fmtId(address)}>
          <span className={`rv-dot is-${dot}`} title={dotTitle} role="img" aria-label={dotTitle} />
          <span className="rv-name">{label}</span>
          {since && live && <Elapsed since={since} />}
        </div>

        <div className="rv-tools" role="toolbar" aria-label="Session tools">
          <Menu id="display" open={open} setOpen={setOpen} icon="monitor" label="Display" align="start">
            <h3 className="rv-pop-head">Show display</h3>
            {hello?.monitors?.length
              ? hello.monitors.map(m => (
                <Option key={m.i} on={m.i === monitor} label={m.name || `Display ${m.i + 1}`}
                  hint={`${m.w}×${m.h}${m.primary ? ', main display' : ''}`}
                  disabled={!live} onPick={() => pick(() => { if (m.i !== monitor) session?.send({ t: 'monitor', i: m.i }); })} />
              ))
              : <p className="rv-note">{hello ? 'Only one display is available.' : live ? OLD : 'Not connected.'}</p>}
            <h3 className="rv-pop-head">Size</h3>
            {touchScreen ? <p className="rv-note">Pinch to zoom. Tap to click, hold to right-click, drag with two fingers to scroll.</p> : (
              <>
                <Option on={scale === 'fit'} label="Fit to window" onPick={() => pick(() => setScale('fit'))} />
                <Option on={scale === 'original'} label="Original size" hint="1:1 pixels, scroll to pan" onPick={() => pick(() => setScale('original'))} />
              </>
            )}
          </Menu>

          <Menu id="quality" open={open} setOpen={setOpen} icon="gauge" label="Quality" value={qLabel} title={`Quality: ${qLabel}`}>
            {QUALITIES.map(x => (
              <Option key={x.q} on={x.q === quality} label={x.label} hint={x.hint} disabled={!hello || !live}
                onPick={() => pick(() => { setQuality(x.q); session?.send({ t: 'quality', q: x.q }); })} />
            ))}
            {live && !hello && <p className="rv-note">{OLD}</p>}
          </Menu>

          <Menu id="input" open={open} setOpen={setOpen} icon={controlling ? 'mouse' : 'eye'} label="Input"
            value={controlling ? 'Control' : 'View only'} accent={!controlling} title={controlling ? 'Input: you are in control' : 'Input: view only'}>
            <Option on={controlling} label="Control" hint="Your mouse and keyboard work on the other PC"
              disabled={!controlAllowed} onPick={() => pick(() => setViewOnly(false))} />
            <Option on={!controlling} label="View only" hint="Watch without sending any input" onPick={() => pick(() => setViewOnly(true))} />
            {!controlAllowed && <p className="rv-note">{label} has turned off remote control. You can still watch.</p>}
          </Menu>

          {touchScreen && (
            <button type="button" className={`rv-tool${typing ? ' is-open' : ''}`} aria-pressed={typing} disabled={!controlling || !live || !hello?.text}
              onMouseDown={e => e.preventDefault()} onClick={toggleKeyboard} title={hello && !hello.text ? OLD : 'Type on the other PC'} aria-label="Keyboard">
              <Icon name="type" /><span className="rv-tool-label">Type</span>
            </button>
          )}

          <Menu id="keys" open={open} setOpen={setOpen} icon="keyboard" label="Keys">
            {!inApp && (
              <button type="button" className="rv-opt" disabled={!controlling || !!clipReason} onClick={() => { setOpen(null); void pasteHere(); }}>
                <span className="rv-opt-text"><span>Paste from this device</span></span>
              </button>
            )}
            {[...(touchScreen ? TOUCH_KEYS : []), ...(onMac ? MAC_COMBOS : COMBOS)].map(c => (
              <button key={c.hint} type="button" className="rv-opt" disabled={!controlling || !live} onClick={() => pick(() => session?.keys(c.keys))}>
                <span className="rv-opt-text"><span>{c.label}</span></span>
                <kbd>{onMac ? c.hint.replace('Ctrl+', '⌘ ') : c.hint}</kbd>
              </button>
            ))}
            <p className="rv-note">{!controlling
              ? 'Switch Input to Control to send keys.'
              : onMac
                ? 'From a PC keyboard, the left Ctrl is ⌘ (Ctrl+C copies) and the right Ctrl is ⌃.'
                : 'Ctrl+Alt+Del can’t be sent from an app. Use Task Manager instead.'}</p>
          </Menu>

          <button type="button" className={`rv-tool${clipOn ? ' is-on' : ''}`} aria-pressed={clipSync && !clipReason}
            disabled={!!clipReason} onClick={() => setClipSync(v => !v)}
            title={clipReason ?? (!clipSync ? 'Clipboard sync is off' : inApp ? 'Clipboard sync is on. Copied text moves both ways.'
              : 'Text copied on the other PC is copied here too. For the other way, see Keys.')}>
            <Icon name="clipboard" /><span className="rv-tool-label">Clipboard</span>
          </button>

          <button type="button" className={`rv-tool${panel === 'chat' ? ' is-open' : ''}`} aria-pressed={panel === 'chat'}
            onClick={() => togglePanel('chat')} title="Chat" aria-label={unread ? `Chat, ${unread} unread` : 'Chat'}>
            <Icon name="chat" /><span className="rv-tool-label">Chat</span>
            {unread > 0 && <span className="rv-badge" aria-hidden="true">{unread}</span>}
          </button>

          <button type="button" className={`rv-tool${panel === 'files' ? ' is-open' : ''}`} aria-pressed={panel === 'files'}
            onClick={() => togglePanel('files')} title={filesReason ?? 'Send files'}>
            <Icon name="upload" /><span className="rv-tool-label">Files</span>
            {filesBusy > 0 && <span className="rv-badge">{filesBusy}</span>}
          </button>

          <button type="button" className="rv-tool" onClick={shoot} disabled={!live || !vsize.w} title="Save a screenshot">
            <Icon name="camera" /><span className="rv-tool-label">Screenshot</span>
          </button>

          <Menu id="stats" open={open} setOpen={setOpen} icon="activity" label="Stats" align="end">
            {stats && live ? (
              <dl className="rv-stats">
                <dt>Link</dt><dd className={`is-${q ?? 'pending'}`}>{q ? q[0].toUpperCase() + q.slice(1) : 'Interrupted'}</dd>
                <dt>Frame rate</dt><dd>{stats.fps} fps</dd>
                <dt>Resolution</dt><dd>{stats.width}×{stats.height}</dd>
                <dt>Bitrate</dt><dd>{fmtRate(stats.kbps)}</dd>
                <dt>Round trip</dt><dd>{stats.rtt != null ? `${stats.rtt} ms` : 'Unknown'}</dd>
                <dt>Packets lost</dt><dd>{stats.lost} total, {stats.lossPct.toFixed(1)}% now</dd>
                <dt>Route</dt><dd>{route || 'Unknown'}</dd>
                <dt>Decode</dt><dd>{stats.decodeMs} ms a frame</dd>
                <dt>Jitter buffer</dt><dd>{stats.jitterMs} ms</dd>
                <dt>Dropped frames</dt><dd>{stats.dropped}</dd>
                <dt>Keyframe requests</dt><dd>{stats.plis}</dd>
              </dl>
            ) : <p className="rv-note">Statistics appear once connected.</p>}
          </Menu>
        </div>

        <div className="rv-end">
          {fs && (
            <button type="button" className={`rv-tool rv-tool-icon${pinned ? ' is-on' : ''}`} aria-pressed={pinned}
              onClick={() => setPinned(v => !v)} title={pinned ? 'Unpin toolbar' : 'Keep toolbar visible'}>
              <Icon name="pin" />
            </button>
          )}
          {document.fullscreenEnabled && ( // not on iPhones
            <button type="button" className="rv-tool rv-tool-icon" onClick={toggleFullscreen} title={fs ? 'Exit fullscreen' : 'Fullscreen'}>
              <Icon name={fs ? 'shrink' : 'expand'} />
            </button>
          )}
          <button type="button" className="rv-tool rv-tool-icon" onClick={reconnect} title="Reconnect">
            <Icon name="refresh" />
          </button>
          <button type="button" className="rv-btn rv-btn-end" onClick={onExit}>
            <Icon name="power" size={16} /> Disconnect
          </button>
        </div>
      </div>
      {fs && !barVisible && <button type="button" className="rv-notch rv-local" onClick={() => setBarShown(true)} aria-label="Show toolbar" />}

      <div className="rv-body" {...drop}>
        <div className="rv-view">
          {touchScreen && <Keyboard ref={keyboard} session={session} onOpen={setTyping} />}
          <div className={`rv-stage${scale === 'original' ? ' is-original' : ''}`} ref={stage} tabIndex={0} aria-label={`Screen of ${label}`}
            onPointerDown={e => { if (fs && e.pointerType === 'touch') setBarShown(false); }}>
            <div className={`rv-screen${controlling ? ' is-control' : ''}`} ref={screen}
              style={scale === 'original' && vsize.w ? { width: vsize.w / devicePixelRatio, height: vsize.h / devicePixelRatio } : undefined}>
              <video ref={video} autoPlay muted playsInline />
              <svg ref={cursorEl} className="rv-cursor" width="16" height="22" viewBox="0 0 16 22" aria-hidden="true">
                <path d="M1 1v16.5l4.4-4.2 2.9 6.6 2.6-1.1-2.8-6.5H14z" />
              </svg>
            </div>
          </div>

          {!live && <div className={`rv-cover${since ? ' is-dim' : ''}`} role="status">{cover()}</div>}
          {phase === 'interrupted' && <div className="rv-banner" role="status"><span className="rv-spinner" aria-hidden="true" />Connection interrupted. Trying to recover…</div>}
          {dropping && (
            <div className={`rv-drop${filesReason ? ' is-blocked' : ''}`}>
              <p>{filesReason ?? `Drop to send to ${label}`}</p>
            </div>
          )}
          {flash > 0 && <div key={flash} className="rv-flash" aria-hidden="true" />}
        </div>

        {panel === 'chat' && (
          <ChatPanel className="rv-panel rv-local" peer={label} msgs={chat.msgs} onSend={chat.send} disabled={chatReason} onClose={closePanel} />
        )}
        {panel === 'files' && (
          <FilesPanel label={label} items={files.items} disabled={filesReason} add={files.add}
            cancel={files.cancel} retry={files.retry} clear={files.clear} onClose={closePanel} />
        )}
      </div>
    </div>
  );
}

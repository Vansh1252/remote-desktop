import { useCallback, useEffect, useRef, useState, type DragEvent } from 'react';
import { clipboardRead, clipboardWrite, errText, openFolder, saveScreenshot, type Perms, type Quality } from './api';
import { classify, connect, fmtId, fromNorm, linkQuality, type Failure, type Hello, type Phase, type Session, type Stats } from './rtc';
import { Icon, Menu, Option, utf8Len } from './viewer/ui';
import { ChatPanel, useChat } from './viewer/Chat';
import { FilesPanel, useFiles } from './viewer/Files';
import './Viewer.css';

type Kb = { lock?: () => Promise<void>; unlock?: () => void };
const kb = (navigator as unknown as { keyboard?: Kb }).keyboard;

const MAX_RETRIES = 4, CLIP_MAX = 200 * 1024; // PROTOCOL §3: data-channel messages max 256 KB
const QUALITY: { q: Quality; label: string; hint: string }[] = [
  { q: 'quality', label: 'Best quality', hint: '12 Mbps, 30 fps. Sharpest text.' },
  { q: 'balanced', label: 'Balanced', hint: '6 Mbps, 30 fps' },
  { q: 'speed', label: 'Fastest', hint: '2.5 Mbps, 20 fps. For slow networks.' },
];
// Ctrl+Alt+Del can't be injected from user mode, so these are the useful system shortcuts instead.
const COMBOS = [
  { label: 'Start menu', hint: 'Win', keys: ['MetaLeft'] },
  { label: 'Switch windows', hint: 'Alt+Tab', keys: ['AltLeft', 'Tab'] },
  { label: 'Start menu, classic', hint: 'Ctrl+Esc', keys: ['ControlLeft', 'Escape'] },
  { label: 'Task Manager', hint: 'Ctrl+Shift+Esc', keys: ['ControlLeft', 'ShiftLeft', 'Escape'] },
  { label: 'Close window', hint: 'Alt+F4', keys: ['AltLeft', 'F4'] },
  { label: 'Screenshot on the other PC', hint: 'PrtSc', keys: ['PrintScreen'] },
];
const PERM_NAME: Record<keyof Perms, string> = { control: 'remote control', clipboard: 'clipboard sync', files: 'file transfer' };

type Toast = { id: number; text: string; detail?: string; action?: { label: string; run: () => void }; error?: boolean };

function Elapsed({ since }: { since: number }) {
  const [, tick] = useState(0);
  useEffect(() => { const t = setInterval(() => tick(n => n + 1), 1000); return () => clearInterval(t); }, []);
  const s = Math.max(0, Math.floor((Date.now() - since) / 1000)), p = (n: number) => String(n).padStart(2, '0');
  const h = Math.floor(s / 3600), m = Math.floor(s / 60) % 60;
  return <span className="rv-timer" title="Session length">{h ? `${h}:${p(m)}` : m}:{p(s % 60)}</span>;
}

// address: a LAN address or a device ID (bare digits); server: connection server for IDs.
export default function Viewer(props: {
  address: string; server: string; code: string; label: string; myName: string; quality: Quality; onExit: () => void;
}) {
  const { address, server, code, label, myName, onExit } = props;
  const byId = classify(address).kind === 'id';
  const video = useRef<HTMLVideoElement>(null), stage = useRef<HTMLDivElement>(null), screen = useRef<HTMLDivElement>(null);
  const cursorEl = useRef<SVGSVGElement>(null), bar = useRef<HTMLDivElement>(null);

  const [attempt, setAttempt] = useState(0);
  const [phase, setPhase] = useState<Phase>('connecting');
  const [failure, setFailure] = useState<Failure | null>(null);
  const [session, setSession] = useState<Session | null>(null);
  const [stats, setStats] = useState<Stats | null>(null);
  const [hello, setHello] = useState<Hello | null>(null);
  const [perms, setPerms] = useState<Perms | null>(null);
  const [monitor, setMonitor] = useState(0);
  const [quality, setQuality] = useState<Quality>(props.quality);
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
  const [toasts, setToasts] = useState<Toast[]>([]);
  const [dropping, setDropping] = useState(false);
  const [flash, setFlash] = useState(0);

  // Read from the data-channel handler, which outlives renders.
  const qualityRef = useRef(quality), permsRef = useRef<Perms | null>(null), clipOnRef = useRef(false);
  const lastClip = useRef<string | null>(null), clipGen = useRef(0), cur = useRef<{ x: number; y: number; v: boolean } | null>(null);
  const ever = useRef(false), retries = useRef(0), retryTimer = useRef(0), dragDepth = useRef(0), toastId = useRef(0);
  qualityRef.current = quality;

  const toast = useCallback((t: Omit<Toast, 'id'>) => {
    const id = ++toastId.current;
    setToasts(xs => [...xs.slice(-2), { ...t, id }]);
    setTimeout(() => setToasts(xs => xs.filter(x => x.id !== id)), t.action ? 9000 : 5000);
  }, []);

  // Host pointer overlay: inverse of the letterbox mapping, on the same box the video fills (Fit and 1:1 alike).
  const placeCursor = () => {
    const el = cursorEl.current, scr = screen.current, v = video.current, c = cur.current;
    if (!el || !scr || !v) return;
    const p = c?.v ? fromNorm(c.x, c.y, scr.clientWidth, scr.clientHeight, v.videoWidth, v.videoHeight) : null;
    el.style.visibility = p ? 'visible' : 'hidden';
    if (p) el.style.transform = `translate(${p.x}px, ${p.y}px)`;
  };

  const applyPerms = (p: Perms, announce: boolean) => {
    const prev = permsRef.current;
    permsRef.current = p;
    setPerms(p);
    if (announce && prev) (Object.keys(PERM_NAME) as (keyof Perms)[]).forEach(k => {
      if (prev[k] !== p[k]) toast({ text: `${label} turned ${p[k] ? 'on' : 'off'} ${PERM_NAME[k]}` });
    });
  };

  // ---- session ----
  useEffect(() => {
    setStats(null); setHello(null); setPerms(null); permsRef.current = null; cur.current = null; placeCursor();
    const s = connect({
      video: video.current!, stage: stage.current!, code, name: myName,
      to: byId ? { kind: 'id', id: address, server } : { kind: 'lan', address },
      onState: (p, f) => { setPhase(p); setFailure(f ?? null); },
      onStats: setStats,
    });
    const off = s.onMessage(m => {
      switch (m.t) {
        case 'hello':
          setHello(m); setMonitor(m.monitor); applyPerms(m.perms, false);
          if (m.quality !== qualityRef.current) s.send({ t: 'quality', q: qualityRef.current });
          break;
        case 'perms': applyPerms(m.perms, true); break;
        case 'monitor': setMonitor(m.i); break;
        case 'cursor': cur.current = m; placeCursor(); break;
        case 'clip':
          if (clipOnRef.current && typeof m.text === 'string') {
            clipGen.current++;
            lastClip.current = m.text; // so the poll doesn't echo it back
            clipboardWrite(m.text).catch(() => {});
          }
          break;
      }
    });
    setSession(s);
    if (!document.activeElement || document.activeElement === document.body) stage.current!.focus(); // don't steal focus from chat on reconnect
    return () => { off(); s.close(); setSession(null); };
  }, [address, byId, server, code, myName, attempt]);

  // ---- auto-reconnect an established session that dropped (never on 401/403/429 or a host-ended session) ----
  useEffect(() => {
    if (phase === 'connected') { ever.current = true; retries.current = 0; setRetry(0); setSince(t => t ?? Date.now()); return; }
    if (phase !== 'failed') return;
    // offline/timeout too: a host whose internet blipped re-registers within seconds.
    const transient = ['network', 'unreachable', 'other', 'offline', 'timeout'].includes(failure?.kind ?? '');
    if (!transient || !ever.current || retries.current >= MAX_RETRIES) { setRetry(0); return; }
    const n = retries.current + 1;
    setRetry(n); // stays set through the next attempt's connecting phase so the cover doesn't flicker
    retryTimer.current = window.setTimeout(() => { retries.current = n; setAttempt(a => a + 1); }, 1000 * 2 ** (n - 1));
    return () => clearTimeout(retryTimer.current);
  }, [phase, failure]);
  const reconnect = () => { clearTimeout(retryTimer.current); retries.current = 0; setRetry(0); setAttempt(a => a + 1); };
  const stopRetrying = () => { clearTimeout(retryTimer.current); retries.current = MAX_RETRIES; setRetry(0); };

  // ---- derived permissions ----
  const live = phase === 'connected' || phase === 'interrupted';
  const OLD = `${label} runs an older RemoteDesk that doesn't support this.`;
  const controlAllowed = perms?.control ?? true; // v1 hosts have no perms: input is all they do
  const controlling = !viewOnly && controlAllowed;
  const clipReason = !live ? 'Not connected.' : !hello ? OLD : !perms?.clipboard ? `${label} has turned off clipboard sync.` : null;
  const clipOn = clipSync && !clipReason && phase === 'connected';
  const filesReason = phase !== 'connected' ? 'Not connected.' : !hello ? OLD : !perms?.files ? `${label} has turned off file transfer.` : null;
  const chatReason = phase !== 'connected' ? 'Not connected.' : !hello ? OLD : null;
  clipOnRef.current = clipOn;

  useEffect(() => { session?.setInput(controlling); }, [session, controlling]);

  const chat = useChat(session, panel === 'chat', text =>
    toast({ text: `${label}: ${text.length > 140 ? text.slice(0, 140) + '…' : text}`, action: { label: 'Reply', run: () => setPanel('chat') } }));
  const files = useFiles(filesReason ? null : session);
  const filesBusy = files.items.filter(x => x.status === 'queued' || x.status === 'sending' || x.status === 'saving').length;

  // ---- clipboard sync: poll local text, push changes; host changes are written in the message handler ----
  useEffect(() => {
    if (!clipOn || !session) return;
    let stop = false, busy = false;
    lastClip.current = null; // first read is the baseline: don't push whatever was copied before connecting
    const same = (a: string, b: string) => a.replace(/\r\n/g, '\n') === b.replace(/\r\n/g, '\n');
    const tick = async () => {
      if (busy) return;
      busy = true;
      const gen = clipGen.current;
      try {
        const t = await clipboardRead();
        if (stop || gen !== clipGen.current) return; // host text landed mid-read: this value is stale
        if (lastClip.current === null) lastClip.current = t;
        else if (t && !same(t, lastClip.current)) {
          lastClip.current = t;
          if (utf8Len(t) > CLIP_MAX) toast({ text: 'Clipboard not synced', detail: 'The copied text is over 200 KB.' });
          else session.send({ t: 'clip', text: t });
        }
      } catch { /* clipboard busy, or not running inside Tauri */ } finally { busy = false; }
    };
    tick();
    const id = setInterval(tick, 1000);
    return () => { stop = true; clearInterval(id); };
  }, [clipOn, session, toast]);

  // ---- video geometry ----
  useEffect(() => {
    const v = video.current!;
    const onResize = () => { setVsize({ w: v.videoWidth, h: v.videoHeight }); placeCursor(); };
    v.addEventListener('resize', onResize);
    const ro = new ResizeObserver(placeCursor);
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

  // ---- menus: one open at a time; outside click / Escape closes ----
  useEffect(() => {
    if (!open) return;
    const onDown = (e: PointerEvent) => { if (!(e.target instanceof Element && e.target.closest('.rv-menu'))) setOpen(null); };
    const onEsc = (e: KeyboardEvent) => { if (e.key === 'Escape') { setOpen(null); stage.current?.focus({ preventScroll: true }); } };
    document.addEventListener('pointerdown', onDown, true);
    window.addEventListener('keydown', onEsc);
    return () => { document.removeEventListener('pointerdown', onDown, true); window.removeEventListener('keydown', onEsc); };
  }, [open]);
  const pick = (fn: () => void) => () => { fn(); setOpen(null); stage.current?.focus({ preventScroll: true }); };
  const togglePanel = (p: 'chat' | 'files') => {
    setOpen(null);
    setPanel(x => (x === p ? null : p));
    if (panel === p) stage.current?.focus({ preventScroll: true });
  };
  const closePanel = () => { setPanel(null); stage.current?.focus({ preventScroll: true }); };

  // ---- screenshot: current frame at native resolution ----
  const shoot = async () => {
    const v = video.current;
    if (!v?.videoWidth) return;
    const c = document.createElement('canvas');
    c.width = v.videoWidth; c.height = v.videoHeight;
    c.getContext('2d')!.drawImage(v, 0, 0);
    setFlash(f => f + 1);
    try {
      const path = await saveScreenshot(c.toDataURL('image/png').split(',')[1]);
      toast({ text: 'Screenshot saved', detail: path, action: { label: 'Open folder', run: () => { openFolder('screenshots').catch(e => toast({ text: errText(e), error: true })); } } });
    } catch (e) { toast({ text: "Couldn't save the screenshot", detail: errText(e), error: true }); }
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
      if (filesReason) return toast({ text: "Can't send files", detail: filesReason, error: true });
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
      case 'auth': return ['Wrong code or password', `Check the session code shown on ${label} and connect again.`];
      case 'declined': return [`${label} didn't accept`, 'The request was declined, or nobody answered within 30 seconds.'];
      case 'locked': return ['Too many wrong attempts', `${label} is blocking new attempts from this PC for a minute. Try again after that.`];
      case 'unreachable': return byId
        ? ["Can't reach the connection server", `Check this PC's internet connection and the server set in Settings (${server}).`]
        : [`Can't reach ${label}`, `Make sure it's sharing and on the same network as this PC (${address}).`];
      case 'offline': return ["That device isn't online", `Make sure ${label} is sharing and connected to the internet, and check the ID.`];
      case 'timeout': return [`${label} didn't answer`, 'It is registered but sent no reply in time. Try again.'];
      case 'network': return ever.current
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
          {phase === 'failed' && <button type="button" className="rv-btn rv-btn-primary" onClick={reconnect}>Reconnect now</button>}
          <button type="button" className="rv-btn" onClick={stopRetrying}>Stop</button>
        </div>
      </div>
    );
    if (phase === 'connecting' || phase === 'waiting') return (
      <div className="rv-cover-card">
        <span className="rv-spinner" aria-hidden="true" />
        <p className="rv-cover-title">{phase === 'waiting' ? `Waiting for ${label} to accept…` : `Connecting to ${label}…`}</p>
        <p className="rv-cover-body">{phase === 'waiting'
          ? `They see a request from ${myName || 'this PC'}. It expires after 30 seconds.`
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

  const qLabel = QUALITY.find(x => x.q === quality)?.label ?? quality;
  const fmtRate = (k: number) => (k >= 1000 ? `${(k / 1000).toFixed(1)} Mbps` : `${k} kbps`);

  return (
    <div
      className={`rv${fs ? ' is-fs' : ''}${barVisible ? '' : ' bar-hidden'}`}
      onMouseMove={fs ? e => {
        const b = bar.current?.getBoundingClientRect();
        setBarShown(e.clientY < 8 || (barShown && !!b && e.clientY < b.bottom + 24));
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
                  disabled={!live} onPick={pick(() => { if (m.i !== monitor) session?.send({ t: 'monitor', i: m.i }); })} />
              ))
              : <p className="rv-note">{hello ? 'Only one display is available.' : live ? OLD : 'Not connected.'}</p>}
            <h3 className="rv-pop-head">Size</h3>
            <Option on={scale === 'fit'} label="Fit to window" onPick={pick(() => setScale('fit'))} />
            <Option on={scale === 'original'} label="Original size" hint="1:1 pixels, scroll to pan" onPick={pick(() => setScale('original'))} />
          </Menu>

          <Menu id="quality" open={open} setOpen={setOpen} icon="gauge" label="Quality" value={qLabel} title={`Quality: ${qLabel}`}>
            {QUALITY.map(x => (
              <Option key={x.q} on={x.q === quality} label={x.label} hint={x.hint} disabled={!hello || !live}
                onPick={pick(() => { setQuality(x.q); session?.send({ t: 'quality', q: x.q }); })} />
            ))}
            {live && !hello && <p className="rv-note">{OLD}</p>}
          </Menu>

          <Menu id="input" open={open} setOpen={setOpen} icon={controlling ? 'mouse' : 'eye'} label="Input"
            value={controlling ? 'Control' : 'View only'} accent={!controlling} title={controlling ? 'Input: you are in control' : 'Input: view only'}>
            <Option on={controlling} label="Control" hint="Your mouse and keyboard work on the other PC"
              disabled={!controlAllowed} onPick={pick(() => setViewOnly(false))} />
            <Option on={!controlling} label="View only" hint="Watch without sending any input" onPick={pick(() => setViewOnly(true))} />
            {!controlAllowed && <p className="rv-note">{label} has turned off remote control. You can still watch.</p>}
          </Menu>

          <Menu id="keys" open={open} setOpen={setOpen} icon="keyboard" label="Keys">
            {COMBOS.map(c => (
              <button key={c.hint} type="button" className="rv-opt" disabled={!controlling || !live} onClick={pick(() => session?.keys(c.keys))}>
                <span className="rv-opt-text"><span>{c.label}</span></span>
                <kbd>{c.hint}</kbd>
              </button>
            ))}
            <p className="rv-note">{controlling
              ? 'Ctrl+Alt+Del can’t be sent from an app. Use Task Manager instead.'
              : 'Switch Input to Control to send keys.'}</p>
          </Menu>

          <button type="button" className={`rv-tool${clipOn ? ' is-on' : ''}`} aria-pressed={clipSync && !clipReason}
            disabled={!!clipReason} onClick={() => setClipSync(v => !v)}
            title={clipReason ?? (clipSync ? 'Clipboard sync is on. Copied text moves both ways.' : 'Clipboard sync is off')}>
            <Icon name="clipboard" /><span className="rv-tool-label">Clipboard</span>
          </button>

          <button type="button" className={`rv-tool${panel === 'chat' ? ' is-open' : ''}`} aria-pressed={panel === 'chat'}
            onClick={() => togglePanel('chat')} title="Chat">
            <Icon name="chat" /><span className="rv-tool-label">Chat</span>
            {chat.unread > 0 && <span className="rv-badge" aria-label={`${chat.unread} unread`}>{chat.unread}</span>}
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
          <button type="button" className="rv-tool rv-tool-icon" onClick={toggleFullscreen} title={fs ? 'Exit fullscreen' : 'Fullscreen'}>
            <Icon name={fs ? 'shrink' : 'expand'} />
          </button>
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
          <div className={`rv-stage${scale === 'original' ? ' is-original' : ''}`} ref={stage} tabIndex={0} aria-label={`Screen of ${label}`}>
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
          <ol className="rv-toasts rv-local" aria-live="polite">
            {toasts.map(t => (
              <li key={t.id} className={`rv-toast${t.error ? ' is-error' : ''}`}>
                <div className="rv-toast-text">
                  <p>{t.text}</p>
                  {t.detail && <p className="rv-toast-detail" title={t.detail}>{t.detail}</p>}
                </div>
                {t.action && <button type="button" className="rv-btn rv-btn-sm" onClick={() => { t.action!.run(); setToasts(xs => xs.filter(x => x.id !== t.id)); }}>{t.action.label}</button>}
                <button type="button" className="rv-icon-btn" aria-label="Dismiss" onClick={() => setToasts(xs => xs.filter(x => x.id !== t.id))}><Icon name="x" size={16} /></button>
              </li>
            ))}
          </ol>
        </div>

        {panel === 'chat' && <ChatPanel label={label} msgs={chat.msgs} send={chat.send} disabled={chatReason} onClose={closePanel} />}
        {panel === 'files' && (
          <FilesPanel label={label} items={files.items} disabled={filesReason} add={files.add}
            cancel={files.cancel} retry={files.retry} clear={files.clear} onClose={closePanel} />
        )}
      </div>
    </div>
  );
}

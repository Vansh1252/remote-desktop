import { useCallback, useEffect, useEffectEvent, useState } from 'react';
import { errText, hostStatus, onHostEvent, openFolder, sendChat, type HostEvent, type HostStatus } from '../../lib/api';
import { addMsg, fmtSize, uid, type HistoryEntry, type Msg, type ToastFn } from '../../lib/utils';

// Host events report every status change; this poll only catches one that got lost, and only while sharing.
const STATUS_POLL_MS = 15000;

/** This PC as a host: the engine's status (from its events, plus a poll while sharing) and the incoming session's chat. */
export function useHosting({ toast, fail, setHistory }: {
  toast: ToastFn; fail: (e: unknown) => void; setHistory: (f: (h: HistoryEntry[]) => HistoryEntry[]) => void;
}) {
  const [status, setStatus] = useState<HostStatus | null>(null);
  const [engineErr, setEngineErr] = useState('');
  const [chat, setChat] = useState<Msg[]>([]);
  const [chatOpen, setChatOpen] = useState(false);
  const [unread, setUnread] = useState(0);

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
      case 'stopped':
        toast({ text: 'Sharing stopped' });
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

  const sendMsg = (text: string) => sendChat(text).then(() => {
    setChat(addMsg(true, text));
    return true;
  }, e => { fail(e); return false; });

  return { status, engineErr, gotStatus, refresh, chat, chatOpen, setChatOpen, unread, setUnread, sendMsg };
}

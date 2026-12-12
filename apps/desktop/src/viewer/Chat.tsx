import { useEffect, useEffectEvent, useState } from 'react';
import type { Msg } from '../app/lib';
import type { Session } from '../rtc';

// Chat history survives reconnects (the hook lives in the Viewer, not per session).
// onIncoming fires only while the panel is closed (for the unread badge and a toast).
export function useChat(session: Session | null, open: boolean, onIncoming: (text: string) => void) {
  const [msgs, setMsgs] = useState<Msg[]>([]);

  const receive = useEffectEvent((text: string) => {
    setMsgs(xs => [...xs, { me: false, text, at: Date.now() }]);
    if (!open) onIncoming(text);
  });
  useEffect(() => {
    if (!session) return;
    return session.onMessage(m => { if (m.t === 'chat' && typeof m.text === 'string') receive(m.text); });
  }, [session]);

  const send = (text: string) => {
    if (!session?.send({ t: 'chat', text })) return false;
    setMsgs(xs => [...xs, { me: true, text, at: Date.now() }]);
    return true;
  };
  return { msgs, send };
}

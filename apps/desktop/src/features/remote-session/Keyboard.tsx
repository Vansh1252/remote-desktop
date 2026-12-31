import { useEffect, useRef, type RefObject } from 'react';
import { typedDiff } from './touch';
import type { Session } from './rtc';

// Never empty, or Backspace would change nothing. Line breaks, so the keyboard sees each word as a new one.
const EMPTY = '\n'.repeat(8);
const MAX_KEPT = 200;

/** The invisible text field that brings up a phone's keyboard: what's typed into it is typed on the other PC. */
export function Keyboard({ ref, session, onOpen }: { ref: RefObject<HTMLTextAreaElement | null>; session: Session | null; onOpen: (open: boolean) => void }) {
  const was = useRef(EMPTY);
  const reset = (el: HTMLTextAreaElement) => {
    el.value = was.current = EMPTY;
    el.setSelectionRange(EMPTY.length, EMPTY.length);
  };
  // Not onFocus/onBlur: React misses a blur it causes itself, as when the chat opens and takes the focus.
  useEffect(() => {
    const el = ref.current!, opened = () => { reset(el); onOpen(true); }, closed = () => onOpen(false);
    el.addEventListener('focus', opened);
    el.addEventListener('blur', closed);
    return () => { el.removeEventListener('focus', opened); el.removeEventListener('blur', closed); closed(); };
  }, [ref, onOpen]);
  return (
    <textarea ref={ref} className="rv-keyboard" aria-label="Type on the other PC" defaultValue={EMPTY} tabIndex={-1}
      autoCapitalize="off" autoCorrect="off" autoComplete="off" spellCheck={false}
      onInput={e => {
        const el = e.currentTarget, { back, text } = typedDiff(was.current, el.value);
        was.current = el.value;
        session?.type(back, text);
        // Not in the middle of a word: that would confuse the keyboard's suggestions.
        if (!(e.nativeEvent as InputEvent).isComposing && (el.value.length < EMPTY.length || el.value.length > MAX_KEPT)) reset(el);
      }} />
  );
}

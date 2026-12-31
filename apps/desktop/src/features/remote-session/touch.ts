// Touch input for phones and tablets: fingers on the remote screen -> mouse actions, zoom, and typed text.
// No DOM here: rtc.ts feeds it pointer events and Keyboard.tsx its text field, and touch.test.ts runs it in node.

const SLOP_PX = 10; // a finger that moved less is still a tap
const LONG_PRESS_MS = 500;
const DOUBLE_TAP_MS = 400, DOUBLE_TAP_PX = 30;
const PINCH_PX = 24; // two fingers whose distance changed this much are zooming, not scrolling
const MAX_ZOOM = 6;

export type Point = { x: number; y: number };
export type TouchOut = {
  /** A tap (button 0) or a long press (button 2). */
  click(at: Point, button: 0 | 2): void;
  dragStart(at: Point): void;
  drag(at: Point): void;
  dragEnd(at: Point): void;
  scrollStart(at: Point): void;
  /** The fingers moved by dx, dy: the content follows them. */
  scroll(dx: number, dy: number): void;
  /** What was between the fingers at `from` is now at `to`, `factor` times larger. */
  pinch(from: Point, to: Point, factor: number): void;
};

/**
 * Tap = click, hold = right-click, one finger = drag, two = scroll, pinch = zoom and pan. A gesture keeps its meaning
 * until every finger is up, so lifting one finger of a pinch never turns into a drag on the other PC.
 */
export function touchGestures(out: TouchOut) {
  const fingers = new Map<number, Point>();
  let mode: 'idle' | 'press' | 'drag' | 'two' | 'scroll' | 'pinch' | 'done' = 'idle';
  let start: Point = { x: 0, y: 0 }, mid = start, dist = 0, hold: ReturnType<typeof setTimeout> | undefined;
  let lastTap: { at: Point; time: number } | null = null;
  const far = (a: Point, b: Point) => Math.hypot(a.x - b.x, a.y - b.y);
  const pair = () => {
    const [a, b] = [...fingers.values()];
    return { mid: { x: (a.x + b.x) / 2, y: (a.y + b.y) / 2 }, dist: far(a, b) };
  };
  return {
    down(id: number, p: Point) {
      const first = fingers.size === 0;
      fingers.set(id, p);
      clearTimeout(hold);
      if (first) {
        mode = 'press';
        start = p;
        hold = setTimeout(() => { mode = 'done'; lastTap = null; out.click(start, 2); }, LONG_PRESS_MS);
        return;
      }
      if (mode === 'drag') out.dragEnd(start);
      if (fingers.size === 2 && (mode === 'press' || mode === 'drag')) {
        mode = 'two';
        ({ mid, dist } = pair());
      } else mode = 'done';
    },
    move(id: number, p: Point) {
      if (!fingers.has(id)) return;
      fingers.set(id, p);
      if (mode === 'press' && far(p, start) > SLOP_PX) {
        clearTimeout(hold);
        mode = 'drag';
        lastTap = null;
        out.dragStart(start);
      }
      if (mode === 'drag') { start = p; out.drag(p); }
      if (mode !== 'two' && mode !== 'scroll' && mode !== 'pinch') return;
      const now = pair();
      if (mode === 'two') {
        if (Math.abs(now.dist - dist) > PINCH_PX) mode = 'pinch';
        else if (far(now.mid, mid) > SLOP_PX) { mode = 'scroll'; out.scrollStart(mid); }
        else return;
      }
      if (mode === 'scroll') out.scroll(now.mid.x - mid.x, now.mid.y - mid.y);
      else out.pinch(mid, now.mid, now.dist / Math.max(dist, 1));
      ({ mid, dist } = now);
    },
    up(id: number, time: number) {
      const at = fingers.get(id);
      if (!at) return;
      fingers.delete(id);
      clearTimeout(hold);
      if (mode === 'press') {
        // A finger never lands twice on the same pixel, and a double click needs that.
        const again = lastTap && time - lastTap.time < DOUBLE_TAP_MS && far(lastTap.at, start) < DOUBLE_TAP_PX;
        const p = again ? lastTap!.at : start;
        lastTap = again ? null : { at: p, time };
        out.click(p, 0);
      } else if (mode === 'drag') out.dragEnd(at);
      mode = fingers.size ? 'done' : 'idle';
    },
    /** The system took the touch over (a notification, an edge swipe), or the session is ending. */
    cancel() {
      clearTimeout(hold);
      if (mode === 'drag') out.dragEnd(start);
      fingers.clear();
      mode = 'idle';
    },
  };
}

/** The zoomed picture: scaled by `s` from its top left corner, then moved by x, y. */
export type Zoom = { s: number; x: number; y: number };
export const NO_ZOOM: Zoom = { s: 1, x: 0, y: 0 };

/** `z` after a pinch (TouchOut.pinch), for a w × h view: never smaller than the view, never leaving a gap at an edge. */
export function zoomBy(z: Zoom, from: Point, to: Point, factor: number, w: number, h: number): Zoom {
  const s = Math.min(MAX_ZOOM, Math.max(1, z.s * factor));
  const move = (t: number, f: number, g: number, size: number) => Math.min(0, Math.max(size * (1 - s), g - (f - t) / z.s * s));
  return { s, x: move(z.x, from.x, to.x, w), y: move(z.y, from.y, to.y, h) };
}

/**
 * What to type on the other PC when a text field went from `prev` to `next`: `back` backspaces, then `text`. A phone
 * keyboard sends no usable key events; it edits the field (autocorrect replaces whole words), so that's what we follow.
 */
export function typedDiff(prev: string, next: string): { back: number; text: string } {
  const a = [...prev], b = [...next];
  let same = 0;
  while (same < a.length && same < b.length && a[same] === b[same]) same++;
  return { back: a.length - same, text: b.slice(same).join('') };
}

// Run: node --experimental-strip-types src/features/remote-session/touch.test.ts
// @ts-expect-error no @types/node in this package
import { mock } from 'node:test';
import { NO_ZOOM, touchGestures, typedDiff, zoomBy, type Point } from './touch.ts';

const eq = (got: unknown, want: unknown) => {
  if (JSON.stringify(got) !== JSON.stringify(want)) throw new Error(`got ${JSON.stringify(got)}, want ${JSON.stringify(want)}`);
};
const p = (x: number, y: number): Point => ({ x, y });
const setup = () => {
  const log: string[] = [];
  const at = (q: Point) => `${q.x},${q.y}`;
  const g = touchGestures({
    click: (q, b) => log.push(`click${b} ${at(q)}`), dragStart: q => log.push(`start ${at(q)}`), drag: q => log.push(`drag ${at(q)}`),
    dragEnd: q => log.push(`end ${at(q)}`), scrollStart: q => log.push(`at ${at(q)}`), scroll: (x, y) => log.push(`scroll ${x},${y}`),
    pinch: (a, b, f) => log.push(`pinch ${at(a)} ${at(b)} ${f}`),
  });
  return { g, log };
};

mock.timers.enable({ apis: ['setTimeout'] });
{ // A tap clicks where the finger landed; a second one nearby hits the same pixel (a double click), a third starts over.
  const { g, log } = setup();
  g.down(1, p(50, 50)); g.move(1, p(53, 52)); g.up(1, 100);
  g.down(2, p(60, 55)); g.up(2, 300);
  g.down(3, p(62, 55)); g.up(3, 500);
  g.down(4, p(200, 55)); g.up(4, 600);
  eq(log, ['click0 50,50', 'click0 50,50', 'click0 62,55', 'click0 200,55']);
}
{ // Holding still right-clicks once; what the finger does after that is nothing.
  const { g, log } = setup();
  g.down(1, p(10, 10)); mock.timers.tick(500); g.move(1, p(90, 90)); g.up(1, 900);
  eq(log, ['click2 10,10']);
}
{ // One finger drags from where it landed, and a drag is never also a long press.
  const { g, log } = setup();
  g.down(1, p(10, 10)); g.move(1, p(30, 10)); mock.timers.tick(1000); g.move(1, p(40, 10)); g.up(1, 1100);
  eq(log, ['start 10,10', 'drag 30,10', 'drag 40,10', 'end 40,10']);
}
{ // Two fingers side by side scroll. Lifting one doesn't drag, click or scroll with the other.
  const { g, log } = setup();
  g.down(1, p(10, 10)); g.down(2, p(30, 10));
  g.move(1, p(10, 40)); g.move(2, p(30, 40));
  g.up(1, 100); g.move(2, p(90, 90)); g.up(2, 200);
  eq(log, ['at 20,10', 'scroll 0,15', 'scroll 0,15']);
}
{ // Fingers moving apart zoom, around the point between them.
  const { g, log } = setup();
  g.down(1, p(40, 50)); g.down(2, p(60, 50)); g.move(2, p(100, 50)); g.up(1, 1); g.up(2, 2);
  eq(log, ['pinch 50,50 70,50 3']);
}
{ // A second finger during a drag, or the system taking the touch, lets go of the button.
  const { g, log } = setup();
  g.down(1, p(0, 0)); g.move(1, p(20, 0)); g.down(2, p(50, 0)); g.up(1, 1); g.up(2, 2);
  g.down(3, p(0, 0)); g.move(3, p(20, 0)); g.cancel(); g.up(3, 3);
  g.down(4, p(5, 5)); g.cancel(); mock.timers.tick(1000);
  eq(log, ['start 0,0', 'drag 20,0', 'end 20,0', 'start 0,0', 'drag 20,0', 'end 20,0']);
}
mock.timers.reset();

// Zoom keeps the pinched point under the fingers, and never shows a gap or gets smaller than the view.
const z = zoomBy(NO_ZOOM, p(50, 50), p(50, 50), 2, 100, 100);
eq(z, { s: 2, x: -50, y: -50 });
eq(zoomBy(z, p(50, 50), p(60, 50), 1, 100, 100), { s: 2, x: -40, y: -50 });
eq(zoomBy(z, p(0, 0), p(500, -500), 1, 100, 100), { s: 2, x: 0, y: -100 });
eq(zoomBy(z, p(50, 50), p(50, 50), 0.1, 100, 100), NO_ZOOM);
eq(zoomBy(NO_ZOOM, p(0, 0), p(0, 0), 99, 100, 100).s, 6);

eq(typedDiff('ab', 'abc'), { back: 0, text: 'c' });
eq(typedDiff('teh', 'the '), { back: 2, text: 'he ' }); // autocorrect
eq(typedDiff('ab', 'a'), { back: 1, text: '' });
eq(typedDiff('a😀', 'a👍'), { back: 1, text: '👍' }); // one emoji = one backspace
eq(typedDiff('', 'hi\n'), { back: 0, text: 'hi\n' });

console.log('touch.test: ok');

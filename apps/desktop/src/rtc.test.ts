// Pure-function checks. Run: node --experimental-strip-types src/rtc.test.ts (from apps/desktop)
import { fitsMsg, MAX_MSG } from './api.ts';
import { secondsLeft } from './app/lib.ts';
import { adaptQuality, classify, fmtId, routeOf, serverUrl } from './rtc.ts';

const eq = (got: unknown, want: unknown) => {
  if (JSON.stringify(got) !== JSON.stringify(want)) throw new Error(`got ${JSON.stringify(got)}, want ${JSON.stringify(want)}`);
};
const throws = (f: () => unknown) => { try { f(); } catch { return; } throw new Error('expected a throw'); };

eq(classify('123456789'), { kind: 'id', address: '123456789' });
eq(classify(' 123 456 789 '), { kind: 'id', address: '123456789' });
eq(classify('123-456-789'), { kind: 'id', address: '123456789' });
eq(classify('023456789').kind, 'lan'); // first digit can't be 0
eq(classify('12345678').kind, 'lan');
eq(classify('1234567890').kind, 'lan');
eq(classify(' 192.168.1.5:9000 '), { kind: 'lan', address: '192.168.1.5:9000' });

eq(fmtId('123456789'), '123 456 789');
eq(fmtId('192.168.1.5'), '192.168.1.5');

eq(serverUrl(''), '');
eq(serverUrl(' https://connect.example.com/ '), 'https://connect.example.com');
eq(serverUrl('http://10.0.0.2:8090/rd//'), 'http://10.0.0.2:8090/rd');
throws(() => serverUrl('connect.example.com'));
throws(() => serverUrl('ftp://x'));
throws(() => serverUrl('https://x/?a=1'));

eq(routeOf('host', 'host'), 'direct');
eq(routeOf('srflx', 'prflx'), 'direct');
eq(routeOf('srflx', 'relay'), 'relayed');
eq(routeOf('relay', 'host'), 'relayed');
eq(routeOf(undefined, 'host'), '');

// Serialized size, not text size: '{"t":"clip","text":""}' is 22 bytes of envelope.
eq(fitsMsg({ t: 'clip', text: 'a'.repeat(MAX_MSG - 22) }), true);
eq(fitsMsg({ t: 'clip', text: 'a'.repeat(MAX_MSG - 21) }), false);
eq(fitsMsg({ t: 'clip', text: '"'.repeat(150_000) }), false); // 150 KB of text, 300 KB escaped
eq(fitsMsg({ t: 'clip', text: '\n'.repeat(131_000) }), true); // escapes to 2 bytes each: 262 022
eq(fitsMsg({ t: 'clip', text: 'é'.repeat(131_061) }), true); // 2 UTF-8 bytes each: exactly MAX_MSG
eq(fitsMsg({ t: 'clip', text: 'é'.repeat(131_062) }), false);
eq(fitsMsg({ t: 'clip', text: '\u0001'.repeat(50_000) }), false); // control chars escape to \u0001: 6x

// Downgrade after 3 lossy ticks in a row (> 5 %), one preset at a time, never below 'speed'.
const ticks = (losses: number[], q: 'quality' | 'balanced' | 'speed') => {
  let streak = 0;
  const downs: (string | null)[] = [];
  for (const l of losses) { const r = adaptQuality(streak, l, q); streak = r.streak; downs.push(r.down); }
  return downs;
};
eq(ticks([6, 6, 6], 'quality'), [null, null, 'balanced']);
eq(ticks([6, 6, 6], 'balanced'), [null, null, 'speed']);
eq(ticks([6, 6, 6], 'speed'), [null, null, null]);
eq(ticks([6, 6, 5, 6, 6], 'balanced'), [null, null, null, null, null]); // exactly 5 % is fine and resets
eq(ticks([6, 6, 6, 6, 6, 6], 'balanced'), [null, null, 'speed', null, null, 'speed']); // streak restarts after a step
eq(adaptQuality(0, 50, 'quality'), { streak: 1, down: null });

// Approval countdown counts down to the host's deadline, rounded up.
eq(secondsLeft(30_000, 0), 30);
eq(secondsLeft(30_000, 500), 30);
eq(secondsLeft(30_000, 29_001), 1);
eq(secondsLeft(30_000, 30_000), 0);
eq(secondsLeft(30_000, 45_000), 0);

console.log('rtc.test: ok');

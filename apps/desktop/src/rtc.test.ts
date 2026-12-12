// Pure-function checks. Run: node --experimental-strip-types src/rtc.test.ts (from apps/desktop)
import { classify, fmtId, routeOf, serverUrl } from './rtc.ts';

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

console.log('rtc.test: ok');

// Pure-function checks. Run: node --experimental-strip-types src/features/remote-session/rtc.test.ts (from apps/desktop)
import { fitsMsg, MAX_MSG } from '../../lib/api.ts';
import { addMsg, secondsLeft, type Msg } from '../../lib/utils.ts';
// @ts-expect-error no @types/node in this package
import { mock } from 'node:test';
import {
  adaptQuality, answerMac, answerOk, authKey, certMsg, classify, codeOf, connect, fingerprints, fmtId, fromNorm, hex, macKey, memberAnswerOk,
  memberProof, offerProof, pakeKeyBytes, pakeStart, parseHostMsg, parseLink, pwScalar, readCapped, routeOf, serverUrl, SPAKE_M, SPAKE_N, unhex,
  wideScalar, type Failure, type Member,
} from './rtc.ts';
import { ed25519, ristretto255 } from '@noble/curves/ed25519.js';

declare const setImmediate: (f: () => void) => void; // no @types/node here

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

eq(parseLink(' http://192.168.1.5:8080/#token=ab12 '), { address: '192.168.1.5:8080', code: 'ab12' });
eq(parseLink('192.168.1.5:8080/?token=ab12'), { address: '192.168.1.5:8080', code: 'ab12' }); // links from older hosts
eq(parseLink('http://[fd00::1]:8080/#token=ab12'), { address: '[fd00::1]:8080', code: 'ab12' });
eq([parseLink('192.168.1.5:8080'), parseLink('http://x/#token=')], [null, null]);

eq(fmtId('123456789'), '123 456 789');
eq(fmtId('192.168.1.5'), '192.168.1.5');

eq(serverUrl(''), '');
eq(serverUrl(' https://connect.example.com/ '), 'https://connect.example.com');
eq(serverUrl('http://10.0.0.2:8090/rd//'), 'http://10.0.0.2:8090/rd');
throws(() => serverUrl('connect.example.com'));
throws(() => serverUrl('ftp://x'));
throws(() => serverUrl('https://x/?a=1'));
for (const ok of ['http://localhost:8090', 'http://192.168.1.5', 'http://172.20.0.1', 'http://100.101.1.2', 'http://[::1]:80', 'http://[fd00::1]', 'http://homeserver:8090']) serverUrl(ok);
for (const bad of ['http://connect.example.com', 'http://8.8.8.8', 'http://172.32.0.1', 'http://100.128.0.1', 'http://[2001:db8::1]']) throws(() => serverUrl(bad));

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

// Host messages are untrusted: anything malformed is dropped before it reaches React state.
const perms = { control: true, clipboard: true, files: false };
const hello = { t: 'hello', v: 2, name: 'PC', monitors: [{ i: 0, name: 'D1', w: 1920, h: 1080, primary: true }], monitor: 0, quality: 'balanced', perms };
const pm = (m: unknown) => parseHostMsg(JSON.stringify(m));
eq(pm(hello), hello);
eq(pm({ ...hello, resume: 'ab', os: 'macos' }), { ...hello, resume: 'ab', os: 'macos' });
eq(pm({ t: 'cursor', x: 0.5, y: 1, v: true, s: 'text' }), { t: 'cursor', x: 0.5, y: 1, v: true, s: 'text' });
eq(pm({ t: 'file_done', id: 1, ok: false, error: 'disk full' }), { t: 'file_done', id: 1, ok: false, error: 'disk full' });
eq(pm({ t: 'file_done', id: 1, ok: true }), { t: 'file_done', id: 1, ok: true });
for (const bad of [
  null, 5, 'x', [], {}, { t: 'nope' }, { t: 'constructor' }, { t: 'toString' },
  { ...hello, monitors: 'abc' }, { ...hello, monitors: [null] }, { ...hello, monitors: [{ i: 0, name: {}, w: 1, h: 1, primary: true }] },
  { ...hello, perms: undefined }, { ...hello, resume: {} }, { ...hello, os: 1 },
  { t: 'perms' }, { t: 'perms', perms: { control: 'yes', clipboard: true, files: true } },
  { t: 'monitor', i: '1' }, { t: 'cursor', x: 'a', y: 0, v: true }, { t: 'cursor', x: 0, y: 0 },
  { t: 'clip', text: 5 }, { t: 'chat' }, { t: 'chat', text: 'a'.repeat(4097) },
  { t: 'file_done', id: 1, ok: false, error: {} }, { t: 'file_done', id: 1 },
]) eq(pm(bad), null);
eq(parseHostMsg('{not json'), null);
eq(['ControlLeft', 'MetaLeft', 'ControlRight', 'KeyC'].map(macKey), ['MetaLeft', 'ControlLeft', 'ControlRight', 'KeyC']);

// A host cursor far outside [0,1] must stay on the screen (1:1 view would grow scrollbars).
eq(fromNorm(1e9, -1e9, 200, 100, 200, 100), { x: 200, y: 0 });

// ---- connect() against a fake RTCPeerConnection ----
const sent: Record<string, unknown>[] = [];
class FakeDC extends EventTarget {
  readyState = 'open'; bufferedAmount = 0; bufferedAmountLowThreshold = 0; binaryType = 'blob';
  onmessage: ((e: { data: unknown }) => void) | null = null; onclose: (() => void) | null = null;
  send(d: unknown) { if (this.readyState !== 'open') throw new Error('closed'); if (typeof d === 'string') sent.push(JSON.parse(d)); }
}
const OFFER = 'v=0\r\na=fingerprint:sha-256 AA:BB\r\n', ANSWER = 'v=0\r\na=fingerprint:sha-256 12:34\r\n';
class FakePC extends EventTarget {
  static last: FakePC;
  dc = new FakeDC(); connectionState = 'new'; iceGatheringState = 'complete'; localDescription = { sdp: OFFER };
  constructor() { super(); FakePC.last = this; }
  addTransceiver() {} createDataChannel() { return this.dc; } setConfiguration() {}
  async createOffer() { return {}; } async setLocalDescription() {} async setRemoteDescription() {} async getStats() { return new Map(); }
  // Like Chromium: pc.close() closes its channels abruptly, without a 'close' event.
  close() { this.connectionState = 'closed'; this.dc.readyState = 'closed'; }
}
Object.assign(globalThis, {
  RTCPeerConnection: FakePC,
  window: Object.assign(new EventTarget(), { setInterval, setTimeout }),
  document: Object.assign(new EventTarget(), { fullscreenElement: null, visibilityState: 'visible' }),
  requestAnimationFrame: (f: () => void) => setTimeout(f, 0), cancelAnimationFrame: clearTimeout,
  fetch: (_u: string, o?: { signal?: AbortSignal }) => new Promise((_, rej) => o?.signal?.addEventListener('abort', () => rej(new Error('aborted')))),
});
const video = Object.assign(new EventTarget(), {
  getBoundingClientRect: () => ({ left: 0, top: 0, width: 100, height: 100 }), videoWidth: 100, videoHeight: 100,
  setPointerCapture() {}, srcObject: null,
});
const stage = Object.assign(new EventTarget(), { focus() {} });
const open = () => connect({
  video: video as unknown as HTMLVideoElement, stage: stage as unknown as HTMLElement, to: { kind: 'lan', address: '127.0.0.1' },
  code: 'x', name: '', onState: () => {}, onStats: () => {},
});
const settle = <T,>(p: Promise<T>) => Promise.race([p.then(() => 'resolved', () => 'rejected'), new Promise(r => setTimeout(() => r('hung'), 50))]);

// drain() waiting on a full send buffer must end when the session closes, or a file transfer hangs in "Sending" forever.
{
  const s = open();
  FakePC.last.dc.bufferedAmount = 5e6;
  const p = s.drain(1 << 20);
  s.close();
  eq(await settle(p), 'rejected');
}

// Chorded buttons: a second button during a drag comes as pointermove, and the final pointerup names only the last
// button. Left must not stay held on the host.
{
  const s = open();
  const ptr = (type: string, button: number, buttons: number) =>
    video.dispatchEvent(Object.assign(new Event(type), { clientX: 50, clientY: 50, button, buttons, pointerId: 1 }));
  sent.length = 0;
  ptr('pointerdown', 0, 1); ptr('pointermove', 2, 3); ptr('pointermove', 0, 2); ptr('pointerup', 2, 0);
  eq(sent.filter(m => m.t === 'btn'), [
    { t: 'btn', b: 0, down: true }, { t: 'btn', b: 2, down: true }, { t: 'btn', b: 0, down: false }, { t: 'btn', b: 2, down: false },
  ]);
  s.close();
}

// A finger: tap = move + click there, and no input at all in view only. Typed text: backspaces, text in pieces, Enter.
{
  const s = open();
  const touch = (type: string, x: number, pointerId = 1) =>
    video.dispatchEvent(Object.assign(new Event(type), { clientX: x, clientY: 50, button: 0, buttons: 1, pointerId, pointerType: 'touch' }));
  const tap = () => { sent.length = 0; touch('pointerdown', 25); touch('pointerup', 25); return [...sent]; };
  eq(tap(), [{ t: 'move', x: 0.25, y: 0.5 }, { t: 'btn', b: 0, down: true }, { t: 'btn', b: 0, down: false }]);
  sent.length = 0;
  touch('pointerdown', 20); touch('pointerdown', 40, 2);
  for (const x of [32, 44]) { touch('pointermove', x); touch('pointermove', x + 20, 2); }
  touch('pointerup', 44); touch('pointerup', 64, 2);
  eq(sent[0], { t: 'move', x: 0.3, y: 0.5 });
  const scrolled = sent.slice(1).reduce((n, m) => n + (m.t === 'wheel' ? m.dx as number : NaN), 0);
  if (Math.abs(scrolled + 0.24) > 0.02) throw new Error('two fingers right by 24 px: scrolled ' + scrolled);
  sent.length = 0;
  s.type(1, 'a'.repeat(1500) + '\n');
  eq(sent.map(m => (m.t === 'text' ? (m.text as string).length : `${m.code} ${m.down}`)),
    ['Backspace true', 'Backspace false', 1000, 500, 'Enter true', 'Enter false']);
  s.setInput(false);
  eq(tap(), []);
  s.type(1, 'x');
  eq(sent, []);
  s.close();
}

// Fullscreen: a key pressed with focus on the page, then released after a click moved focus into our UI
// (chat box), must still be released on the host. The stage never had focus, so no blur covers it.
{
  class FakeEl extends EventTarget { closest() { return this; } } // every element counts as our own UI
  Object.assign(globalThis, { Element: FakeEl });
  Object.assign(document, { fullscreenElement: {} });
  const s = open();
  const key = (type: string, code: string, target: unknown) => {
    const e = Object.assign(new Event(type), { code });
    Object.defineProperty(e, 'target', { value: target });
    window.dispatchEvent(e);
  };
  sent.length = 0;
  key('keydown', 'ShiftLeft', null); key('keyup', 'ShiftLeft', new FakeEl()); key('keydown', 'KeyA', new FakeEl());
  eq(sent, [{ t: 'key', code: 'ShiftLeft', down: true }, { t: 'key', code: 'ShiftLeft', down: false }]);
  s.close();
  Object.assign(document, { fullscreenElement: null });
}

// Signaling replies are read with a size cap: a host can't make the viewer buffer an endless body.
{
  const body = (...parts: (string | Uint8Array)[]) => new Response(new ReadableStream({
    start(c) { parts.forEach(p => c.enqueue(typeof p === 'string' ? new TextEncoder().encode(p) : p)); c.close(); },
  }));
  eq(await readCapped(body('{"sdp":', '"x"}'), 64), '{"sdp":"x"}');
  eq(await readCapped(body('h', new Uint8Array([0xc3]), new Uint8Array([0xa9]), 'llo'), 64), 'h\u00e9llo'); // é split across chunks
  eq(await settle(readCapped(body('a'.repeat(40), 'a'.repeat(40)), 64)), 'rejected');
}

// Hung signaling: answer headers then a body that never ends, or an answer whose ICE never connects, must end in a
// failure instead of "Connecting…" forever. Timers are mocked so the 45 s / 30 s timeouts run instantly; the real
// event loop still turns (setImmediate) so WebCrypto's PBKDF2/HMAC can finish.
// Also the proof (§1.1): the URL carries a v3 proof, never the code, and an answer without a valid mac is refused.
// And the password handshake (§1.2) against a stand-in host, honest or not.
{
  const CODE = '0123456789abcdef';
  const until = async (ok: () => boolean) => {
    for (const end = performance.now() + 5000; !ok() && performance.now() < end;) await new Promise<void>(r => setImmediate(r));
  };
  const run = async (reply: (signal: AbortSignal, offer: string, url: string) => Response | Promise<Response>, ms: number,
    accepted = false, secret = CODE, resume = false, account?: Member) => {
    mock.timers.enable({ apis: ['setTimeout'] });
    const realWin = window.setTimeout;
    Object.assign(window, { setTimeout: globalThis.setTimeout });
    let url = '';
    const phases: string[] = [];
    Object.assign(globalThis, {
      fetch: async (u: string, o: { signal: AbortSignal; body: string }) => {
        if (u.endsWith('/ice')) return new Response('{"iceServers":[]}');
        url = u;
        return reply(o.signal, JSON.parse(o.body).sdp, u);
      },
    });
    let got: Failure | undefined;
    const s = connect({
      video: video as unknown as HTMLVideoElement, stage: stage as unknown as HTMLElement,
      to: account ? { kind: 'id', id: '123456789', server: 'https://rd.example' } : { kind: 'lan', address: '127.0.0.1' }, // account logins go by ID
      code: secret, resume, account, name: '', onState: (p, f) => { phases.push(p); if (p === 'failed') got = f; }, onStats: () => {},
    });
    await until(() => !!got || /token=(v3|pw2|ac1)\./.test(url));
    if (!got && !/\/offer\?token=((v3\.|pw2\.[0-9a-f]{16}\.)[0-9a-f]{64}|ac1\.[0-9a-f]{320})$/.test(url)) throw new Error('the secret must not be sent: ' + url);
    if (accepted) await until(() => !!got || phases.filter(p => p === 'connecting').length > 1);
    mock.timers.tick(ms);
    await until(() => !!got);
    s.close();
    mock.timers.reset();
    Object.assign(window, { setTimeout: realWin });
    return got;
  };
  const stalled = (signal: AbortSignal) => new Response(new ReadableStream({
    start(c) { c.enqueue(new TextEncoder().encode('{"sd')); signal.addEventListener('abort', () => c.error(new Error('aborted'))); },
  }));
  eq(await run(stalled, 45_000), { kind: 'unreachable' });
  const signed = async (offer: string, mac?: string, secret = CODE) =>
    new Response(JSON.stringify({ type: 'answer', sdp: ANSWER, mac: mac ?? await answerMac(await authKey(secret), offer, ANSWER) }));
  eq(await run((_s, offer) => signed(offer), 30_000, true), { kind: 'network' });
  eq(await run((_s, offer) => signed(offer), 30_000, true, ' 0123 4567 89AB CDEF '), { kind: 'network' }); // as the UI groups it
  // A resume token (32 hex) is proven like a code, not taken for a password.
  const TOKEN = 'ab'.repeat(16);
  eq(await run((_s, offer, url) => (url.includes('token=v3.') ? signed(offer, undefined, TOKEN) : new Response('', { status: 400 })),
    30_000, true, TOKEN, true), { kind: 'network' });
  // A man in the middle without the code: no mac, a mac for other fingerprints, or one made with another secret.
  eq(await run(() => new Response(JSON.stringify({ type: 'answer', sdp: ANSWER })), 0), { kind: 'intercepted' });
  eq(await run(() => signed('v=0\r\na=fingerprint:sha-256 EE:EE\r\n'), 0), { kind: 'intercepted' });
  eq(await run(async (_s, offer) => signed(offer, await answerMac(await authKey('y'), offer, ANSWER)), 0), { kind: 'intercepted' });

  // A stand-in host for passwords (host/src/signal.rs pake_respond), knowing `hostPw`: step 1 answers Y, step 2 checks
  // the proof (401 if wrong, as the host does) unless `mitm`, which answers anyway, signed with whatever key it got.
  const pakeHost = (hostPw: string, mitm = false) => {
    let key: CryptoKey | undefined;
    const raw = async (k: Uint8Array) => crypto.subtle.importKey('raw', k as Uint8Array<ArrayBuffer>, { name: 'HMAC', hash: 'SHA-256' }, false, ['sign', 'verify']);
    return async (_s: AbortSignal, offer: string, url: string) => {
      const token = decodeURIComponent(new URL(url).searchParams.get('token')!);
      if (token.startsWith('pw1.')) {
        const X = unhex(token.slice(4)), w = await pwScalar(hostPw), y = wideScalar(crypto.getRandomValues(new Uint8Array(64)));
        const Y = ristretto255.Point.BASE.multiply(y).add(SPAKE_N.multiply(w)).toBytes();
        key = await raw(await pakeKeyBytes(X, Y, ristretto255.Point.fromBytes(X).subtract(SPAKE_M.multiply(w)).multiply(y), w));
        return new Response(JSON.stringify({ type: 'pake', pake: Array.from(Y, b => b.toString(16).padStart(2, '0')).join(''), sid: '00112233aabbccdd' }));
      }
      if (!token.startsWith('pw2.00112233aabbccdd.')) throw new Error('unexpected token ' + token);
      if (!mitm && token !== await offerProof(key!, offer, '', 'pw2.00112233aabbccdd.')) return new Response('bad token', { status: 401 });
      return new Response(JSON.stringify({ type: 'answer', sdp: ANSWER, mac: await answerMac(key!, offer, ANSWER) }));
    };
  };
  const PW = 'correct horse battery';
  eq(await run(pakeHost(PW), 30_000, true, PW), { kind: 'network' }); // right password: on to ICE (which never connects here)
  eq(await run(pakeHost('another password'), 0, false, PW), { kind: 'auth' });
  eq(await run(pakeHost('another password', true), 0, false, PW), { kind: 'intercepted' }); // someone in between without it
  eq(await run(() => new Response(JSON.stringify({ type: 'pake', pake: 'ff'.repeat(32), sid: '00112233aabbccdd' })), 0, false, PW),
    { kind: 'intercepted' }); // not a group element
  eq(await run(() => new Response('offer without a DTLS fingerprint', { status: 400 }), 0, false, PW), { kind: 'auth' }); // older host

  // One of our own PCs (§5.3): our device key, certified by the account key, proves the offer; no code needed.
  // Vectors from Node's Ed25519, as in host/src/signal.rs: seeds 0a×32 (the account), 0d×32 (the host), 0e×32 (us).
  const A_PUB = '43a72e714401762df66b68c26dfbdf2682aaec9f2474eca4613e424a0fbafd3c';
  const H_PUB = '91a28a0b74381593a4d9469579208926afc8ad82c8839b7644359b9eba9a4b3a';
  const H_CERT = '0d39919e5660a2dda7ab4abe68c0f7bc855d797ddeea5b7414d0f5043ddb7d2b360a6504eeb3fc8f052dd927078deec1cb12828cb37c9bb776f81f3239ef130c';
  const V_CERT = 'f16604f399a22fbe5767ed1272552b2cc2accbaf19ed0a5ba0b911b676e130ae9e8f34902314c1f26fb63564f91e842cf6aada5e706d080201945755f31f390c';
  const V_CRED = '0beef5a9e679e6a3e134fe27837bff32c7cb5f5d44ea09bcb0e542bad6a4c0cc' + V_CERT
    + '56356068c5f5bdb5ad1eb9556fdb4f5953aef90db1eda051cfe528b999e1fbe0b6155b226fb4fe55a1ea98cae8c3e0c938fd8794d21961f8e44fa0b8da33fc07';
  const H_ANSWER = H_PUB + H_CERT
    + '9da8e92595aaf15f52e821704b8c4ab432ae47e7fc4d8cc4200264dc04d58686da8a003bc2df4da26117420894a2a437378bdcb7a6bc522b42f78a7b9ef7380c';
  const me: Member = { accountPub: A_PUB, deviceSeed: '0e'.repeat(32), cert: V_CERT, revoked: [] };
  const vOffer = 'v=0\r\na=fingerprint:sha-256 AA:BB\r\n', vAnswer = 'v=0\r\na=fingerprint:sha-256 12:34\r\n';
  eq(memberProof(me, vOffer, 'x', '123456789'), `ac1.${V_CRED}`);
  eq(memberAnswerOk(me, vOffer, { sdp: vAnswer, mac: H_ANSWER }, '123456789'), true);
  eq(memberAnswerOk(me, vOffer, { sdp: vAnswer, mac: H_ANSWER }, '987654321'), false); // another of our PCs answered
  eq(memberAnswerOk({ ...me, revoked: [H_PUB] }, vOffer, { sdp: vAnswer, mac: H_ANSWER }, '123456789'), false); // a revoked PC answered
  eq(memberAnswerOk({ ...me, host: H_PUB }, vOffer, { sdp: vAnswer, mac: H_ANSWER }, '123456789'), true);
  eq(memberAnswerOk({ ...me, host: V_CRED.slice(0, 64) }, vOffer, { sdp: vAnswer, mac: H_ANSWER }, '123456789'), false); // not the PC that was picked
  eq(memberAnswerOk(me, vOffer, { sdp: vAnswer, mac: 'ff'.repeat(160) }, '123456789'), false); // garbage must not throw

  // A stand-in host (host/src/auth.rs): checks the viewer's credential against `account`, answers with its own
  // credential under `signer`'s certificate. `mitm` answers whatever the offer said.
  const pair = (b: number) => { const seed = new Uint8Array(32).fill(b); return { seed, pub: hex(ed25519.getPublicKey(seed)) }; };
  const acctHost = ({ account = pair(0x0a), signer = pair(0x0a), revoked = [] as string[], mitm = false, id = '123456789' } = {}) =>
    async (_s: AbortSignal, offer: string, url: string) => {
      const cred = decodeURIComponent(new URL(url).searchParams.get('token')!).slice(4);
      const [dev, cert, sig] = [cred.slice(0, 64), cred.slice(64, 192), cred.slice(192)];
      const enc = new TextEncoder(), fp = fingerprints(offer);
      const ok = ed25519.verify(unhex(cert), enc.encode(certMsg(dev)), unhex(account.pub)) && !revoked.includes(dev)
        && ed25519.verify(unhex(sig), enc.encode(`rd4|offer|${fp}||${id}`), unhex(dev));
      if (!ok && !mitm) return new Response('bad token', { status: 401 });
      const host = pair(0x0d), hostCert = hex(ed25519.sign(enc.encode(certMsg(host.pub)), signer.seed));
      const mac = host.pub + hostCert + hex(ed25519.sign(enc.encode(`rd4|answer|${fp}|${fingerprints(ANSWER)}|${id}`), host.seed));
      return new Response(JSON.stringify({ type: 'answer', sdp: ANSWER, mac }));
    };
  eq(await run(acctHost(), 30_000, true, '', false, me), { kind: 'network' });
  eq(await run(acctHost({ account: pair(0x0b) }), 0, false, '', false, me), { kind: 'auth' }); // another account's PC
  eq(await run(acctHost({ revoked: [pair(0x0e).pub] }), 0, false, '', false, me), { kind: 'auth' }); // we were locked out
  eq(await run(acctHost({ id: '987654321' }), 0, false, '', false, me), { kind: 'auth' }); // meant for another of our PCs
  eq(await run(acctHost({ signer: pair(0x0b), mitm: true }), 0, false, '', false, me), { kind: 'intercepted' }); // not ours
  eq(await run(acctHost({ id: '987654321', mitm: true }), 0, false, '', false, me), { kind: 'intercepted' }); // another of ours
  eq(await run(acctHost(), 0, false, '', false, { ...me, revoked: [H_PUB] }), { kind: 'intercepted' }); // a locked-out PC
  // A resume token wins over the account key (the host's single-use token for this session).
  eq(await run((_s, offer) => signed(offer, undefined, TOKEN), 30_000, true, TOKEN, true, me), { kind: 'network' });
}

// Code or password: what the Connect box holds.
eq(codeOf('0123 4567 89ab CDEF'), '0123456789abcdef');
eq(codeOf('0123-4567-89ab-cdef'), '0123456789abcdef');
eq(codeOf('0123456789abcde'), null);
eq(codeOf('correct horse battery'), null);

// The password handshake matches the vector in host/src/signal.rs (tests::pake_vector), x fixed.
{
  const fixed = async (s: string) => wideScalar(new Uint8Array(await crypto.subtle.digest('SHA-512', new TextEncoder().encode(s))));
  const p = await pakeStart('correct horse', await fixed('x'));
  eq(p.X, 'c4555806ed24d2f2431b51d130850c1cd097c85dd84d66c4a56da14f3eecea6e');
  const k = await p.finish('04f5a84163f517535a5ba4ee3acaad75ac9c46b78be91594550dd345def8fe42');
  const want = await crypto.subtle.importKey('raw', unhex('2fb0cd6e8d77329a9d2345fedf32d84d179635ae93688ffcebabe20972c5bad7'),
    { name: 'HMAC', hash: 'SHA-256' }, false, ['sign']);
  eq(await offerProof(k, OFFER, 'n'), await offerProof(want, OFFER, 'n')); // same key: same MAC
  eq(await p.finish('ff'.repeat(32)).then(() => 'ok', () => 'refused'), 'refused');
}

// The proof matches the shared vector in host/src/signal.rs (tests::proof_vector): both sides must derive the same bytes.
{
  const offer = 'v=0\r\na=fingerprint:SHA-256 AB:CD:01\r\nm=video\r\nA=Fingerprint: sha-256 ab:cd:01 \r\na=fingerprint:sha-512 FF:00\r\n';
  eq(fingerprints(offer), 'sha-256 ab:cd:01\nsha-512 ff:00');
  eq(fingerprints('v=0\r\n'), '');
  const k = await authKey('correct horse');
  eq(await offerProof(k, offer, "Bob's PC"), 'v3.7073396370b14b984b6db88b70f29edda7db5d01d88ecd2ce8106f6d5dc016b1');
  eq(await answerMac(k, offer, ANSWER), 'e1f7193416224d12a7775f2fa6beb0ec0ea0d489fd248f31b6968e5b26ce3909');
  eq(await answerOk(k, offer, { sdp: ANSWER, mac: 'e1f7193416224d12a7775f2fa6beb0ec0ea0d489fd248f31b6968e5b26ce3909' }), true);
  eq(await answerOk(k, offer, { sdp: ANSWER, mac: 'E1F7193416224D12A7775F2FA6BEB0EC0EA0D489FD248F31B6968E5B26CE3909' }), false);
  eq(await answerOk(k, offer, { sdp: 'v=0', mac: 'e1f7193416224d12a7775f2fa6beb0ec0ea0d489fd248f31b6968e5b26ce3909' }), false);
  eq(await answerOk(k, offer, { sdp: ANSWER, mac: 5 }), false);
  eq(await offerProof(k, 'v=0', '').then(() => 'ok', () => 'refused'), 'refused');
}

// Chat log is capped: a flooding peer can't grow it without bound.
{
  let log: Msg[] = [];
  for (let i = 0; i < 600; i++) log = addMsg(false, String(i))(log);
  eq([log.length, log[0].text, log[499].text], [500, '100', '599']);
}

console.log('rtc.test: ok');

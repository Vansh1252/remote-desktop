import { configFromEnv, createServer } from './app.js';

const cfg = configFromEnv();
const { server, close } = createServer(cfg);
server.listen(cfg.port, () => {
  const turn = cfg.turnUrls.length && cfg.turnSecret ? 'TURN on' : 'STUN only (TURN_URLS/TURN_SECRET unset)';
  console.log(`RemoteDesk connection server on :${cfg.port}, db ${cfg.dbPath}, ${turn}`);
});

let stopping = false;
for (const sig of ['SIGTERM', 'SIGINT']) {
  process.on(sig, async () => {
    if (stopping) return;
    stopping = true;
    console.log(`${sig}: shutting down`);
    await close();
    process.exit(0);
  });
}

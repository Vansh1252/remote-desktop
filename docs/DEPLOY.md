# Deploying the RemoteDesk connection server

The connection server (`server/`, contract in [PROTOCOL.md §5](PROTOCOL.md)) lets a viewer reach a
host anywhere by its 9-digit ID. `deploy/docker-compose.yml` runs three containers on one VPS:

| Service | What it does |
|---|---|
| `server` | Node app: device IDs, offer/answer relay, TURN credentials. Not exposed directly. |
| `caddy` | HTTPS on 443 with an automatic Let's Encrypt cert, the web app for phones and other browsers, reverse proxy to `server`. |
| `coturn` | STUN/TURN relay for viewers and hosts that can't connect directly. |

## 1. DNS

Create an `A` record (and an `AAAA` record if the VPS has IPv6) for your hostname, e.g.
`connect.example.com`, pointing at the VPS. IPv6 clients are rate-limited per /64 (new device IDs per
/48), because one subscriber controls a whole prefix, not one address. Wait until `dig +short connect.example.com` shows the
VPS IP. Caddy can't get a certificate before this works.

## 2. Firewall

Open these ports on the VPS and in your cloud provider's firewall:

| Port | Protocol | For |
|---|---|---|
| 80, 443 | TCP | Caddy (80 is needed for the Let's Encrypt challenge and redirects to HTTPS) |
| 3478 | UDP + TCP | STUN/TURN |
| 5349 | TCP | TURN over TLS (gets through networks that only allow TLS) |
| 49152–65535 | UDP | TURN relay ports |

With `ufw`:

```sh
sudo ufw allow 22/tcp
sudo ufw allow 80,443,3478,5349/tcp
sudo ufw allow 3478/udp
sudo ufw allow 49152:65535/udp
sudo ufw enable
```

## 3. Install and configure

On a fresh Ubuntu VPS:

```sh
curl -fsSL https://get.docker.com | sudo sh
sudo usermod -aG docker $USER && newgrp docker   # run docker (and the cron job below) without sudo
git clone <your repo url> remotedesk && cd remotedesk/deploy
cp .env.example .env
sed -i "s/^TURN_SECRET=.*/TURN_SECRET=$(openssl rand -hex 32)/" .env
nano .env        # set DOMAIN and PUBLIC_IP (and PUBLIC_IPV6, if the VPS has IPv6)
```

`.env` has four settings: `DOMAIN`, `PUBLIC_IP`, `PUBLIC_IPV6` (empty without IPv6) and `TURN_SECRET` (the server refuses
to start with the placeholder or anything under 16 characters). Docker Compose must be 2.23.1 or newer
(`docker compose version`): it writes the secret into coturn's config file, so it isn't on a command line. The server and coturn share the secret, so it never
leaves the VPS. Clients get credentials that expire after 24 hours.

`/ice` gives TURN credentials to anyone who asks (a viewer needs them before it can make an offer), so
the relay is open to anyone willing to fetch them. What bounds abuse is coturn's config: no relaying
into private networks, ~16 Mbit/s per allocation, 48 allocations per client IP (a session
holds about 1 to 6), and `--total-quota=1000` allocations in all. Lower `--total-quota` and add `--bps-capacity=<bytes/s>` to match what the VPS's
bandwidth plan can afford. A shorter credential lifetime wouldn't help (anyone can fetch fresh ones),
and coturn ends a relayed session when its credential expires, so it would cut long sessions.

If the VPS sits behind 1:1 NAT (AWS, GCP, Azure: the public IP isn't on the network interface), add
`--external-ip=<public ip>/<private ip>` to the `coturn` command in `docker-compose.yml`.

`PUBLIC_IP` and `PUBLIC_IPV6` are what the relay refuses to connect to. Otherwise a TURN client could reach services on the
VPS that its firewall is meant to hide (the relay connects from inside). If the VPS has more public addresses, add a
`--denied-peer-ip=` line for each. The price: two PCs that can *both* only reach the relay (their networks block UDP)
can't connect to each other, since that takes a relay-to-relay hop on this address.

## 4. Start

```sh
docker compose up -d
docker compose logs -f caddy     # wait for "certificate obtained successfully"
docker compose restart coturn    # coturn reads the TLS cert only at start-up
docker compose ps                # all three "running": coturn exits at once on an option it doesn't know
```

coturn uses Caddy's certificate for TURN over TLS on port 5349. When Caddy renews it (about every
60 days, starting 30 days before expiry), coturn must be restarted to pick it up. A weekly cron job does
this (it drops relayed sessions for a moment, so it runs at 04:00 on Mondays):

```sh
( crontab -l 2>/dev/null; echo "0 4 * * 1 cd $PWD && docker compose restart coturn" ) | crontab -
```

Plain TURN on 3478 keeps working without this. Only TURN over TLS on 5349 needs the current cert.

## 5. Verify

```sh
curl https://connect.example.com/health   # -> ok
curl https://connect.example.com/ice      # -> {"iceServers":[{"urls":["stun:…"]},{"urls":["turn:…",…],"username":"…:…","credential":"…"}]}
```

If `/ice` returns only the STUN entry, `TURN_SECRET` isn't reaching the `server` container.

## 6. Point the app at it

In RemoteDesk's settings, set **Connection server** to `https://connect.example.com` (no trailing
path). The host then shows its 9-digit ID, and a viewer anywhere can connect with that ID plus the
session code or password.

**Phones, tablets, Linux and Mac:** open `https://connect.example.com` in the browser. That's the web app
(`deploy/web.Dockerfile` builds it from `apps/desktop`, so it always matches the version you deployed). It views and controls
PCs by ID, or without a code once you log in to your account there. It runs whatever this server sends, so anyone who can
change files on the VPS could steal what's typed into it: keep the VPS updated and its logins few.

## Operations

- **Data**: the only state is the SQLite DB (device IDs and key hashes) in the `data` volume. It runs
  in WAL mode, so recent rows live in `remotedesk.db-wal` too: back up the whole folder, with the
  server stopped:
  `docker compose stop server && docker compose cp server:/data ./backup-$(date +%F) && docker compose start server`.
  If the DB is lost, hosts get new IDs.
- **Update**: `git pull && docker compose up -d --build`. On SIGTERM the server closes all host
  connections, and hosts reconnect on their own.
- **Update from a version without `PUBLIC_IP`**: add it to `.env` first; compose refuses to start until it's there.
- **Image and action versions** are pinned by digest or commit, so a hijacked tag can't get in, and no fix arrives by itself
  either. Dependabot (`.github/dependabot.yml`) opens a pull request for each new one on GitHub; merge it, then update as
  above. By hand: `docker buildx imagetools inspect caddy:2` prints the current digest.
- **Data retention**: a device ID unseen for `DEVICE_TTL_DAYS` (365) is deleted, so abandoned
  installs and IDs minted by abusers don't pile up. A host that comes back after that gets a new ID.
  `0` keeps IDs forever.
- **Logs**: `docker compose logs server` shows hosts coming online and going offline, with their IP.
  Keys and tokens are never logged. Caddy keeps no access log (viewers send their session code or
  password in the URL query: see the comment in `Caddyfile` before turning it on). Each container
  keeps at most 3 × 10 MB of logs.
- **Abuse limits** (env on the `server` service): `WS_PER_MIN` (60) new host connections and
  `NEW_IDS_PER_HOUR` (30) new device IDs per IP; 200 open host connections per IP; 20 offers/min and
  30 `/ice`/min per IP (IPv6: per /64). At most 10 wrong passwords per minute reach one device ID,
  from all IPs together: an unattended password can't be brute-forced by spreading guesses over
  many IPs (the price: during such an attack, password logins to that ID get 429 too; codes and account
  logins keep working). coturn caps each client IP at 48 allocations of ~16 Mbit/s, and all of them at 1000.
- **Trust**: whoever runs this server sees every session code and password viewers send, and relays
  the SDP that carries the DTLS fingerprints, so it could put itself in the middle of a session.
  Only point hosts and viewers at a server you control.
- **Scaling**: one process holds every host WebSocket in memory, so the server runs as a single
  instance. A small VPS handles thousands of hosts because media never passes through it. To run
  several instances, the online-host map and offer routing would have to move to a shared
  registry or pub/sub (for example Redis). This spot is marked `ponytail:` in `server/src/signaling.js`.
  What breaks first at very large scale (~100k hosts) is the reconnect wave after a restart: every
  host re-registers within ~30 s; each costs one indexed SELECT (no writes), so plan for it before
  then. Heartbeats are one pass over all sockets every 30 s.
  The bandwidth cost is in coturn, and only for sessions that can't connect directly.

## Local development (no Docker)

```sh
cd server && pnpm i && PORT=8090 node src/index.js
```

Then set the app's Connection server to `http://localhost:8090` (or `http://<your LAN IP>:8090` for a
second machine). Without `TURN_URLS`/`TURN_SECRET`, `/ice` returns STUN only, which is enough on a
LAN and for most home networks. Run the tests with `pnpm test`.

| Env | Default | |
|---|---|---|
| `PORT` | `8090` | |
| `DB_PATH` | `./data/remotedesk.db` | |
| `STUN_URLS` | `stun:stun.l.google.com:19302` | Comma list. Empty = no STUN entry. |
| `TURN_URLS`, `TURN_SECRET` | unset | Both needed for TURN credentials. |
| `TRUST_PROXY` | unset | `1` = take the client IP from the last `X-Forwarded-For` entry. Only set this behind your own proxy. |
| `OFFER_TIMEOUT_MS`, `REGISTER_TIMEOUT_MS`, `PING_MS` | `45000`, `10000`, `30000` | For tests. |
| `WS_PER_MIN`, `NEW_IDS_PER_HOUR` | `60`, `30` | Abuse limits per IP, see Operations. |
| `DEVICE_TTL_DAYS` | `365` | Delete IDs unseen this long. `0` = never. |

Numbers must be integers in range (e.g. `PING_MS` ≥ 1000, timeouts < 2^31): the server refuses to
start otherwise instead of quietly misbehaving.

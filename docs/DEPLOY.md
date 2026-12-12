# Deploying the RemoteDesk connection server

The connection server (`server/`, contract in [PROTOCOL.md §5](PROTOCOL.md)) lets a viewer reach a
host anywhere by its 9-digit ID. `deploy/docker-compose.yml` runs three containers on one VPS:

| Service | What it does |
|---|---|
| `server` | Node app: device IDs, offer/answer relay, TURN credentials. Not exposed directly. |
| `caddy` | HTTPS on 443 with an automatic Let's Encrypt cert, reverse proxy to `server`. |
| `coturn` | STUN/TURN relay for viewers and hosts that can't connect directly. |

## 1. DNS

Create an `A` record (plus `AAAA` if the VPS has IPv6) for your hostname, e.g.
`connect.example.com`, pointing at the VPS. Wait until `dig +short connect.example.com` shows the
VPS IP. Caddy can't get a certificate before this works.

## 2. Firewall

Open these ports on the VPS and in your cloud provider's firewall:

| Port | Protocol | For |
|---|---|---|
| 80, 443 | TCP | Caddy (80 is needed for the Let's Encrypt challenge and redirects to HTTPS) |
| 3478 | UDP + TCP | STUN/TURN |
| 5349 | TCP | TURN over TLS (gets through networks that only allow TLS) |
| 49152–49999 | UDP | TURN relay ports |

With `ufw`:

```sh
sudo ufw allow 22/tcp
sudo ufw allow 80,443,3478,5349/tcp
sudo ufw allow 3478/udp
sudo ufw allow 49152:49999/udp
sudo ufw enable
```

## 3. Install and configure

On a fresh Ubuntu VPS:

```sh
curl -fsSL https://get.docker.com | sudo sh
git clone <your repo url> remotedesk && cd remotedesk/deploy
cp .env.example .env
sed -i "s/^TURN_SECRET=.*/TURN_SECRET=$(openssl rand -hex 32)/" .env
nano .env        # set DOMAIN
```

`.env` has only two settings: `DOMAIN` and `TURN_SECRET`. The server and coturn share the secret, so
it never leaves the VPS. Clients get credentials that expire after 24 hours.

If the VPS sits behind 1:1 NAT (AWS, GCP, Azure: the public IP isn't on the network interface), add
`--external-ip=<public ip>/<private ip>` to the `coturn` command in `docker-compose.yml`.

## 4. Start

```sh
docker compose up -d
docker compose logs -f caddy     # wait for "certificate obtained successfully"
docker compose restart coturn    # coturn reads the TLS cert only at start-up
```

coturn uses Caddy's certificate for TURN over TLS on port 5349. When Caddy renews it (about every
60 days), coturn must be restarted again. A monthly cron job does this:

```sh
( crontab -l 2>/dev/null; echo "0 4 1 * * cd $PWD && docker compose restart coturn" ) | crontab -
```

Plain TURN on 3478 keeps working without this. Only TURN over TLS on 5349 needs the current cert.

## 5. Verify

```sh
curl https://connect.example.com/health   # -> ok
curl https://connect.example.com/ice      # -> {"iceServers":[{"urls":["stun:…"]},{"urls":["turn:…",…],"username":"…:rd","credential":"…"}]}
```

If `/ice` returns only the STUN entry, `TURN_SECRET` isn't reaching the `server` container.

## 6. Point the app at it

In RemoteDesk's settings, set **Connection server** to `https://connect.example.com` (no trailing
path). The host then shows its 9-digit ID, and a viewer anywhere can connect with that ID plus the
session code or password.

## Operations

- **Data**: the only state is the SQLite DB (device IDs and key hashes) in the `data` volume. Back it
  up with `docker compose cp server:/data/remotedesk.db ./backup.db`. If it's lost, hosts get new IDs.
- **Update**: `git pull && docker compose up -d --build`. On SIGTERM the server closes all host
  connections, and hosts reconnect on their own.
- **Logs**: `docker compose logs server` shows hosts coming online and going offline. Keys and
  tokens are never logged.
- **Scaling**: one process holds every host WebSocket in memory, so the server runs as a single
  instance. A small VPS handles thousands of hosts because media never passes through it. To run
  several instances, the online-host map and offer routing would have to move to a shared
  registry or pub/sub (for example Redis). This spot is marked `ponytail:` in `server/src/app.js`.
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

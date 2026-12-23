# Local setup and testing

Two processes plus a database:

| Part | Source | Local address |
|---|---|---|
| Game server (Rust) | `server/` | `127.0.0.1:8081` (HTTP and WebSocket) |
| Web client (TypeScript) | `views/` | <http://localhost:3000> |
| MySQL | Docker | `127.0.0.1:3306` |

## Prerequisites

- [rustup](https://rustup.rs). `server/rust-toolchain.toml` selects the required nightly, which rustup downloads on the first build.
- Node.js and npm (tested with Node 18.20)
- Docker
- Free ports: 3000, 3306 and 8081

## Setup (once)

Run every block from the repository root.

### 1. Start MySQL

```sh
docker run -d --name tankwager-mysql \
  -e MYSQL_ROOT_PASSWORD=localdev \
  -e MYSQL_DATABASE=polyfight_dev \
  -p 127.0.0.1:3306:3306 \
  mysql:8.4
```

The server creates its `USERS` table itself. After a reboot, use `docker start tankwager-mysql`.

### 2. Create `server/tokens.txt`

```sh
cat > server/tokens.txt <<'EOF'
MYSQL_IP= 127.0.0.1:3306
MYSQL_PASSWORD= localdev
FIREBASE_API_KEY= placeholder
PROXY_API_KEY= placeholder
EOF
```

Keep the `KEY= value` format, including the space after `=`. The file is gitignored; never commit real keys. Placeholders are enough for guest play.

### 3. Install client dependencies

```sh
npm install --legacy-peer-deps
```

The flag is required: `uglifyjs-webpack-plugin` declares webpack 4, but the project uses webpack 5.

## Run

**Terminal 1, server.** Start it from `server/`, because it reads `tokens.txt` and `script.json` from the current directory.

```sh
cd server && cargo run --release --locked
```

**Terminal 2, client.**

```sh
PROD=false npm run build && npm run serve
```

`PROD=false` overrides `.env`, which is set to production. The "written outside of output.path" webpack warnings are harmless.

Open <http://localhost:3000>. After changing client code, rebuild and refresh. After changing server code, restart the server.

> Avoid `npm start` and `npm run start:dev` for local work. They run `shuffler.js`, which increments `BUILD_ID` in both client and server source, so the server must then be rebuilt too. They also use the `PROD` value from `.env`.

## Test

There are no automated tests, so use these checks.

### API

```sh
curl -i http://127.0.0.1:8081/servers
curl -i http://127.0.0.1:8081/leaderboard
```

Both should return `200`. `/servers` should list one `FFA` server.

### Gameplay

1. Open <http://localhost:3000> and close the two first-visit popups.
2. Enter a name and click **Play as guest**. Your tank appears.
3. Move with WASD, aim with the mouse, and shoot with left click or Space.
4. Press K to level up.
5. Press Enter, type a message, and press Enter again. It appears above your tank.
6. Run the `/servers` check again: `player_count` is `1`. Close the tab and it returns to `0`.

For multiplayer, open a second browser window and join with another name.

### What needs real credentials

Google login, creating sandboxes, 1v1 and ELO need a real `FIREBASE_API_KEY` for the Firebase project configured in `views/public/index.html`, with `localhost` as an authorized domain. These have not been tested locally.

The wallet, escrow and payout features described in the README are not in this repository.

## Troubleshooting

| Symptom | Fix |
|---|---|
| `Unable to read file` or `NotFound` panic at startup | Start the server from `server/`, and check that `tokens.txt` and `script.json` exist there. |
| `Could not initialise database connection` or `Could not get connection from pool` | MySQL is not ready or the password differs. Check `docker logs tankwager-mysql`. |
| `Address already in use` | Find the process with `lsof -nP -iTCP:8081 -sTCP:LISTEN`. To change the port, edit `PORT` in `server/src/utils/config.rs` and `SERVER_URLS` in `views/ts/const/consts.ts`. |
| `#![feature] may not be used on the stable release channel` | Run cargo from `server/` so the pinned toolchain applies. |
| npm `ERESOLVE` error | Use `--legacy-peer-deps`. |
| Client stays on "Connecting..." | Check that the server is running, you opened `localhost` or `127.0.0.1` (not a LAN address), and the client was rebuilt. |
| A script gets `ECONNREFUSED ::1:8081` | The server listens on IPv4 only. Use `127.0.0.1`. |

## Stop and clean up

Press Ctrl+C in both terminals, then:

```sh
docker stop tankwager-mysql
```

To delete the local database as well, run `docker rm tankwager-mysql`.

## Before deploying

- Set `PRODUCTION` to `true` in `server/src/utils/config.rs`. It selects the `polyfight_prod` database and reads client IPs from Cloudflare's `cf-connecting-ip` header; game connections without that header fail.
- The server port changed from 8080 to 8081. Update the reverse proxy or change `PORT` back.
- Build the client with `PROD=true`.

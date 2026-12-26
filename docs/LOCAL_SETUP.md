# Local setup and testing

Two processes plus a database:

| Part | Source | Local address |
|---|---|---|
| Game server (Rust) | `server/` | `127.0.0.1:8081` (HTTP and WebSocket) |
| Web client (TypeScript) | `views/` | <http://localhost:3000> |
| MySQL | Docker | `127.0.0.1:3306` |

Playing as a guest needs no accounts, keys or test data. Wallet and Google login are optional extras, described under [Test](#test).

## 1. Install the tools

These commands are for macOS with [Homebrew](https://brew.sh). On other systems, install the same tools from their own sites.

```sh
xcode-select --install                # C compiler and Git; reports an error if already installed
brew install node@24 && brew link --force --overwrite node@24
brew install --cask docker-desktop    # then open Docker Desktop once and wait until it is running
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

Skip any tool you already have. Then open a new terminal and check them:

```sh
git --version && cc --version && node -v && npm -v && rustup --version && docker info --format '{{.ServerVersion}}'
```

| Tool | Used for | Version |
|---|---|---|
| Rust, through rustup | Game server | `nightly-2024-07-20`, downloaded automatically on the first build |
| Node.js and npm | Web client | Tested with Node 18.20 and 24 |
| Docker | MySQL 8.4 | Any recent version |
| C compiler | Some Rust libraries | Xcode Command Line Tools |
| OpenSSL command | Server tests only | Included with macOS |

You also need about 5 GB of free disk space, an internet connection for the first build, and free ports 3000, 3306 and 8081. This should print nothing:

```sh
lsof -nP -iTCP:3000 -iTCP:3306 -iTCP:8081 -sTCP:LISTEN
```

## 2. Get the code

The current code is on the `gh-pages` branch.

```sh
git clone -b gh-pages git@github.com:sergkor/tankwager.git
cd tankwager
```

Run every later block from this folder, the repository root.

## 3. Create the database

```sh
docker run -d --name tankwager-mysql \
  -e MYSQL_ROOT_PASSWORD=localdev \
  -e MYSQL_DATABASE=tankwager_dev \
  -p 127.0.0.1:3306:3306 \
  mysql:8.4
```

Wait until it accepts connections, usually under a minute:

```sh
until docker exec tankwager-mysql mysql -h127.0.0.1 -uroot -plocaldev -e 'SELECT 1' >/dev/null 2>&1; do sleep 1; done; echo ready
```

There is nothing to import. The server creates its tables (`USERS`, `ACCOUNTS`, `SESSIONS`, `POT_MATCHES` and `POT_SEATS`) when it starts, and the arena when it runs. Accounts appear when players log in.

If the container already exists, for example after a reboot, run `docker start tankwager-mysql` instead.

## 4. Create the settings file

```sh
cat > server/tokens.txt <<'EOF'
MYSQL_IP= 127.0.0.1:3306
MYSQL_PASSWORD= localdev
ALLOWED_ORIGINS= http://localhost:3000,http://127.0.0.1:3000
GOOGLE_CLIENT_ID=
EOF
```

| Setting | Local value |
|---|---|
| `MYSQL_IP`, `MYSQL_PASSWORD` | Must match the container above. `MYSQL_USER` is not needed locally, where it defaults to `root` |
| `ALLOWED_ORIGINS` | Sites players may log in from, separated by commas |
| `GOOGLE_CLIENT_ID` | Empty hides Google login. See [Google login](#google-login) to turn it on |
| `SETTLER_URL`, `SETTLER_SECRET` | Leave both out to play without USDC. Otherwise the address and `SHARED_SECRET` of the [signing service](../settler/README.md). The server does not start with only one of them |

Write one `KEY= value` per line. The file is gitignored; never commit real keys. No other file needs filling in: `server/script.json` is in the repository, and `.env` is not needed.

## 5. Install the client libraries

```sh
npm install --legacy-peer-deps
```

The flag is required: `uglifyjs-webpack-plugin` declares webpack 4, but the project uses webpack 5.

## 6. Run

**Terminal 1, server.** Start it from `server/`, because it reads `tokens.txt` and `script.json` from the current directory.

```sh
cd server && cargo run --release --locked
```

The first build downloads Rust and all libraries, so it takes a few minutes. The server is ready when <http://127.0.0.1:8081/servers> lists one `FFA` server.

**Terminal 2, client.**

```sh
PROD=false npm run build && npm run serve
```

`PROD=false` makes a development build even if you have an `.env` file that says otherwise. Check that `serve` prints port 3000: it picks another port if that one is taken, and login then fails. The "written outside of output.path" webpack warnings are harmless.

Open <http://localhost:3000>, close the two popups and click **Play as guest**.

Next time, you only need `docker start tankwager-mysql` and the two terminal commands. After changing client code, rebuild and refresh. After changing server code, restart the server.

> Avoid `npm start` and `npm run start:dev` for local work. They run `shuffler.js`, which increments `BUILD_ID` in both client and server source, so the server must then be rebuilt too. They also use the `PROD` value from `.env`.

## Test

### Automated tests

The server tests need the MySQL container. They use a separate `tankwager_test` database.

```sh
(cd server && cargo test --locked -- --include-ignored)
```

The browser tests need the server and client running. They use throwaway wallets and take a few minutes, because some tests wait for a forfeit. They need an internet connection, to fetch the client's libraries once per run. They also simulate Google with a local test key, so put these lines in `server/tokens.txt` in place of `GOOGLE_CLIENT_ID=` and restart the server first:

```
GOOGLE_CLIENT_ID= e2e.apps.googleusercontent.com
GOOGLE_KEYS_URL= http://127.0.0.1:3999/
```

With these lines, real Google logins do not work. Remove `GOOGLE_KEYS_URL` afterwards. Run one browser test suite at a time; two at once can overload the machine and time out.

```sh
(cd e2e && npm install && npx playwright install chromium && npm test)
```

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

To try a free 1v1, open **1v1**, click **Invite a player**, then **Create invitation**, and open the link in a second browser profile. Accept there, then both click **Play** and tick **Ready**. Tabs of one profile count as the same player, so they cannot play each other.

### What each login unlocks

| Signed in with | Arena, sandboxes and free 1v1 invitations | Registered name, ELO and ranked 1v1 |
|---|---|---|
| Nothing | Yes | No |
| Google or a wallet | Yes | Yes |

A guest can host one sandbox per IP address. One IP address can have 5 running free games at a time, counted by the address of the player who invited, and 3 counted by the address of the player who accepted. Linking a wallet and a Google login merges two accounts, but not if both already have a name.

### Wallet login

1. Install a browser wallet such as MetaMask. An empty account is enough; logging in is free.
2. Click **Connect wallet**, approve the connection and sign the message.
3. Choose a player name. **Log out** appears.
4. Reload the page. You should still be logged in.

To try a 1v1 by hand, log in with a different wallet in a second browser profile.

### Google login

1. In the [Google Cloud console](https://console.cloud.google.com/auth/clients), create an OAuth client of type **Web application**. If you have no project yet, first follow steps 1 and 2 of "Google login" in [DEPLOYMENT.md](DEPLOYMENT.md#google-login).
2. Under **Authorized JavaScript origins**, add `http://localhost` and `http://localhost:3000`. No redirect address or client secret is needed.
3. Set `GOOGLE_CLIENT_ID` in `server/tokens.txt` to the client ID, remove any `GOOGLE_KEYS_URL` line, and restart the server.
4. Open <http://localhost:3000> (not `127.0.0.1`), click **Sign in with Google** and use Google's button. Then choose a player name.
5. Click **Connect wallet**. This links the wallet. Google alone now signs in to the same account.

### Games for USDC

The browser tests play complete games on a local chain, without real wallets:

1. Install [Foundry](https://getfoundry.sh), then build the contract and the [signing service](../settler/README.md):

   ```sh
   (cd contracts && npm ci && forge build)
   (cd settler && npm ci && npm run build)
   ```

2. Add these lines to `server/tokens.txt` and restart the server. The secret is only for these tests:

   ```
   SETTLER_URL= http://127.0.0.1:8090
   SETTLER_SECRET= browser-tests-only-0123456789abcdef
   ```

3. With the server and client running, and no other signing service on port 8090:

   ```sh
   (cd e2e && npm run test:pots)
   ```

   This takes about 6 minutes, because two games end when a player leaves. Afterwards, remove the two lines.

To play by hand with a browser wallet, deploy the contract to Base Sepolia as in [contracts/README.md](../contracts/README.md#deploy-to-base-sepolia), start the signing service, and use its `SHARED_SECRET` as `SETTLER_SECRET`. Each player needs a little Base Sepolia ETH and test USDC from [Circle's faucet](https://faucet.circle.com). Then open **1v1** and click **Play for USDC**.

## Troubleshooting

| Symptom | Fix |
|---|---|
| `Unable to read file` or `NotFound` panic at startup | Start the server from `server/`, and check that `tokens.txt` and `script.json` exist there. |
| `Could not initialise database connection` or `Could not get connection from pool` | MySQL is not ready or the password differs. Check `docker logs tankwager-mysql`. |
| `Address already in use` | Find the process with `lsof -nP -iTCP:8081 -sTCP:LISTEN`. To change the port, edit `PORT` in `server/src/utils/config.rs` and `SERVER_URLS` in `views/ts/const/consts.ts`. |
| `#![feature] may not be used on the stable release channel` | Run cargo from `server/` so the pinned toolchain applies. |
| npm `ERESOLVE` error | Use `--legacy-peer-deps`. |
| Client stays on "Connecting..." | Check that the server is running, you opened `localhost` or `127.0.0.1` (not a LAN address), and the client was rebuilt. |
| `403` "This origin is not allowed." | Add the exact address in the browser bar (scheme, host and port) to `ALLOWED_ORIGINS` in `server/tokens.txt`, then restart the server. |
| "Could not fetch Google's keys" in the server log | The server cannot reach `www.googleapis.com`, or `GOOGLE_KEYS_URL` is still set. |
| Google reports that the origin is not allowed | Add the address to the OAuth client's JavaScript origins. Changes can take a few minutes. |
| Database errors about the `google_id` column | The local database predates Google login. Run `docker rm -fv tankwager-mysql` and start again from "Create the database". This deletes all local accounts. |
| `Unknown database 'tankwager_dev'` | The local database was created under the project's old name. Run `docker rm -fv tankwager-mysql` and start again from "Create the database". This deletes all local accounts. |
| A script gets `ECONNREFUSED ::1:8081` | The server listens on IPv4 only. Use `127.0.0.1`. |

## Stop and clean up

Press Ctrl+C in both terminals, then:

```sh
docker stop tankwager-mysql
```

To delete the container and all local accounts as well, run `docker rm -v tankwager-mysql`.

## Deploying

See [DEPLOYMENT.md](DEPLOYMENT.md).

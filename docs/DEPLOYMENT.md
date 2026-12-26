# Deployment

| Part | Address | Host |
|---|---|---|
| Web client | `https://tankwager.win` | GitHub Pages, published from the `gh-pages` branch |
| Game server and MySQL | `https://api.tankwager.win` | Your VPS |

Both must stay under `tankwager.win`. Browsers do not send the login cookie between unrelated sites, so login would fail on a `github.io` address.

## Web client

Every push to `gh-pages` that changes the client runs `.github/workflows/pages.yml`. It makes the production build and publishes `views/public`. The `client.js` in the repository is a development build and is not published.

### Set up once

1. In the repository on GitHub, open **Settings > Pages** and set **Source** to **GitHub Actions**.
2. In **Settings > Environments > github-pages**, make sure `gh-pages` is an allowed deployment branch.
3. In **Settings > Pages**, set **Custom domain** to `tankwager.win`.
4. In Cloudflare, add these DNS records, all set to **Proxied** (orange cloud). Players then get Cloudflare's certificate.

   | Type | Name | Value |
   |---|---|---|
   | A | `@` | `185.199.108.153`, `185.199.109.153`, `185.199.110.153` and `185.199.111.153` (four records) |
   | CNAME | `www` | `sergkor.github.io` |
   | A | `api` | The VPS address |

5. In Cloudflare, under **SSL/TLS**:
   - Set the encryption mode to **Full**. Do not use **Full (strict)** for the whole domain: GitHub cannot issue a certificate for a proxied domain, so the game page would stop working.
   - In **Edge Certificates**, turn on **Always Use HTTPS**. Logging in does not work from an `http://` address.
6. In the **Actions** tab, open the latest run and choose **Re-run all jobs** if it failed before Pages was turned on.

## Game server

Do these in order on the VPS:

1. Build the server and create its settings file, as described in [Build the server](#build-the-server).
2. Set up the database, as described in [MySQL database](#mysql-database).
3. Start the server, as described in [Run it with systemd](#run-it-with-systemd).
4. Set up the nginx proxy, as described in [nginx proxy](#nginx-proxy).
5. For Google login, create a client ID as described in [Google login](#google-login).
6. Open port 443 and block 8081 in the firewall, because the server listens on all interfaces.

## Build the server

These commands are for Debian or Ubuntu. Run them as your own user, not as `root`. The build takes a few minutes and needs about 3 GB of free disk space and 2 GB of free memory.

1. Install the build tools and Rust, then open a new terminal:

   ```sh
   sudo apt update && sudo apt install -y git curl build-essential pkg-config libssl-dev
   curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
   ```

2. Create an account for the server that nobody can log in to, and download the code:

   ```sh
   sudo useradd --system --home-dir /opt/tankwager --shell /usr/sbin/nologin tankwager
   sudo install -d -m 755 -o "$USER" /opt/tankwager
   git clone -b gh-pages https://github.com/sergkor/tankwager.git /opt/tankwager
   ```

3. Create the settings file. Only you can change it, and only you and the server can read it:

   ```sh
   cd /opt/tankwager/server
   sudo install -m 640 -o "$USER" -g tankwager /dev/null tokens.txt
   nano tokens.txt
   ```

   ```
   MYSQL_IP= 127.0.0.1:3306
   MYSQL_DATABASE= tankwager_prod
   MYSQL_USER= tankwager
   MYSQL_PASSWORD= <from the MySQL section>
   ALLOWED_ORIGINS= https://tankwager.win
   GOOGLE_CLIENT_ID= <your client ID, or empty to hide Google login>
   ```

4. Turn on production mode and build. Production mode requires a separate MySQL user, uses the `tankwager_prod` database unless `MYSQL_DATABASE` names another, and restricts login cookies to HTTPS:

   ```sh
   cd /opt/tankwager/server
   sed -i 's/PRODUCTION: bool = false/PRODUCTION: bool = true/' src/utils/config.rs
   grep 'PRODUCTION: bool = true' src/utils/config.rs && cargo build --release --locked
   ```

## MySQL database

The game server works only with MySQL (tested with 8.4), not Microsoft SQL Server. It logs in as the user `tankwager`, which can only use the game's own database. In production the server refuses to start as `root`. MySQL runs in its own Docker container, separate from any other sites on the VPS.

These commands are for Debian or Ubuntu. MySQL needs about 1 GB of free memory.

1. Install Docker, and check that port 3306 is free:

   ```sh
   sudo apt update && sudo apt install -y docker.io openssl
   sudo ss -ltn 'sport = :3306'
   ```

   If the second command lists a listener, another MySQL is already running, often one from a hosting control panel. Leave it alone and use `127.0.0.1:3307:3306` in step 3 and `127.0.0.1:3307` in step 4.

2. Create random passwords for `root` and `tankwager`. Do this only once, because MySQL keeps the ones it was first started with:

   ```sh
   sudo install -d -m 700 /etc/tankwager
   sudo install -m 600 /dev/null /etc/tankwager/mysql.env
   sudo tee /etc/tankwager/mysql.env >/dev/null <<EOF
   MYSQL_ROOT_PASSWORD=$(openssl rand -hex 32)
   MYSQL_DATABASE=tankwager_prod
   MYSQL_USER=tankwager
   MYSQL_PASSWORD=$(openssl rand -hex 32)
   EOF
   sudo sed -i 's/^ *//' /etc/tankwager/mysql.env
   ```

   To use another database name, change `MYSQL_DATABASE` in this file before step 3. Use only letters, digits and underscores.

   `root` is only for backups and maintenance. If you choose your own passwords, use only letters and digits. Other characters can break the connection address.

3. Start MySQL. On the first start it creates the database and the `tankwager` user. It restarts by itself after a crash or reboot, and keeps its data in the `tankwager-mysql-data` volume:

   ```sh
   sudo docker run -d --name tankwager-mysql \
     --restart unless-stopped \
     --env-file /etc/tankwager/mysql.env \
     -v tankwager-mysql-data:/var/lib/mysql \
     -p 127.0.0.1:3306:3306 \
     mysql:8.4
   ```

   Keep `127.0.0.1:` in the port. Without it, Docker opens MySQL to the internet, even if the firewall blocks the port.

4. Print the database, user and password lines and copy them into `/opt/tankwager/server/tokens.txt`, next to the address:

   ```sh
   sudo sed -nE 's/^(MYSQL_DATABASE|MYSQL_USER|MYSQL_PASSWORD)=/\1= /p' /etc/tankwager/mysql.env
   ```

   ```
   MYSQL_IP= 127.0.0.1:3306
   MYSQL_DATABASE= tankwager_prod
   MYSQL_USER= tankwager
   MYSQL_PASSWORD= <the password>
   ```

5. The game server creates its own tables, so there is nothing to import. After [starting it](#run-it-with-systemd), check them:

   ```sh
   sudo docker exec tankwager-mysql sh -c 'MYSQL_PWD=$MYSQL_ROOT_PASSWORD mysql -uroot -e "SHOW TABLES" "$MYSQL_DATABASE"'
   ```

   Expected: `ACCOUNTS`, `SESSIONS` and `USERS`.

### Switching an existing database from root

If MySQL was already set up with only `root`, add the user without losing data. If your database has another name, replace `tankwager_prod` below. This prints the two lines for `server/tokens.txt`:

```sh
PASSWORD=$(openssl rand -hex 32)
sudo docker exec -i tankwager-mysql sh -c 'MYSQL_PWD=$MYSQL_ROOT_PASSWORD mysql -uroot' <<EOF
CREATE USER 'tankwager'@'%' IDENTIFIED BY '$PASSWORD';
GRANT ALL PRIVILEGES ON tankwager_prod.* TO 'tankwager'@'%';
EOF
printf 'MYSQL_USER= tankwager\nMYSQL_PASSWORD= %s\n' "$PASSWORD"
```

Replace the old `MYSQL_PASSWORD` line, then restart the game server.

### Backups

Create `/etc/cron.daily/tankwager-backup`. It makes one backup a day and keeps 14 days:

```bash
#!/bin/bash
set -euo pipefail
umask 077
dir=/var/backups/tankwager
mkdir -p "$dir"
file="$dir/$(date +%F).sql.gz"
docker exec tankwager-mysql sh -c \
  'MYSQL_PWD=$MYSQL_ROOT_PASSWORD exec mysqldump --single-transaction -uroot "$MYSQL_DATABASE"' \
  | gzip > "$file.tmp"
mv "$file.tmp" "$file"
find "$dir" -name '*.sql.gz' -mtime +14 -delete
```

Turn it on and make the first backup:

```sh
sudo chmod 755 /etc/cron.daily/tankwager-backup
sudo /etc/cron.daily/tankwager-backup && sudo ls -lh /var/backups/tankwager
```

Copy the backups to another machine regularly, because these are lost if the VPS is.

To restore one, stop the game server first with `sudo systemctl stop tankwager`, and start it again afterwards. This replaces the current accounts, names and ELO with those in the backup:

```sh
sudo gunzip -c /var/backups/tankwager/<date>.sql.gz \
  | sudo docker exec -i tankwager-mysql sh -c 'MYSQL_PWD=$MYSQL_ROOT_PASSWORD mysql -uroot "$MYSQL_DATABASE"'
```

| Symptom | Fix |
|---|---|
| `Could not initialise database connection` or `Could not get connection from pool` | MySQL is still starting, or the address in `server/tokens.txt` is wrong. Check `sudo docker logs tankwager-mysql`. |
| `Access denied for user 'tankwager'` | The user does not exist, or the password in `server/tokens.txt` differs from the one MySQL was first started with. |
| `Set MYSQL_USER in tokens.txt to a MySQL user other than root.` | Add `MYSQL_USER= tankwager` to `server/tokens.txt`. |
| `Unknown database 'tankwager_dev'` | The server was built with `PRODUCTION` set to `false`. |
| `Access denied` for a database, or `Unknown database` | `MYSQL_DATABASE` in `server/tokens.txt` differs from the one MySQL was first started with. |

## Run it with systemd

systemd starts the game server when the VPS boots and restarts it if it stops.

1. Create `/etc/systemd/system/tankwager.service`:

   ```ini
   [Unit]
   Description=Tankwager game server
   Wants=network-online.target
   After=network-online.target docker.service
   # Keeps retrying while MySQL is still starting.
   StartLimitIntervalSec=0

   [Service]
   User=tankwager
   Group=tankwager
   # The server reads tokens.txt and script.json from this folder.
   WorkingDirectory=/opt/tankwager/server
   ExecStart=/opt/tankwager/server/target/release/tankwager
   Restart=always
   RestartSec=5
   LimitNOFILE=65536

   # The server only reads files, so it gets no write access.
   NoNewPrivileges=yes
   ProtectSystem=strict
   ProtectHome=yes
   PrivateTmp=yes
   PrivateDevices=yes

   [Install]
   WantedBy=multi-user.target
   ```

2. Start it, now and on every boot:

   ```sh
   sudo systemctl daemon-reload
   sudo systemctl enable --now tankwager
   ```

3. Check it:

   ```sh
   systemctl status tankwager --no-pager
   curl http://127.0.0.1:8081/servers
   ```

   Expected: `active (running)`, and a list with one `FFA` server.

| To | Run |
|---|---|
| Follow the log | `sudo journalctl -u tankwager -f` |
| Restart, for example after changing `tokens.txt` | `sudo systemctl restart tankwager` |
| Stop until the next boot | `sudo systemctl stop tankwager` |

Restarting disconnects everyone and ends running matches and sandboxes. Accounts, names and saved ELO are kept.

### Updating the server

```sh
cd /opt/tankwager
git checkout -- server/src/utils/config.rs
git pull --ff-only
cd server
sed -i 's/PRODUCTION: bool = false/PRODUCTION: bool = true/' src/utils/config.rs
grep 'PRODUCTION: bool = true' src/utils/config.rs && cargo build --release --locked \
  && sudo systemctl restart tankwager
```

The old version keeps running during the build, and nothing restarts if the build fails.

| Symptom | Fix |
|---|---|
| `status` shows `activating (auto-restart)` | The server stops right after starting. The reason is in `sudo journalctl -u tankwager -n 50`. |
| `Unable to read tokens.txt.` | The file is missing, or the server may not read it. Run `sudo chown "$USER":tankwager tokens.txt && chmod 640 tokens.txt` in `/opt/tankwager/server`. |
| `status=203/EXEC` | The build did not finish, or the path in `ExecStart` is wrong. |
| `Address already in use` | Something else uses port 8081. Find it with `sudo ss -ltnp 'sport = :8081'`. |

## Google login

Google login is optional: with an empty `GOOGLE_CLIENT_ID`, the button is hidden. It needs a client ID from Google, which is free. The ID is public, not a secret.

1. Open the [Google Cloud console](https://console.cloud.google.com/), sign in with the account that should own the game, and create a project, for example `tankwager`.

2. Open **Google Auth Platform** ([direct link](https://console.cloud.google.com/auth/overview)), choose **Get started** and fill in:

   | Field | Value |
   |---|---|
   | App name | `Tankwager` |
   | User support email | An address you are happy for players to see |
   | Audience | **External** |
   | Contact information | Your email, for messages from Google |

3. On the **Branding** page, set the home page to `https://tankwager.win` and add `tankwager.win` as an authorized domain. Google also asks for a privacy policy link on the same domain. The game does not have that page yet.

4. Leave the **Data Access** page as it is. The game uses only basic sign-in and stores only Google's account ID, so no extra scopes are needed.

5. On the **Clients** page, choose **Create client**:
   - **Application type:** Web application
   - **Name:** `Tankwager website`
   - **Authorized JavaScript origins:** `https://tankwager.win`, with no path or slash at the end
   - **Authorized redirect URIs:** leave empty

   Copy the client ID, which ends in `.apps.googleusercontent.com`. Ignore the client secret: the game does not use it.

6. On the **Audience** page, choose **Publish app**. While the status is **Testing**, sign-in is meant only for the test users you list there. Google may ask you to verify the brand before it shows your app name and logo.

7. On the VPS, set the ID in `server/tokens.txt`, make sure there is no `GOOGLE_KEYS_URL` line, and restart the game server:

   ```
   GOOGLE_CLIENT_ID= 1234567890-abc123.apps.googleusercontent.com
   ```

8. Check that the server uses it and can reach Google's keys. Run the second command on the VPS:

   ```sh
   curl https://api.tankwager.win/auth/config
   curl -s -o /dev/null -w '%{http_code}\n' https://www.googleapis.com/oauth2/v3/certs
   ```

   The first should show your client ID, and the second `200`.

9. Open <https://tankwager.win>, click **Sign in with Google** and use Google's button. **Log out** appears and you can choose a player name.

For local testing, create a second client in the same project with the origins `http://localhost` and `http://localhost:3000`, so the live client does not accept local addresses. Then follow "Google login" in [LOCAL_SETUP.md](LOCAL_SETUP.md#google-login).

| Symptom | Fix |
|---|---|
| The Google button is missing | `GOOGLE_CLIENT_ID` is empty or the server was not restarted. Check `/auth/config`. |
| Google reports `origin_mismatch` or that the origin is not allowed | The origin must be exactly `https://tankwager.win`. Changes can take from 5 minutes to a few hours. |
| Google says access is blocked or the app is being tested | Publish the app on the **Audience** page, or add the player as a test user. |
| "Could not load Google sign-in" | An ad blocker or privacy extension is blocking `accounts.google.com`. |
| "Could not log in. Please try again." and "Could not fetch Google's keys" in the server log | The VPS cannot reach `www.googleapis.com`. |
| "Sign-in expired. Please try again." | The dialog was open for more than 5 minutes, the server restarted meanwhile, or its client ID or clock is wrong. |

## nginx proxy

Players connect to Cloudflare, Cloudflare connects to nginx on port 443, and nginx forwards everything to the game server on port 8081, including WebSocket connections. nginx must run on the same machine as the game server, which only trusts player addresses sent from there.

These commands are for Debian or Ubuntu. If a hosting control panel manages nginx on the VPS, add the site and certificate through the panel instead. Otherwise the panel may overwrite your changes.

1. In Cloudflare, open **SSL/TLS > Origin Server** and choose **Create Certificate**. Keep the suggested names (`tankwager.win` and `*.tankwager.win`) and the PEM format. Leave the page open, because the private key is shown only once.

   Only Cloudflare trusts this certificate, so the `api` DNS record must stay **Proxied**.

2. Install nginx and save the certificate and key on the VPS:

   ```sh
   sudo apt update && sudo apt install -y nginx curl
   sudo install -d -m 700 /etc/nginx/ssl
   sudo install -m 600 /dev/null /etc/nginx/ssl/tankwager.key
   sudo nano /etc/nginx/ssl/tankwager.pem   # paste "Origin Certificate"
   sudo nano /etc/nginx/ssl/tankwager.key   # paste "Private Key"
   ```

   Never commit the key or send it to anyone.

3. Save Cloudflare's addresses, so nginx accepts player addresses only from Cloudflare:

   ```sh
   { curl -fsS https://www.cloudflare.com/ips-v4; echo; curl -fsS https://www.cloudflare.com/ips-v6; echo; } \
     | sed -n 's/..*/set_real_ip_from &;/p' | sudo tee /etc/nginx/cloudflare-ips.conf
   ```

   Expected: about 20 lines such as `set_real_ip_from 173.245.48.0/20;`. The list rarely changes. If it does, repeat this command and reload nginx.

4. Create `/etc/nginx/sites-available/tankwager`:

   ```nginx
   # Keeps WebSocket upgrades and closes other connections normally.
   map $http_upgrade $tankwager_connection {
       default upgrade;
       ""      close;
   }

   server {
       listen 443 ssl;
       listen [::]:443 ssl;
       server_name api.tankwager.win;

       ssl_certificate     /etc/nginx/ssl/tankwager.pem;
       ssl_certificate_key /etc/nginx/ssl/tankwager.key;
       ssl_protocols       TLSv1.2 TLSv1.3;

       # Uses the player's address in place of Cloudflare's.
       include /etc/nginx/cloudflare-ips.conf;
       real_ip_header CF-Connecting-IP;

       location / {
           proxy_pass http://127.0.0.1:8081;
           proxy_http_version 1.1;

           proxy_set_header Host $host;
           proxy_set_header Upgrade $http_upgrade;
           proxy_set_header Connection $tankwager_connection;

           # Replaces any value the player sent.
           proxy_set_header X-Real-IP $remote_addr;

           # Sends game updates immediately and keeps quiet connections open.
           proxy_buffering off;
           proxy_read_timeout 1h;
           proxy_send_timeout 1h;
       }
   }
   ```

   Do not add CORS headers here. The game server sends them, and duplicates make browsers reject the response.

5. Turn the site on:

   ```sh
   sudo ln -s /etc/nginx/sites-available/tankwager /etc/nginx/sites-enabled/tankwager
   sudo nginx -t && sudo systemctl reload nginx
   ```

6. In Cloudflare, make it check the certificate for this address only. Under **Rules**, create a **Configuration Rule** where **Hostname** equals `api.tankwager.win`, and set **SSL** to **Full (strict)**. Under **Network**, make sure **WebSockets** is on.

7. With the game server running, check both kinds of connection from another machine:

   ```sh
   curl -i https://api.tankwager.win/servers
   ID=$(curl -s https://api.tankwager.win/servers | grep -o '"id":"[^"]*"' | head -1 | cut -d'"' -f4)
   curl -i --http1.1 --max-time 5 "https://api.tankwager.win/scoring?id=$ID" \
     -H 'Origin: https://tankwager.win' -H 'Connection: Upgrade' -H 'Upgrade: websocket' \
     -H 'Sec-WebSocket-Version: 13' -H 'Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ=='
   ```

   The first should return `200` and list one `FFA` server. The second should start with `101 Switching Protocols`, then time out after 5 seconds. Then open <https://tankwager.win> and click **Play as guest**.

| Symptom | Fix |
|---|---|
| `502 Bad Gateway` from nginx | The game server is not running, or not on port 8081. |
| Cloudflare error `521` or `522` | nginx is not running, or the firewall blocks port 443. |
| Cloudflare error `526` | For `api`, nginx is not using the origin certificate, or it has expired. For `tankwager.win`, the whole domain is set to **Full (strict)**; set it to **Full**. |
| A browser warns about the certificate | The `api` record is **DNS only**. Set it to **Proxied**. |
| A login page or another site appears | Another nginx site or a control panel is answering. Check `server_name` with `sudo nginx -T`. |
| `/servers` works but the game does not connect | The `Upgrade` and `Connection` lines are missing, or **WebSockets** is off in Cloudflare. |
| `403` "This origin is not allowed." | Set `ALLOWED_ORIGINS= https://tankwager.win` in `server/tokens.txt` and restart the game server. |

## Games for USDC

Optional. Without the two settings in step 5, players see nothing about USDC and everything else works.

**Use this only with test money.** The contract is not audited, and the signing service refuses every network except Base Sepolia and local test chains.

1. Deploy the contract as described in [contracts/README.md](../contracts/README.md#deploy-to-base-sepolia), on your own computer. Note the contract's address and the signer's private key.

2. Create one more wallet with `cast wallet new`. It pays for recording results. Send it a little Base Sepolia ETH, for example 0.01.

3. On the VPS, install Node.js 18 or newer, then build the service. It gets its own user, so that the game server cannot read its keys:

   ```sh
   node --version
   sudo useradd --system --no-create-home --shell /usr/sbin/nologin tankwager-settler
   cd /opt/tankwager/settler
   npm ci && npm run build
   install -m 640 .env.example .env
   sudo chown "$USER":tankwager-settler .env
   openssl rand -hex 32   # for SHARED_SECRET
   nano .env
   ```

   Fill in every setting. The comments in the file explain them. Never commit this file or send it to anyone.

4. Create `/etc/systemd/system/tankwager-settler.service`. If `command -v node` does not print `/usr/bin/node`, change that path. It must not be in a home folder:

   ```ini
   [Unit]
   Description=Tankwager signing service
   Wants=network-online.target
   After=network-online.target
   StartLimitIntervalSec=0

   [Service]
   User=tankwager-settler
   Group=tankwager-settler
   WorkingDirectory=/opt/tankwager/settler
   EnvironmentFile=/opt/tankwager/settler/.env
   ExecStart=/usr/bin/node dist/settler/src/main.js
   Restart=always
   RestartSec=5

   NoNewPrivileges=yes
   ProtectSystem=strict
   ProtectHome=yes
   PrivateTmp=yes
   PrivateDevices=yes

   [Install]
   WantedBy=multi-user.target
   ```

   Start it:

   ```sh
   sudo systemctl daemon-reload
   sudo systemctl enable --now tankwager-settler
   sudo journalctl -u tankwager-settler -n 5 --no-pager
   ```

   Expected: `Signing for 0x...` with the address of your contract. The service listens on this machine only, so nginx and the firewall need no change.

5. Add the same secret to `server/tokens.txt`, and restart the game server:

   ```
   SETTLER_URL= http://127.0.0.1:8090
   SETTLER_SECRET= <the value of SHARED_SECRET>
   ```

   ```sh
   sudo systemctl restart tankwager
   curl https://api.tankwager.win/pots/config
   ```

   Expected: `"enabled":true` and the address of your contract after `"escrow"`.

6. Play one game with two of your own wallets, and claim. Each needs a little Base Sepolia ETH and test USDC from [Circle's faucet](https://faucet.circle.com).

**Keep it running.** After an update, build the service again (`npm ci && npm run build`) and restart it with `sudo systemctl restart tankwager-settler`. Restarting the game server makes running games for USDC a draw, and both players keep their money.

**To turn it off**, call `pause()` on the contract from the owner's wallet first. Players can then start no new games. Remove the two settings only after all games are over, because the game server needs them to record results. Until then, count the open ones:

```sh
sudo docker exec tankwager-mysql sh -c 'MYSQL_PWD=$MYSQL_ROOT_PASSWORD mysql -uroot "$MYSQL_DATABASE" \
  -e "SELECT status, COUNT(*) FROM POT_MATCHES GROUP BY status"'
```

Only `settled` and `cancelled` may remain, apart from `new` ones that nobody paid for. Players can always claim directly from the contract, for example on BaseScan.

| Symptom | Fix |
|---|---|
| `"escrow":null` in `/pots/config` | The service is not running, the secrets differ, or the network is unavailable. Check both logs. |
| The game server stops with a message about `SETTLER_URL` | Set both settings, or neither. |
| Players are asked to send the result themselves | The wallet of `GAS_PRIVATE_KEY` has no ETH. Its address is in the service's first log line. |
| `status=203/EXEC` for the service | The path of `node` in `ExecStart` is wrong. |

## Releasing changes

The client and server deploy separately. When a change affects both, or changes `BUILD_ID`, update the server and push the client together. Players with the page already open need to reload it.

To move the server, change `SERVER_URLS` in `views/ts/const/consts.ts`.

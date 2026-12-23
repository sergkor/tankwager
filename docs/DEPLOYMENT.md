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
4. In Cloudflare, add these DNS records. Use **DNS only** (grey cloud) for the first two rows so GitHub can issue its certificate.

   | Type | Name | Value |
   |---|---|---|
   | A | `@` | `185.199.108.153`, `185.199.109.153`, `185.199.110.153` and `185.199.111.153` (four records) |
   | CNAME | `www` | `sergkor.github.io` |
   | A | `api` | The VPS address |

5. When GitHub has issued the certificate, turn on **Enforce HTTPS**.
6. In the **Actions** tab, open the latest run and choose **Re-run all jobs** if it failed before Pages was turned on.

## Game server

1. Set `PRODUCTION` to `true` in `server/src/utils/config.rs`. It selects the `polyfight_prod` database and restricts login cookies to HTTPS.
2. Create the `polyfight_prod` database, with a strong password. MySQL must not be reachable from the internet.
3. Set these in `server/tokens.txt`, along with `MYSQL_IP`, `MYSQL_PASSWORD` and `PROXY_API_KEY`:

   ```
   ALLOWED_ORIGINS= https://tankwager.win
   GOOGLE_CLIENT_ID= <your client ID, or empty to hide Google login>
   ```

4. For Google login, add `https://tankwager.win` to the OAuth client's JavaScript origins. The server needs outbound access to `www.googleapis.com`.
5. Run a reverse proxy on the same machine that serves `api.tankwager.win` over HTTPS and forwards to `127.0.0.1:8081`, including WebSocket upgrades. It must set `X-Real-IP` to the client address, replacing any value the client sent. For example, with [Caddy](https://caddyserver.com), which also gets the certificate:

   ```
   api.tankwager.win {
       reverse_proxy 127.0.0.1:8081 {
           header_up X-Real-IP {remote_host}
       }
   }
   ```

   Keep the `api` DNS record on **DNS only**. Behind Cloudflare's proxy, this setup would see Cloudflare's address instead of the player's.
6. Open ports 80 and 443 and block 8081 in the firewall, because the server listens on all interfaces.

## Releasing changes

The client and server deploy separately. When a change affects both, or changes `BUILD_ID`, update the server and push the client together. Players with the page already open need to reload it.

To move the server, change `SERVER_URLS` in `views/ts/const/consts.ts`.

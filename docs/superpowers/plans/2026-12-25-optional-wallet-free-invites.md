# Optional Wallet and Free Invitations Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Let everyone play sandboxes and free 1v1 invitations without a wallet, and let Google players have a name, ELO and ranked matchmaking.

**Architecture:** Guests get a random token in an `HttpOnly` cookie; their public ID is a hash of it, so the server stores nothing. Invitations live in memory in their own module and lock. A waiting host holds a WebSocket open, and accepting creates the same 1v1 game server that matchmaking uses, with ELO changes turned off.

**Tech Stack:** Rust `nightly-2024-07-20`, axum 0.7, MySQL 8.4, TypeScript, SweetAlert2 11, Playwright.

**Spec:** `docs/superpowers/specs/2026-12-25-optional-wallet-usdc-pots-design.md`, part 1 of its build order.

## Global Constraints

- Arena, sandboxes and free 1v1 invites: everybody. Name, saved ELO and ranked matchmaking: any login. Nothing in this part needs a wallet.
- Free invite games never change ELO.
- The guest cookie is `HttpOnly`, `SameSite=Strict`, and `Secure` in production. The token never reaches other players. Guest IDs start with `guest:` and are never written to the database.
- An IP address can host one guest sandbox at a time.
- Linking two accounts: if neither has a name, keep the wallet account; if one has, keep that one; if both have, `409` and nothing changes.
- A listed invitation is hidden while its host is disconnected. It expires 10 minutes after the host leaves.
- No new dependencies. Database calls never run while a lock is held.
- Work on `gh-pages`. **Do not push:** a push that touches `views/**` publishes the live site.
- Commit messages end with `Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>`.
- Rust style: opening braces of items on their own line, one import per line. TypeScript style: snake_case members, braces on their own line.

## Commands

| Purpose | Command, from the repository root |
|---|---|
| Database | `docker start tankwager-mysql` |
| Server tests | `(cd server && cargo test --locked -- --include-ignored)` |
| One server test | `(cd server && cargo test --locked NAME -- --include-ignored)` |
| Client type check and build | `PROD=false npm run build` |
| Run | `(cd server && cargo run --release --locked)` and `npm run serve`, in two terminals |
| Browser tests | `(cd e2e && npm test)`. Needs both processes and the two `GOOGLE_` test lines from `docs/LOCAL_SETUP.md` in `server/tokens.txt` |

## File Structure

| File | Responsibility |
|---|---|
| `server/src/auth/guest.rs` (new) | Guest token, cookie and public ID |
| `server/src/auth/session.rs` | Generic cookie helpers |
| `server/src/auth/mod.rs` | `require_session`, `player_or_guest` |
| `server/src/auth/account.rs` | The new linking rule |
| `server/src/auth/routes.rs` | `guest_id` in `/auth/config` |
| `server/src/invites/mod.rs` (new) | In-memory invitation store. No I/O |
| `server/src/invites/routes.rs` (new) | HTTP endpoints and the host's waiting socket |
| `server/src/server.rs` | Access rules, `TankInfo::parse`, `match_server` |
| `server/src/game/server.rs` | `rated` and `host_ip` |
| `views/ts/rendering/invites.ts` (new) | Every invitation dialog and the open games list |
| `views/ts/auth/session.ts`, `views/ts/connection/websocket.ts`, `views/ts/rendering/elements.ts` | Unlocking, entering a match |

---

### Task 1: Linking keeps the account that has a name

**Files:**
- Modify: `server/src/auth/account.rs` (`try_link` and tests)

**Interfaces:**
- Consumes: `DatabaseContext::register_name(pool: &Pool, id: &str, name: &str) -> mysql::Result<bool>`
- Produces: `account::link` keeps its signature. A registered name means a row in `USERS`.

This comes first: once Google players can register, the old rule would delete their name and ELO.

- [ ] **Step 1: Write the failing test.** Add to `mod tests` in `account.rs`:

```rust
    #[test]
    #[ignore = "needs the local MySQL container"]
    fn the_registered_account_survives_and_two_conflict()
    {
        let pool = test_pool();
        let register =
            |uid: &str| assert!(DatabaseContext::register_name(&pool, uid, &random_hex::<6>()).unwrap());

        for current_is_google in [true, false] {
            for (wallet_named, google_named) in [(false, false), (true, false), (false, true), (true, true)] {
                let (wallet, google) = (wallet(), google());
                let wallet_uid = log_in(&pool, &wallet).unwrap();
                let google_uid = log_in(&pool, &google).unwrap();
                if wallet_named {
                    register(&wallet_uid);
                }
                if google_named {
                    register(&google_uid);
                }

                let outcome = if current_is_google {
                    link(&pool, &google_uid, &wallet)
                } else {
                    link(&pool, &wallet_uid, &google)
                }
                .unwrap();

                if wallet_named && google_named {
                    assert_eq!(outcome, Conflict);
                    assert_eq!(log_in(&pool, &wallet).unwrap(), wallet_uid);
                    assert_eq!(log_in(&pool, &google).unwrap(), google_uid);
                } else {
                    let kept = if google_named { &google_uid } else { &wallet_uid };
                    assert_eq!(outcome, Linked(kept.clone()));
                    assert_eq!(log_in(&pool, &wallet).unwrap(), *kept);
                    assert_eq!(log_in(&pool, &google).unwrap(), *kept);
                }
            }
        }
    }
```

- [ ] **Step 2: Run it.** `(cd server && cargo test --locked the_registered_account -- --include-ignored)`
Expected: FAIL, because the wallet account is kept although only the Google account has a name.

- [ ] **Step 3: Implement.** In `try_link`, replace everything from the comment `// One account has only a wallet and the other only Google.` to the end of the function with:

```rust
    // One account has only a wallet and the other only Google. Locking the rows, or the gaps
    // where they would be, stops either player from registering a name until this is done.
    let registered: Vec<String> = tx.exec(
        "SELECT id FROM USERS WHERE id IN (:mine, :other) FOR UPDATE",
        params! { "mine" => &mine.uid, "other" => &other.uid },
    )?;
    let has_name = |account: &Account| registered.contains(&account.uid);
    let keep_mine = match (has_name(&mine), has_name(&other)) {
        // Each has a name and ELO of its own, and one would be lost.
        (true, true) => return Ok(LinkOutcome::Conflict),
        (false, false) => mine.wallet.is_some(),
        (mine_has_name, _) => mine_has_name,
    };
    let (keep, remove) = if keep_mine { (mine, other) } else { (other, mine) };

    tx.exec_drop(
        "DELETE FROM ACCOUNTS WHERE uid = :uid",
        params! { "uid" => &remove.uid },
    )?;
    tx.exec_drop(
        "DELETE FROM SESSIONS WHERE uid = :uid",
        params! { "uid" => &remove.uid },
    )?;
    tx.exec_drop(
        "UPDATE ACCOUNTS SET wallet = :wallet, google_id = :google_id WHERE uid = :uid",
        params! {
            "wallet" => keep.wallet.or(remove.wallet),
            "google_id" => keep.google_id.or(remove.google_id),
            "uid" => &keep.uid,
        },
    )?;
    tx.commit()?;
    Ok(LinkOutcome::Linked(keep.uid))
}
```

- [ ] **Step 4: Run all account tests.** `(cd server && cargo test --locked auth::account -- --include-ignored)`
Expected: PASS, including `the_wallet_account_survives_with_its_name` and `simultaneous_links_leave_one_owner`.

- [ ] **Step 5: Commit**

```bash
git add server/src/auth/account.rs
git commit -m "feat: keep the named account when linking logins" -m "Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>"
```

---

### Task 2: Guest identity and login without a wallet

**Files:**
- Create: `server/src/auth/guest.rs`
- Modify: `server/src/auth/session.rs`, `server/src/auth/mod.rs`, `server/src/auth/routes.rs`, `server/src/server.rs`

**Interfaces:**
- Produces:
  - `session::cookie_value(headers: &HeaderMap, name: &str) -> Option<String>`
  - `session::build_cookie(name: &str, token: &str, lifetime: i64, secure: bool) -> String`
  - `guest::id_from(headers: &HeaderMap) -> Option<String>`
  - `guest::issue(secure: bool) -> (String, String)`: the public ID and the `Set-Cookie` value
  - `guest::is_guest(uid: &str) -> bool`
  - `auth::Player { uid: String, cookie: Option<String> }`
  - `auth::player_or_guest(auth: &Arc<AuthState>, headers: &HeaderMap) -> Result<Player, StatusCode>`
  - `auth::require_session(auth, headers) -> Result<String, (StatusCode, &'static str)>`, replacing `require_wallet`
  - `/auth/config` returns `{google_client_id, guest_id}`

- [ ] **Step 1: Write `guest.rs` with its tests.**

```rust
use hyper::HeaderMap;
use sha2::{
    Digest,
    Sha256,
};

use super::{
    random_hex,
    session::{
        build_cookie,
        cookie_value,
        SESSION_LIFETIME,
    },
};

const COOKIE_NAME: &str = "guest";
/// Account IDs are plain hex, so a guest can never have the ID of an account.
const PREFIX: &str = "guest:";

/// Other players see this ID. It does not reveal the token that proves it.
fn public_id(token: &str) -> String
{
    let hash = hex::encode(Sha256::digest(token.as_bytes()));
    format!("{PREFIX}{}", &hash[..32])
}

/// The guest ID of a request, if the browser already has one.
pub fn id_from(headers: &HeaderMap) -> Option<String>
{
    cookie_value(headers, COOKIE_NAME)
        .filter(|token| token.len() == 64 && token.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .map(|token| public_id(&token))
}

/// Creates a guest. Returns their ID and the `Set-Cookie` value that proves it.
pub fn issue(secure: bool) -> (String, String)
{
    let token = random_hex::<32>();
    let cookie = build_cookie(COOKIE_NAME, &token, SESSION_LIFETIME, secure);
    (public_id(&token), cookie)
}

pub fn is_guest(uid: &str) -> bool
{
    uid.starts_with(PREFIX)
}

#[cfg(test)]
mod tests
{
    use super::*;

    #[test]
    fn guests_keep_their_id_without_revealing_the_token()
    {
        let (id, cookie) = issue(true);
        assert!(is_guest(&id));
        assert!(!is_guest(&random_hex::<16>()));
        assert!(cookie.contains("HttpOnly; SameSite=Strict") && cookie.ends_with("; Secure"));

        let pair = cookie.split(';').next().unwrap();
        let token = pair.strip_prefix("guest=").unwrap();
        assert!(!id.contains(token) && !token.contains(id.strip_prefix(PREFIX).unwrap()));

        let mut headers = HeaderMap::new();
        assert_eq!(id_from(&headers), None);
        headers.insert("cookie", format!("session=abc; {pair}").parse().unwrap());
        assert_eq!(id_from(&headers), Some(id));
        headers.insert("cookie", "guest=short".parse().unwrap());
        assert_eq!(id_from(&headers), None);
    }
}
```

Add `pub mod guest;` after `pub mod google;` in `auth/mod.rs`.

- [ ] **Step 2: Run it.** `(cd server && cargo test --locked guests_keep)`
Expected: FAIL to compile, `build_cookie` and `cookie_value` are missing.

- [ ] **Step 3: Generalise the cookie helpers.** In `session.rs`, replace `cookie` and `token_from` with:

```rust
/// Builds a `Set-Cookie` value. An empty token with a zero lifetime clears the cookie.
pub fn build_cookie(name: &str, token: &str, lifetime: i64, secure: bool) -> String
{
    let secure = if secure { "; Secure" } else { "" };
    format!("{name}={token}; HttpOnly; SameSite=Strict; Path=/; Max-Age={lifetime}{secure}")
}

/// Builds the `Set-Cookie` value of a session.
pub fn cookie(token: &str, lifetime: i64, secure: bool) -> String
{
    build_cookie(COOKIE_NAME, token, lifetime, secure)
}

/// Reads one cookie of a request. Empty values count as missing.
pub fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String>
{
    headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(key, value)| *key == name && !value.is_empty())
        .map(|(_, value)| value.to_string())
}

/// Reads the session token from a request's cookies.
pub fn token_from(headers: &HeaderMap) -> Option<String>
{
    cookie_value(headers, COOKIE_NAME)
}
```

Change the comment on `Session::has_wallet` to `/// Whether the player has linked a wallet.`

- [ ] **Step 4: Run it again.** Expected: PASS. Also run `cargo test --locked cookies_are_locked_down`: PASS.

- [ ] **Step 5: Write the failing access tests.** In the tests of `routes.rs`, change the import `require_wallet` to `player_or_guest` and `require_session` (one per line), and replace the test `only_players_with_a_wallet_are_unlocked` with:

```rust
    #[tokio::test]
    #[ignore = "needs the local MySQL container"]
    async fn any_login_is_enough_and_guests_get_an_identity()
    {
        let auth = Arc::new(AuthState {
            pool: test_pool(),
            origins: Vec::new(),
            secure: false,
            challenges: Default::default(),
            google: None,
        });
        let mut headers = HeaderMap::new();
        let refused = require_session(&auth, &headers).await;
        assert_eq!(refused.unwrap_err().0, StatusCode::UNAUTHORIZED);

        let guest = player_or_guest(&auth, &headers).await.unwrap();
        let guest_cookie = guest.cookie.unwrap().split(';').next().unwrap().to_string();
        headers.insert("cookie", guest_cookie.parse().unwrap());
        let again = player_or_guest(&auth, &headers).await.unwrap();
        assert_eq!((again.uid, again.cookie), (guest.uid, None));
        assert!(require_session(&auth, &headers).await.is_err());

        for login in [
            Login::Google(random_hex::<10>()),
            Login::Wallet(format!("0x{}", random_hex::<20>())),
        ] {
            let uid = account::log_in(&auth.pool, &login).unwrap();
            let token = session::create_session(&auth.pool, &uid, 60).unwrap();
            headers.insert("cookie", format!("{guest_cookie}; session={token}").parse().unwrap());
            assert_eq!(require_session(&auth, &headers).await.unwrap(), uid);
            assert_eq!(player_or_guest(&auth, &headers).await.unwrap().uid, uid);
        }
    }
```

In `google_login_can_be_turned_off`, change the expected config to `json!({ "google_client_id": null, "guest_id": null })`.

- [ ] **Step 6: Implement.** In `auth/mod.rs`, replace `require_wallet` with:

```rust
/// Somebody who plays: a logged-in player or a guest.
pub struct Player
{
    pub uid: String,
    /// The `Set-Cookie` value to send if the guest is new.
    pub cookie: Option<String>,
}

/// The request's player. Gives browsers without a login or guest ID a new guest ID.
pub async fn player_or_guest(
    auth: &Arc<AuthState>,
    headers: &HeaderMap,
) -> Result<Player, StatusCode>
{
    if let Some(session) = current_session(auth, headers).await? {
        return Ok(Player { uid: session.uid, cookie: None });
    }
    if let Some(uid) = guest::id_from(headers) {
        return Ok(Player { uid, cookie: None });
    }
    let (uid, cookie) = guest::issue(auth.secure);
    Ok(Player { uid, cookie: Some(cookie) })
}

/// The player ID of the request's session. Fails for guests.
pub async fn require_session(
    auth: &Arc<AuthState>,
    headers: &HeaderMap,
) -> Result<String, (StatusCode, &'static str)>
{
    match current_session(auth, headers).await {
        Ok(Some(session)) => Ok(session.uid),
        Ok(None) => Err((StatusCode::UNAUTHORIZED, "Sign in to unlock this.")),
        Err(status) => Err((status, "Something went wrong. Please try again.")),
    }
}
```

In `routes.rs`, add `guest` to the `super::{...}` import, and change the config response and handler:

```rust
#[derive(serde::Serialize)]
struct ConfigResponse
{
    google_client_id: Option<String>,
    /// The browser's guest ID, or `None` if it does not have one yet.
    guest_id: Option<String>,
}
```

```rust
async fn config(
    Extension(auth): Extension<Arc<AuthState>>,
    headers: HeaderMap,
) -> Json<ConfigResponse>
{
    Json(ConfigResponse {
        google_client_id: auth.google.as_ref().map(|google| google.client_id.clone()),
        guest_id: guest::id_from(&headers),
    })
}
```

In `server.rs`, rename `require_wallet` to `require_session` in the import, `connect_1v1_client`, `/register` and `/create_server`. Task 3 changes `/create_server` again.

- [ ] **Step 7: Run.** `(cd server && cargo test --locked auth -- --include-ignored)`
Expected: PASS.

- [ ] **Step 8: Commit**

```bash
git add server/src
git commit -m "feat: let any login register, and give guests an identity" -m "Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>"
```

---

### Task 3: Sandboxes for everyone

**Files:**
- Modify: `server/src/server.rs` (`connect_scoring_client`, `/create_server`), `server/src/game/server.rs` (`GameServer`)

**Interfaces:**
- Consumes: `player_or_guest`, `guest::id_from`, `guest::is_guest`
- Produces:
  - `GameServer.host_ip: Option<String>`, set only for guests' sandboxes
  - `fn hosting_refusal(game_servers: &HashMap<String, GameServer>, uid: &str, ip: &str) -> Option<&'static str>` in `server.rs`
  - A public test helper `server::tests::test_ws_server() -> WebSocketServer`

- [ ] **Step 1: Write the failing test.** At the end of `server.rs`:

```rust
#[cfg(test)]
pub mod tests
{
    use super::*;
    use crate::connection::apis::tests::test_pool;

    /// A WebSocket server without clients, connected to the test database.
    pub fn test_ws_server() -> WebSocketServer
    {
        WebSocketServer {
            ws_clients: HashMap::new(),
            counter: 0,
            ticks: 0,
            db: DatabaseContext {
                pool: test_pool(),
                leaderboard: Default::default(),
            },
            ranked_clients: Default::default(),
            ranked_requests: HashMap::new(),
        }
    }

    fn sandbox(host: &str, host_ip: Option<&str>) -> GameServer
    {
        let config = GameServerConfig {
            arena_size: 2500.0,
            wanted_shape_count: 0,
            disabled_flags: Vec::new(),
            game_mode: GameMode::Sandbox,
            private: false,
            max_players: 50,
            allowed_uids: Vec::new(),
            bot_count: 0,
        };
        let mut game_server = GameServer::new(config, Some(host.to_string()));
        game_server.host_ip = host_ip.map(str::to_string);
        game_server
    }

    #[test]
    fn players_host_one_sandbox_and_guests_one_per_address()
    {
        let game_servers = HashMap::from([
            ("a".to_string(), sandbox("guest:1", Some("192.0.2.1"))),
            ("b".to_string(), sandbox("account", None)),
        ]);
        let allowed = |uid, ip| hosting_refusal(&game_servers, uid, ip).is_none();

        assert!(!allowed("guest:1", "192.0.2.9"));
        assert!(!allowed("guest:2", "192.0.2.1"));
        assert!(allowed("guest:2", "192.0.2.2"));
        assert!(!allowed("account", "192.0.2.2"));
        assert!(allowed("other account", "192.0.2.1"));
    }
}
```

In the tests of `game/server.rs`, delete the local `ws_server` function and its now unused imports, and add `use crate::server::tests::test_ws_server as ws_server;`.

- [ ] **Step 2: Run it.** `(cd server && cargo test --locked players_host_one)`
Expected: FAIL to compile, `host_ip` and `hosting_refusal` are missing.

- [ ] **Step 3: Implement.** In `GameServer`, after `host_uid`, add the field, and `host_ip: None,` in `GameServer::new`:

```rust
    /// The IP of the host if they are a guest, who can host one sandbox per address.
    pub host_ip: Option<String>,
```

In `server.rs`, import `guest` and `player_or_guest` from `auth` and `SET_COOKIE` from `hyper::header`, and add above `impl Server`:

```rust
/// Why a player cannot host another sandbox, or `None` if they can.
fn hosting_refusal(
    game_servers: &HashMap<String, GameServer>,
    uid: &str,
    ip: &str,
) -> Option<&'static str>
{
    let hosts = |game_server: &GameServer| game_server.host_uid.as_deref() == Some(uid);
    if game_servers.values().any(hosts) {
        return Some("You are already hosting another sandbox.");
    }
    let same_address = |game_server: &GameServer| game_server.host_ip.as_deref() == Some(ip);
    if guest::is_guest(uid) && game_servers.values().any(same_address) {
        return Some("A guest on your network is already hosting a sandbox. Sign in to host another.");
    }
    None
}
```

In the `/create_server` route:

1. Add `ConnectInfo(addr): ConnectInfo<SocketAddr>,` as the first extractor.
2. Replace the `let uid = match require_session...` block and the `for` loop over `full_server.game_servers`, keeping the `let mut full_server` line between them, with:

```rust
                    let player = match player_or_guest(&auth, &headers).await
                    {
                        Ok(player) => player,
                        Err(status) =>
                        {
                            return Response::builder()
                                .status(status)
                                .body("Something went wrong. Please try again.".to_string())
                                .unwrap();
                        }
                    };
                    let uid = player.uid;
                    let ip = client_ip(addr.ip(), &headers, PRODUCTION);

                    let mut full_server = server.lock_with_timeout().await;

                    if let Some(refusal) = hosting_refusal(&full_server.game_servers, &uid, &ip)
                    {
                        return Response::builder()
                            .status(StatusCode::BAD_REQUEST)
                            .body(refusal.to_string())
                            .unwrap();
                    }
```

3. Replace `let mut game_server = GameServer::new(config, Some(uid));` with:

```rust
                    let host_ip = guest::is_guest(&uid).then_some(ip);
                    let mut game_server = GameServer::new(config, Some(uid));
                    game_server.host_ip = host_ip;
```

4. Replace the final `Response::builder()` expression with:

```rust
                    let mut response = Response::builder()
                        .status(StatusCode::OK)
                        .header("Content-Type", "application/json");
                    if let Some(cookie) = player.cookie
                    {
                        response = response.header(SET_COOKIE, cookie);
                    }
                    response.body(serde_json::to_string(&server_info).unwrap()).unwrap()
```

In `connect_scoring_client`, replace the `let (uid, has_wallet) = match ...` block with:

```rust
    let mut uid = match current_session(&auth, &headers).await {
        Ok(Some(session)) => session.uid,
        Ok(None) => String::new(),
        Err(status) => return status.into_response(),
    };
```

Inside `if let Some(game_server) = ...`, replace the whole `if game_server.host_uid.is_some() && !has_wallet { ... }` block and its comment with:

```rust
            // Guests need their ID to host a sandbox or take a 1v1 seat. In the arena they stay
            // anonymous, so that one browser can play in several tabs.
            let is_arena =
                game_server.host_uid.is_none() && game_server.config.allowed_uids.is_empty();
            if uid.is_empty() && !is_arena {
                uid = guest::id_from(&headers).unwrap_or_default();
            }
```

- [ ] **Step 4: Run.** `(cd server && cargo test --locked -- --include-ignored)`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add server/src
git commit -m "feat: open sandboxes to guests" -m "Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>"
```

---

### Task 4: 1v1 games that do not change ELO

**Files:**
- Modify: `server/src/server.rs`, `server/src/connection/wss.rs` (`incoming_1v1_connection`), `server/src/game/server.rs`

**Interfaces:**
- Produces:
  - `TankInfo::parse(identity: u8, build: &[u8]) -> Option<TankInfo>`
  - `RankedRequest::new(tanks: [TankInfo; 6], user_data: UserData) -> RankedRequest`
  - `RankedRequest::elo(&self) -> f64`: average over the chosen tanks' categories
  - `pub fn match_server(players: [RankedRequest; 2], rated: bool) -> GameServer`
  - `GameServer.rated: bool`, `true` by default

- [ ] **Step 1: Write the failing tests.** In `server.rs` tests:

```rust
    /// A player with six basic tanks.
    pub fn test_player(uid: &str) -> RankedRequest
    {
        let tank = TankInfo::parse(EntityIdentityIds::BasicTank as u8, &[0; 9]).unwrap();
        let user_data = UserData {
            id: uid.to_string(),
            name: uid.to_string(),
            elo: [Glicko2Rating::default(); TankCategories::COUNT - 1],
        };
        RankedRequest::new([tank; 6], user_data)
    }

    #[test]
    fn illegal_tanks_and_builds_are_refused()
    {
        let basic = EntityIdentityIds::BasicTank as u8;
        assert!(TankInfo::parse(basic, &[7, 7, 7, 7, 5, 0, 0, 0, 0]).is_some());
        assert!(TankInfo::parse(basic, &[7, 7, 7, 7, 6, 0, 0, 0, 0]).is_none(), "34 points");
        assert!(TankInfo::parse(basic, &[255; 9]).is_none());
        assert!(TankInfo::parse(basic, &[0; 8]).is_none());
        assert!(TankInfo::parse(EntityIdentityIds::Square as u8, &[0; 9]).is_none());
        assert!(TankInfo::parse(255, &[0; 9]).is_none());
        assert_eq!(test_player("a").elo(), 1500.0);
    }
```

In `game/server.rs` tests:

```rust
    #[test]
    #[ignore = "needs the local MySQL container"]
    fn only_rated_rounds_change_elo()
    {
        use crate::server::{
            match_server,
            tests::test_player,
        };

        for rated in [true, false] {
            let mut ws_server = ws_server();
            let mut game = match_server([test_player("a"), test_player("b")], rated);
            let ids = ["a", "b"].map(|uid| {
                game.add_player(None, -1, String::new(), String::new(), uid.to_string())
            });
            for (id, alive) in ids.into_iter().zip([true, false]) {
                if let GenericEntity::Tank(t) = &mut *game.entities[&id].borrow_mut() {
                    t.is_in_1v1 = true;
                    t.base_entity.alive = alive;
                }
            }
            tick(&mut game, &mut ws_server);

            let GameMode::Ranked(players) = &game.config.game_mode else { panic!() };
            assert_eq!(players["a"].score_1v1, 1);
            assert_eq!(players["b"].identity_idx, 1);
            assert_eq!(players["a"].elo() > 1500.0, rated);
            assert_eq!(players["b"].elo() < 1500.0, rated);
        }
    }
```

- [ ] **Step 2: Run.** `(cd server && cargo test --locked illegal_tanks)`
Expected: FAIL to compile.

- [ ] **Step 3: Implement in `server.rs`.** Below `RankedRequest`:

```rust
impl TankInfo
{
    /// Checks a tank and build chosen by a player.
    pub fn parse(identity: u8, build: &[u8]) -> Option<TankInfo>
    {
        let id: EntityIdentityIds = identity.try_into().ok()?;
        let identity: EntityIdentity = id.try_into().ok()?;
        let build: [u8; UpgradeStats::COUNT] = build.try_into().ok()?;

        let within_limits = build
            .iter()
            .zip(identity.max_stat_investments)
            .all(|(stat, max)| *stat <= max);
        let points: u32 = build.iter().map(|stat| *stat as u32).sum();
        let legal = identity.category != TankCategories::Illegal && within_limits && points <= 33;
        legal.then_some(TankInfo { identity: id, build })
    }
}

impl RankedRequest
{
    pub fn new(tanks: [TankInfo; 6], user_data: UserData) -> Self
    {
        RankedRequest {
            tanks,
            score_1v1: 0,
            identity_idx: 0,
            user_data,
        }
    }

    /// The player's average rating over the categories of their chosen tanks.
    pub fn elo(&self) -> f64
    {
        let rating = |tank: &TankInfo| {
            let identity: EntityIdentity = tank.identity.try_into().unwrap();
            self.user_data.elo[identity.category as usize].rating
        };
        self.tanks.iter().map(rating).sum::<f64>() / self.tanks.len() as f64
    }
}

/// Creates the arena for a 1v1. Only rated games change ELO.
pub fn match_server(players: [RankedRequest; 2], rated: bool) -> GameServer
{
    let players: HashMap<String, RankedRequest> = players
        .into_iter()
        .map(|player| (player.user_data.id.clone(), player))
        .collect();
    let config = GameServerConfig {
        arena_size: 2500.0,
        wanted_shape_count: 0,
        disabled_flags: vec![Inputs::LevelUp, Inputs::SwitchTank, Inputs::GodMode],
        private: true,
        max_players: 2,
        allowed_uids: players.keys().cloned().collect(),
        game_mode: GameMode::Ranked(players),
        bot_count: 0,
    };
    let mut game_server = GameServer::new(config, None);
    game_server.rated = rated;
    game_server
}
```

In `WebSocketServer::tick`, replace the block computing `avg_elo` with `let avg_elo = request.elo();`. Replace everything from `let mut map = HashMap::new();` through `game_servers.insert(id.clone(), game_server);` with:

```rust
                let players = [
                    request.clone(),
                    self.ranked_requests.get(&other_uid).unwrap().clone(),
                ];

                deletions.push(uid.clone());
                deletions.push(other_uid.clone());

                let id = randstr!(16);
                game_servers.insert(id.clone(), match_server(players, true));
```

- [ ] **Step 4: Use `parse` in `wss.rs`.** In `incoming_1v1_connection`, replace the `for i in 0..6 { ... }` loop with:

```rust
        for tank in tanks.iter_mut() {
            let mut choice = [0; 1 + UpgradeStats::COUNT];
            for byte in choice.iter_mut() {
                let Ok(value) = stream.read_u8() else {
                    continue 'block;
                };
                *byte = value;
            }
            let Some(parsed) = TankInfo::parse(choice[0], &choice[1..]) else {
                continue 'block;
            };
            *tank = parsed;
        }
```

and the `RankedRequest { ... }` literal with `RankedRequest::new(tanks, user_data.clone().unwrap())`.

- [ ] **Step 5: Implement `rated` in `game/server.rs`.** Add to `GameServer`, with `rated: true,` in `new`:

```rust
    /// Whether 1v1 rounds change ELO.
    pub rated: bool,
```

Add above `impl GameServer`:

```rust
/// The ratings of a round's winner and loser afterwards. Unrated rounds change nothing.
fn rate_round(
    rated: bool,
    winner: &Glicko2Rating,
    loser: &Glicko2Rating,
) -> (Glicko2Rating, Glicko2Rating)
{
    if !rated {
        return (*winner, *loser);
    }
    glicko2(winner, loser, &skillratings::Outcomes::WIN, &Glicko2Config::new())
}
```

At the start of `tick`, after `self.ticks += 1;`, add `let rated = self.rated;`. Replace the three `glicko2(` calls in `tick` with `rate_round(rated, &player_one, &player_two)`, and delete the `let config = Glicko2Config::new();` lines that become unused. In the `ArenaState::Closing` branch, save only rated games:

```rust
                    if rated && let GameMode::Ranked(map) = &mut self.config.game_mode {
```

- [ ] **Step 6: Run.** `(cd server && cargo test --locked -- --include-ignored)`
Expected: PASS. Then `grep -n 'glicko2(' server/src/game/server.rs` shows only the call in `rate_round`.

- [ ] **Step 7: Commit**

```bash
git add server/src
git commit -m "feat: support 1v1 games that do not change ELO" -m "Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>"
```

---

### Task 5: The invitation store

**Files:**
- Create: `server/src/invites/mod.rs`
- Modify: `server/src/main.rs` (add `mod invites;` after `mod game;`)

**Interfaces:**
- Consumes: `RankedRequest`, `server::tests::test_player`
- Produces:
  - `Seat { player: RankedRequest, registered: bool }`
  - `InviteView { id, host_name: String, host_elo: Option<u32>, listed, mine, host_online: bool }` (serialisable)
  - `InviteStore: Default` with
    `create(&mut self, host: Seat, listed: bool, ip: String, now: Instant) -> Option<String>`,
    `view(&mut self, id: &str, uid: Option<&str>, now: Instant) -> Option<InviteView>`,
    `open_games(&mut self, uid: Option<&str>, now: Instant) -> Vec<InviteView>`,
    `wait(&mut self, id: &str, uid: &str, now: Instant) -> Option<UnboundedReceiver<String>>`,
    `left(&mut self, id: &str, now: Instant)`,
    `accept(&mut self, id: &str, uid: &str, now: Instant) -> Result<Accepted, AcceptError>`,
    `cancel(&mut self, id: &str, uid: &str) -> bool`
  - `Accepted { host: Seat, notify: UnboundedSender<String> }`; send the game server ID through `notify`
  - `AcceptError::{NotFound, OwnInvite, HostAway}`

- [ ] **Step 1: Write the failing tests** at the end of `invites/mod.rs`:

```rust
#[cfg(test)]
mod tests
{
    use super::*;
    use crate::server::tests::test_player;

    fn seat(uid: &str) -> Seat
    {
        Seat { player: test_player(uid), registered: !uid.starts_with("guest:") }
    }

    fn create(store: &mut InviteStore, uid: &str, listed: bool, now: Instant) -> String
    {
        store.create(seat(uid), listed, uid.to_string(), now).unwrap()
    }

    #[test]
    fn the_first_to_accept_gets_the_seat()
    {
        let (mut store, now) = (InviteStore::default(), Instant::now());
        let id = create(&mut store, "host", true, now);
        assert_eq!(store.accept(&id, "a", now).err(), Some(AcceptError::HostAway));

        let mut games = store.wait(&id, "host", now).unwrap();
        assert_eq!(store.accept(&id, "host", now).err(), Some(AcceptError::OwnInvite));
        let accepted = store.accept(&id, "a", now).ok().unwrap();
        assert_eq!(accepted.host.player.user_data.id, "host");
        accepted.notify.send("game".to_string()).unwrap();
        assert_eq!(games.try_recv().unwrap(), "game");
        assert_eq!(store.accept(&id, "b", now).err(), Some(AcceptError::NotFound));
    }

    #[test]
    fn only_listed_games_with_a_present_host_are_shown()
    {
        let (mut store, now) = (InviteStore::default(), Instant::now());
        let listed = create(&mut store, "host", true, now);
        let hidden = create(&mut store, "guest:1", false, now);
        assert!(store.open_games(None, now).is_empty());

        let games = store.wait(&listed, "host", now).unwrap();
        let _hidden_games = store.wait(&hidden, "guest:1", now).unwrap();
        let open = store.open_games(Some("host"), now);
        assert_eq!(open.len(), 1);
        assert_eq!((open[0].id.as_str(), open[0].mine, open[0].host_elo), (listed.as_str(), true, Some(1500)));
        let view = store.view(&hidden, None, now).unwrap();
        assert_eq!((view.mine, view.host_online, view.host_elo), (false, true, None));

        drop(games);
        assert!(store.open_games(None, now).is_empty());
    }

    #[test]
    fn invitations_expire_ten_minutes_after_the_host_leaves()
    {
        let (mut store, start) = (InviteStore::default(), Instant::now());
        let id = create(&mut store, "host", true, start);
        let games = store.wait(&id, "host", start).unwrap();

        // Waiting never expires.
        let later = start + LIFETIME * 5;
        assert!(store.view(&id, None, later).is_some());

        drop(games);
        store.left(&id, later);
        let almost = later + LIFETIME - Duration::from_secs(1);
        assert!(store.view(&id, None, almost).is_some());
        assert!(store.view(&id, None, later + LIFETIME).is_none());
    }

    #[test]
    fn only_the_host_can_wait_or_cancel()
    {
        let (mut store, now) = (InviteStore::default(), Instant::now());
        let id = create(&mut store, "host", true, now);
        assert!(store.wait(&id, "a", now).is_none());
        assert!(!store.cancel(&id, "a"));

        // A second tab replaces the first one, which then stops waiting.
        let mut first = store.wait(&id, "host", now).unwrap();
        let mut second = store.wait(&id, "host", now).unwrap();
        assert_eq!(first.try_recv(), Err(TryRecvError::Disconnected));
        assert_eq!(second.try_recv(), Err(TryRecvError::Empty));

        assert!(store.cancel(&id, "host"));
        assert_eq!(second.try_recv(), Err(TryRecvError::Disconnected));
        assert!(store.view(&id, None, now).is_none());
    }

    #[test]
    fn hosts_have_one_invitation_and_addresses_five()
    {
        let (mut store, now) = (InviteStore::default(), Instant::now());
        let first = create(&mut store, "host", true, now);
        let second = create(&mut store, "host", true, now);
        assert!(store.view(&first, None, now).is_none());
        assert!(store.view(&second, None, now).is_some());

        for i in 0..MAX_PER_ADDRESS {
            assert!(store.create(seat(&format!("guest:{i}")), false, "ip".to_string(), now).is_some());
        }
        assert!(store.create(seat("guest:x"), false, "ip".to_string(), now).is_none());
        // Replacing an invitation does not count twice.
        assert!(store.create(seat("guest:0"), false, "ip".to_string(), now).is_some());
    }
}
```

- [ ] **Step 2: Run.** `(cd server && cargo test --locked invites)`
Expected: FAIL to compile.

- [ ] **Step 3: Implement** above the tests:

```rust
use std::{
    collections::HashMap,
    time::{
        Duration,
        Instant,
    },
};
#[cfg(test)]
use tokio::sync::mpsc::error::TryRecvError;
use tokio::sync::mpsc::{
    unbounded_channel,
    UnboundedReceiver,
    UnboundedSender,
};

use crate::{
    auth::random_hex,
    server::RankedRequest,
};

/// How long an invitation stays open after its host leaves.
const LIFETIME: Duration = Duration::from_secs(10 * 60);
/// Guests can create any number of identities, so addresses are limited too.
const MAX_PER_ADDRESS: usize = 5;
const MAX_INVITES: usize = 10_000;
/// The most games shown in the menu.
const MAX_SHOWN: usize = 50;

/// A player ready for a 1v1.
pub struct Seat
{
    pub player: RankedRequest,
    /// Guests and players without a registered name have no ELO.
    pub registered: bool,
}

struct Invite
{
    host: Seat,
    listed: bool,
    ip: String,
    /// Tells the waiting host which game server to join.
    notify: Option<UnboundedSender<String>>,
    /// When the host was last known to wait.
    last_seen: Instant,
}

impl Invite
{
    fn host_uid(&self) -> &str
    {
        &self.host.player.user_data.id
    }

    /// The channel closes when the host's connection ends.
    fn host_online(&self) -> bool
    {
        self.notify.as_ref().is_some_and(|notify| !notify.is_closed())
    }

    fn view(&self, id: &str, uid: Option<&str>) -> InviteView
    {
        InviteView {
            id: id.to_string(),
            host_name: self.host.player.user_data.name.clone(),
            host_elo: self.host.registered.then(|| self.host.player.elo().round() as u32),
            listed: self.listed,
            mine: uid == Some(self.host_uid()),
            host_online: self.host_online(),
        }
    }
}

/// What players may know about an invitation.
#[derive(Debug, serde::Serialize)]
pub struct InviteView
{
    pub id: String,
    pub host_name: String,
    pub host_elo: Option<u32>,
    pub listed: bool,
    pub mine: bool,
    pub host_online: bool,
}

pub struct Accepted
{
    pub host: Seat,
    pub notify: UnboundedSender<String>,
}

#[derive(Debug, PartialEq)]
pub enum AcceptError
{
    NotFound,
    OwnInvite,
    HostAway,
}

/// Every open invitation. Kept in memory only, like the games themselves.
#[derive(Default)]
pub struct InviteStore
{
    invites: HashMap<String, Invite>,
}

impl InviteStore
{
    fn remove_expired(&mut self, now: Instant)
    {
        self.invites.retain(|_, invite| {
            invite.host_online() || now.duration_since(invite.last_seen) < LIFETIME
        });
    }

    /// Opens an invitation and returns its ID. Replaces the host's previous one.
    /// Returns `None` if there are too many.
    pub fn create(&mut self, host: Seat, listed: bool, ip: String, now: Instant) -> Option<String>
    {
        self.remove_expired(now);
        let uid = host.player.user_data.id.clone();
        self.invites.retain(|_, invite| invite.host_uid() != uid);

        let from_address = self.invites.values().filter(|invite| invite.ip == ip).count();
        if from_address >= MAX_PER_ADDRESS || self.invites.len() >= MAX_INVITES {
            return None;
        }

        let id = random_hex::<16>();
        let invite = Invite { host, listed, ip, notify: None, last_seen: now };
        self.invites.insert(id.clone(), invite);
        Some(id)
    }

    pub fn view(&mut self, id: &str, uid: Option<&str>, now: Instant) -> Option<InviteView>
    {
        self.remove_expired(now);
        self.invites.get(id).map(|invite| invite.view(id, uid))
    }

    /// The public invitations whose host is waiting.
    pub fn open_games(&mut self, uid: Option<&str>, now: Instant) -> Vec<InviteView>
    {
        self.remove_expired(now);
        self.invites
            .iter()
            .filter(|(_, invite)| invite.listed && invite.host_online())
            .take(MAX_SHOWN)
            .map(|(id, invite)| invite.view(id, uid))
            .collect()
    }

    /// Marks the host as waiting. The receiver gets the game server ID when somebody accepts.
    pub fn wait(&mut self, id: &str, uid: &str, now: Instant) -> Option<UnboundedReceiver<String>>
    {
        self.remove_expired(now);
        let invite = self.invites.get_mut(id).filter(|invite| invite.host_uid() == uid)?;
        let (notify, games) = unbounded_channel();
        invite.notify = Some(notify);
        Some(games)
    }

    /// Starts the countdown to expiry. Call after dropping the receiver from `wait`.
    pub fn left(&mut self, id: &str, now: Instant)
    {
        if let Some(invite) = self.invites.get_mut(id) {
            invite.last_seen = now;
        }
    }

    /// Takes the invitation, so only one opponent can get the seat.
    pub fn accept(&mut self, id: &str, uid: &str, now: Instant) -> Result<Accepted, AcceptError>
    {
        self.remove_expired(now);
        let invite = self.invites.get(id).ok_or(AcceptError::NotFound)?;
        if invite.host_uid() == uid {
            return Err(AcceptError::OwnInvite);
        }
        if !invite.host_online() {
            return Err(AcceptError::HostAway);
        }

        let invite = self.invites.remove(id).ok_or(AcceptError::NotFound)?;
        let notify = invite.notify.ok_or(AcceptError::HostAway)?;
        Ok(Accepted { host: invite.host, notify })
    }

    /// Returns whether the player had this invitation.
    pub fn cancel(&mut self, id: &str, uid: &str) -> bool
    {
        let is_host = self.invites.get(id).is_some_and(|invite| invite.host_uid() == uid);
        is_host && self.invites.remove(id).is_some()
    }
}
```

- [ ] **Step 4: Run again.** Expected: 5 tests PASS.

- [ ] **Step 5: Commit**

```bash
git add server/src/invites/mod.rs server/src/main.rs
git commit -m "feat: add an in-memory store for 1v1 invitations" -m "Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>"
```

---

### Task 6: Invitation endpoints

**Files:**
- Create: `server/src/invites/routes.rs`
- Modify: `server/src/invites/mod.rs` (add `pub mod routes;`), `server/src/connection/apis.rs` (`read_user_by_id`), `server/src/server.rs` (router)

**Interfaces:**
- Consumes: everything from Tasks 2, 4 and 5
- Produces: `invites::routes::router<S>() -> Router<S>` and `type Invites = Arc<Mutex<InviteStore>>`, which need the extensions `Arc<AuthState>`, `Invites` and `Arc<AsyncMutex<Server>>`

| Endpoint | Body | Success | Failure |
|---|---|---|---|
| `POST /invites` | `{name, tanks: [{identity, build}] × 6, listed}` | `200` view, and a cookie for new guests | `400` tanks, `429` too many |
| `GET /invites` | | `200` list of views | |
| `GET /invites/:id` | | `200` view | `404` |
| `POST /invites/:id/accept` | `{name, tanks}` | `200 {game_id}`, and a cookie for new guests | `400`, `404`, `409` own or host away |
| `POST /invites/:id/cancel` | | `204` | `404` |
| `GET /1v1/invite?id=` (WebSocket) | | Close code `4069` with the game ID as reason | `404` not the host |

- [ ] **Step 1: Let the database be read without the game lock.** In `apis.rs`, replace the signature of `read_user_by_id` and its first line using `self.pool` so that the body becomes an associated function, and keep the method as a wrapper:

```rust
    pub fn read_user_by_id(
        &self,
        id: &String,
    ) -> Result<Option<UserData>, Box<dyn std::error::Error>>
    {
        Self::read_user(&self.pool, id)
    }

    /// Reads a player without needing the game lock.
    pub fn read_user(pool: &Pool, id: &str) -> Result<Option<UserData>, Box<dyn std::error::Error>>
    {
        let mut conn = pool.get_conn()?;
        let result: Option<(String, String)> = conn.exec_first(
            r"SELECT elo, name FROM USERS WHERE id = :id",
            params! { "id" => id },
        )?;
        let Some((elo_json, name)) = result else {
            return Ok(None);
        };
        Ok(Some(UserData {
            id: id.to_string(),
            name,
            elo: serde_json::from_str(&elo_json)?,
        }))
    }
```

- [ ] **Step 2: Write the failing tests** at the end of `invites/routes.rs`:

```rust
#[cfg(test)]
mod tests
{
    use super::*;
    use crate::{
        auth::{
            account::{
                self,
                Login,
            },
            random_hex,
            session,
        },
        connection::apis::tests::test_pool,
        game::entity::components::entity_identity::EntityIdentityIds,
        server::tests::test_ws_server,
    };
    use axum::{
        body::{
            to_bytes,
            Body,
        },
        extract::connect_info::MockConnectInfo,
        http::Request,
    };
    use serde_json::{
        json,
        Value,
    };
    use std::collections::HashMap;
    use tower::ServiceExt;

    struct App
    {
        router: Router,
        invites: Invites,
        server: Arc<AsyncMutex<Server>>,
    }

    fn app() -> App
    {
        let auth = Arc::new(AuthState {
            pool: test_pool(),
            origins: Vec::new(),
            secure: false,
            challenges: Default::default(),
            google: None,
        });
        let invites = Invites::default();
        let server = Arc::new(AsyncMutex::new(Server {
            ws_server: test_ws_server(),
            game_servers: HashMap::new(),
        }));
        let router = router()
            .layer(Extension(auth))
            .layer(Extension(invites.clone()))
            .layer(Extension(server.clone()))
            .layer(MockConnectInfo(SocketAddr::from(([192, 0, 2, 1], 1000))));
        App { router, invites, server }
    }

    /// Returns the status, the new cookie and the JSON body.
    async fn send(
        app: &App,
        method: &str,
        path: &str,
        cookie: &str,
        body: Value,
    ) -> (StatusCode, String, Value)
    {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("cookie", cookie)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = app.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let cookie = response
            .headers()
            .get(SET_COOKIE)
            .and_then(|value| value.to_str().unwrap().split(';').next())
            .unwrap_or_default()
            .to_string();
        let bytes = to_bytes(response.into_body(), 65_536).await.unwrap();
        (status, cookie, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    fn seat(name: &str) -> Value
    {
        let tank = json!({ "identity": EntityIdentityIds::BasicTank as u8, "build": [0, 0, 0, 0, 0, 0, 0, 0, 0] });
        json!({ "name": name, "tanks": vec![tank; 6], "listed": true })
    }

    #[tokio::test]
    #[ignore = "needs the local MySQL container"]
    async fn two_guests_can_start_an_unrated_game()
    {
        let app = app();
        let (status, host_cookie, invite) =
            send(&app, "POST", "/invites", "", seat("  a name that is too long  ")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!((&invite["host_name"], &invite["host_elo"]), (&json!("a name that is "), &Value::Null));
        assert!(host_cookie.starts_with("guest="));

        let id = invite["id"].as_str().unwrap();
        let path = format!("/invites/{id}");
        let accept = format!("{path}/accept");
        let (_, _, mine) = send(&app, "GET", &path, &host_cookie, json!({})).await;
        assert_eq!(mine["mine"], json!(true));

        // Nobody can join until the host waits.
        let (status, ..) = send(&app, "POST", &accept, "", seat("b")).await;
        assert_eq!(status, StatusCode::CONFLICT);
        let (_, _, list) = send(&app, "GET", "/invites", "", json!({})).await;
        assert_eq!(list, json!([]));

        let mut headers = HeaderMap::new();
        headers.insert("cookie", host_cookie.parse().unwrap());
        let host_uid = guest::id_from(&headers).unwrap();
        let mut games = app.invites.lock().unwrap().wait(id, &host_uid, Instant::now()).unwrap();
        let (_, _, list) = send(&app, "GET", "/invites", "", json!({})).await;
        assert_eq!((&list[0]["id"], &list[0]["mine"]), (&json!(id), &json!(false)));

        let (status, ..) = send(&app, "POST", &accept, &host_cookie, seat("a")).await;
        assert_eq!(status, StatusCode::CONFLICT);
        let (status, guest_cookie, game) = send(&app, "POST", &accept, "", seat("")).await;
        assert_eq!(status, StatusCode::OK);
        assert!(guest_cookie.starts_with("guest="));
        assert_eq!(json!(games.try_recv().unwrap()), game["game_id"]);

        let full_server = app.server.lock().await;
        let game_server = &full_server.game_servers[game["game_id"].as_str().unwrap()];
        assert!(!game_server.rated && game_server.config.private);
        assert!(game_server.config.allowed_uids.contains(&host_uid));
        drop(full_server);

        let (status, ..) = send(&app, "POST", &accept, "", seat("c")).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    #[ignore = "needs the local MySQL container"]
    async fn registered_players_show_their_name_and_elo()
    {
        let app = app();
        let pool = test_pool();
        let uid = account::log_in(&pool, &Login::Google(random_hex::<10>())).unwrap();
        let cookie = format!("session={}", session::create_session(&pool, &uid, 60).unwrap());

        let (_, _, before) = send(&app, "POST", "/invites", &cookie, seat("typed")).await;
        assert_eq!((&before["host_name"], &before["host_elo"]), (&json!("typed"), &Value::Null));

        let name = random_hex::<6>();
        assert!(DatabaseContext::register_name(&pool, &uid, &name).unwrap());
        let (_, _, after) = send(&app, "POST", "/invites", &cookie, seat("typed")).await;
        assert_eq!((&after["host_name"], &after["host_elo"]), (&json!(name), &json!(1500)));
    }

    #[tokio::test]
    #[ignore = "needs the local MySQL container"]
    async fn bad_requests_are_refused_and_only_hosts_cancel()
    {
        let app = app();
        let mut bad = seat("a");
        bad["tanks"][5]["build"] = json!([9, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(send(&app, "POST", "/invites", "", bad).await.0, StatusCode::BAD_REQUEST);
        let mut bad = seat("a");
        bad["tanks"].as_array_mut().unwrap().pop();
        assert_eq!(send(&app, "POST", "/invites", "", bad).await.0, StatusCode::BAD_REQUEST);

        let (_, cookie, invite) = send(&app, "POST", "/invites", "", seat("a")).await;
        let path = format!("/invites/{}", invite["id"].as_str().unwrap());
        let cancel = format!("{path}/cancel");
        assert_eq!(send(&app, "POST", &cancel, "", json!({})).await.0, StatusCode::NOT_FOUND);
        assert_eq!(send(&app, "POST", &cancel, &cookie, json!({})).await.0, StatusCode::NO_CONTENT);
        assert_eq!(send(&app, "GET", &path, "", json!({})).await.0, StatusCode::NOT_FOUND);
    }
}
```

- [ ] **Step 3: Run.** `(cd server && cargo test --locked invites::routes -- --include-ignored)`
Expected: FAIL to compile.

- [ ] **Step 4: Implement** above the tests:

```rust
use axum::{
    extract::{
        ws::{
            CloseFrame,
            Message,
            WebSocket,
        },
        ConnectInfo,
        Extension,
        Path,
        Query,
        WebSocketUpgrade,
    },
    response::{
        IntoResponse,
        Response,
    },
    routing::{
        get,
        post,
    },
    Json,
    Router,
};
use futures_util::{
    SinkExt,
    StreamExt,
};
use hyper::{
    header::SET_COOKIE,
    HeaderMap,
    StatusCode,
};
use rand::Rng;
use skillratings::glicko2::Glicko2Rating;
use std::{
    net::SocketAddr,
    sync::{
        Arc,
        Mutex,
    },
    time::{
        Duration,
        Instant,
    },
};
use strum::EnumCount;
use tokio::sync::{
    mpsc::UnboundedReceiver,
    Mutex as AsyncMutex,
};

use super::{
    AcceptError,
    InviteStore,
    InviteView,
    Seat,
};
use crate::{
    auth::{
        blocking,
        current_session,
        guest,
        player_or_guest,
        request::client_ip,
        AuthState,
    },
    connection::apis::{
        DatabaseContext,
        UserData,
    },
    error,
    game::entity::components::entity_identity::TankCategories,
    randstr,
    server::{
        match_server,
        RankedRequest,
        Server,
        TankInfo,
    },
    utils::{
        config::{
            MAX_NICKNAME_LENGTH,
            PRODUCTION,
        },
        timed_mutex::AsyncTimedLock,
    },
};

pub type Invites = Arc<Mutex<InviteStore>>;

/// Close code that tells the client to join the game server named in the reason.
const MATCH_FOUND: u16 = 4069;
const CANCELLED: u16 = 4000;
/// Keeps proxies from closing a quiet connection.
const PING_INTERVAL: Duration = Duration::from_secs(20);
/// Browsers answer every ping, so silence this long means the host is gone.
const SILENCE_LIMIT: Duration = Duration::from_secs(50);

type Refusal = (StatusCode, &'static str);
const FAILED: &str = "Something went wrong. Please try again.";

#[derive(serde::Deserialize)]
struct TankChoice
{
    identity: u8,
    build: Vec<u8>,
}

#[derive(serde::Deserialize)]
struct SeatRequest
{
    /// Used only by players without a registered name.
    name: String,
    tanks: Vec<TankChoice>,
}

#[derive(serde::Deserialize)]
struct CreateRequest
{
    #[serde(flatten)]
    seat: SeatRequest,
    listed: bool,
}

#[derive(serde::Deserialize)]
struct WaitQuery
{
    id: String,
}

#[derive(serde::Serialize)]
struct GameResponse
{
    game_id: String,
}

pub fn router<S>() -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/invites", get(list).post(create))
        .route("/invites/:id", get(show))
        .route("/invites/:id/accept", post(accept))
        .route("/invites/:id/cancel", post(cancel))
        .route("/1v1/invite", get(wait))
}

/// Adds the cookie of a new guest to a response.
fn with_cookie(cookie: Option<String>, body: impl IntoResponse) -> Response
{
    match cookie {
        Some(cookie) => ([(SET_COOKIE, cookie)], body).into_response(),
        None => body.into_response(),
    }
}

/// The player ID behind a request, if it has one. Does not create guests.
async fn known_uid(auth: &Arc<AuthState>, headers: &HeaderMap) -> Result<Option<String>, StatusCode>
{
    let session = current_session(auth, headers).await?;
    Ok(session.map(|session| session.uid).or_else(|| guest::id_from(headers)))
}

fn typed_name(name: &str) -> String
{
    let name: String = name
        .trim()
        .chars()
        .filter(|character| !character.is_control())
        .take(MAX_NICKNAME_LENGTH as usize)
        .collect();
    if name.is_empty() { "Guest".to_string() } else { name }
}

/// Checks the chosen tanks and loads the player's name and ELO.
async fn take_seat(auth: &Arc<AuthState>, uid: &str, request: SeatRequest) -> Result<Seat, Refusal>
{
    let tanks: Option<Vec<TankInfo>> = request
        .tanks
        .iter()
        .map(|tank| TankInfo::parse(tank.identity, &tank.build))
        .collect();
    let tanks: [TankInfo; 6] = tanks
        .and_then(|tanks| tanks.try_into().ok())
        .ok_or((StatusCode::BAD_REQUEST, "Choose six valid tanks."))?;

    let user = if guest::is_guest(uid) {
        None
    } else {
        let id = uid.to_string();
        blocking(auth, move |pool| {
            Ok(DatabaseContext::read_user(pool, &id).map_err(|e| e.to_string()))
        })
        .await
        .map_err(|status| (status, FAILED))?
        .map_err(|e| {
            error!("Could not read a player for an invitation: {}", e);
            (StatusCode::INTERNAL_SERVER_ERROR, FAILED)
        })?
    };

    let registered = user.is_some();
    let user_data = user.unwrap_or_else(|| UserData {
        id: uid.to_string(),
        name: typed_name(&request.name),
        elo: [Glicko2Rating::default(); TankCategories::COUNT - 1],
    });
    Ok(Seat { player: RankedRequest::new(tanks, user_data), registered })
}

async fn create(
    Extension(auth): Extension<Arc<AuthState>>,
    Extension(invites): Extension<Invites>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<CreateRequest>,
) -> Result<Response, Refusal>
{
    let player = player_or_guest(&auth, &headers).await.map_err(|status| (status, FAILED))?;
    let seat = take_seat(&auth, &player.uid, body.seat).await?;
    let ip = client_ip(addr.ip(), &headers, PRODUCTION);

    let now = Instant::now();
    let view: Option<InviteView> = {
        let mut invites = invites.lock().unwrap();
        let id = invites.create(seat, body.listed, ip, now);
        id.and_then(|id| invites.view(&id, Some(&player.uid), now))
    };
    let view = view.ok_or((
        StatusCode::TOO_MANY_REQUESTS,
        "There are too many open invitations. Please try again later.",
    ))?;
    Ok(with_cookie(player.cookie, Json(view)))
}

async fn list(
    Extension(auth): Extension<Arc<AuthState>>,
    Extension(invites): Extension<Invites>,
    headers: HeaderMap,
) -> Result<Json<Vec<InviteView>>, StatusCode>
{
    let uid = known_uid(&auth, &headers).await?;
    let games = invites.lock().unwrap().open_games(uid.as_deref(), Instant::now());
    Ok(Json(games))
}

async fn show(
    Extension(auth): Extension<Arc<AuthState>>,
    Extension(invites): Extension<Invites>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<InviteView>, StatusCode>
{
    let uid = known_uid(&auth, &headers).await?;
    let view = invites.lock().unwrap().view(&id, uid.as_deref(), Instant::now());
    view.map(Json).ok_or(StatusCode::NOT_FOUND)
}

async fn accept(
    Extension(auth): Extension<Arc<AuthState>>,
    Extension(invites): Extension<Invites>,
    Extension(server): Extension<Arc<AsyncMutex<Server>>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<SeatRequest>,
) -> Result<Response, Refusal>
{
    let player = player_or_guest(&auth, &headers).await.map_err(|status| (status, FAILED))?;
    let opponent = take_seat(&auth, &player.uid, body).await?;

    let accepted = invites.lock().unwrap().accept(&id, &player.uid, Instant::now());
    let accepted = accepted.map_err(|e| match e {
        AcceptError::NotFound => {
            (StatusCode::NOT_FOUND, "This invitation was already accepted, or it has expired.")
        }
        AcceptError::OwnInvite => (StatusCode::CONFLICT, "You cannot accept your own invitation."),
        AcceptError::HostAway => (StatusCode::CONFLICT, "The host is away. Please try again in a moment."),
    })?;

    let game_id = randstr!(16);
    let game_server = match_server([accepted.host.player, opponent.player], false);
    server
        .lock_with_timeout()
        .await
        .game_servers
        .insert(game_id.clone(), game_server);
    // If the host left at this very moment, the opponent wins by default, as in ranked games.
    let _ = accepted.notify.send(game_id.clone());
    Ok(with_cookie(player.cookie, Json(GameResponse { game_id })))
}

async fn cancel(
    Extension(auth): Extension<Arc<AuthState>>,
    Extension(invites): Extension<Invites>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<StatusCode, StatusCode>
{
    let uid = known_uid(&auth, &headers).await?.ok_or(StatusCode::NOT_FOUND)?;
    let cancelled = invites.lock().unwrap().cancel(&id, &uid);
    if cancelled { Ok(StatusCode::NO_CONTENT) } else { Err(StatusCode::NOT_FOUND) }
}

async fn wait(
    ws: WebSocketUpgrade,
    Extension(auth): Extension<Arc<AuthState>>,
    Extension(invites): Extension<Invites>,
    headers: HeaderMap,
    Query(WaitQuery { id }): Query<WaitQuery>,
) -> Result<Response, StatusCode>
{
    let uid = known_uid(&auth, &headers).await?.ok_or(StatusCode::NOT_FOUND)?;
    let games = invites.lock().unwrap().wait(&id, &uid, Instant::now());
    let games = games.ok_or(StatusCode::NOT_FOUND)?;
    Ok(ws.on_upgrade(move |socket| async move {
        hold(socket, games).await;
        invites.lock().unwrap().left(&id, Instant::now());
    }))
}

/// Keeps the host's connection open until somebody accepts, or the host leaves or cancels.
async fn hold(socket: WebSocket, mut games: UnboundedReceiver<String>)
{
    let (mut sender, mut incoming) = socket.split();
    let mut ping = tokio::time::interval(PING_INTERVAL);
    let mut last_heard = Instant::now();

    loop {
        tokio::select! {
            game = games.recv() => {
                let (code, reason) = match game {
                    Some(id) => (MATCH_FOUND, id),
                    None => (CANCELLED, "This invitation was cancelled or opened in another tab.".to_string()),
                };
                let frame = CloseFrame { code, reason: reason.into() };
                let _ = sender.send(Message::Close(Some(frame))).await;
                return;
            }
            message = incoming.next() => match message {
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return,
                Some(Ok(_)) => last_heard = Instant::now(),
            },
            _ = ping.tick() => {
                let silent = last_heard.elapsed() > SILENCE_LIMIT;
                if silent || sender.send(Message::Ping(Vec::new())).await.is_err() {
                    return;
                }
            }
        }
    }
}
```

`hold` takes the receiver by value, so it is dropped before `left` runs.

- [ ] **Step 5: Mount the router** in `Server::init`. Directly after `.merge(auth::routes::router())` and before `.layer(axum::middleware::from_fn(require_origin))`, add:

```rust
                .merge(invites::routes::router())
                .layer(Extension(invites::routes::Invites::default()))
                .layer(Extension(server_state.0.clone()))
```

and add `invites,` to the `crate::{...}` import. The existing origin check, CORS and `AuthState` layers must stay below these lines, so that they also cover the new routes.

- [ ] **Step 6: Run.** `(cd server && cargo test --locked -- --include-ignored)`
Expected: PASS.

- [ ] **Step 7: Check the mounted routes.** Start the server and run:

```sh
curl -s http://127.0.0.1:8081/invites
curl -s -o /dev/null -w '%{http_code}\n' -X POST http://127.0.0.1:8081/invites
```

Expected: `[]`, then `403`, because the request has no allowed origin.

- [ ] **Step 8: Commit**

```bash
git add server/src
git commit -m "feat: add endpoints for free 1v1 invitations" -m "Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>"
```

---

### Task 7: Unlock the client

**Files:**
- Modify: `views/ts/auth/session.ts`, `views/ts/connection/websocket.ts`, `views/ts/rendering/elements.ts`
- Test: `e2e/wallet.test.mjs`

**Interfaces:**
- Produces: `API_URL` (exported), `session.guest_id: string | null`, `session.player_id(): string | null`, `Elements.current_tanks(): { identity: number, build: number[] }[]`, `Elements.notify_locked()`

- [ ] **Step 1: Update the browser tests.** In `e2e/wallet.test.mjs`:

Change the text in `expect_locked` to `"Sign in to unlock this."`, and make it accept an action instead of a selector:

```js
/** Checks that an action tells guests to sign in. */
async function expect_locked(page, action)
{
    await action();
    await page.getByText("Sign in to unlock this.").waitFor();
    await page.click(".swal2-confirm");
    await page.locator(".swal2-container").waitFor({ state: "hidden" });
}

async function open_1v1(page)
{
    await page.locator("[id='1v1']").click();
    await page.locator("#close").click({ timeout: 3_000 }).catch(() => {});
}
```

Replace the first test's title, and its two `expect_locked` lines, so that it reads:

```js
    it("lets guests play and create sandboxes, but not ranked games", async () =>
    {
        const { page, context, log } = await open({ wallet: null });
        await page.locator("#server-entry.selected").waitFor();
        assert.deepEqual(await page.locator("#server-entry.selected span").count(), 2, "expected only the mode and players");
        assert.doesNotMatch(await page.locator("body").innerText(), /NYC|New York|Region/i);

        await open_1v1(page);
        await page.fill("#name", "guest");
        await expect_locked(page, () => page.click("#enter"));
        await page.click("#scoring");

        const sandbox = await create_sandbox(page);
        assert.match(sandbox.host, /^guest:[0-9a-f]{32}$/);
        const [cookie] = await context.cookies(CLIENT);
        assert.deepEqual([cookie.name, cookie.httpOnly, cookie.sameSite], ["guest", true, "Strict"]);
        assert.ok(log.bodies.every(body => !body.includes(cookie.value)), "the guest token leaked");
        assert.equal(await status_of(context, "POST", "/create_server?private=false"), 400);
        await spawn(page, "guest");
```

The rest of that test, from `await page.reload();`, stays.

Replace the test `limits players without a wallet to the arena until they link one` with:

```js
    it("gives Google players a name and ranked games, and links a wallet later", async () =>
    {
        const host = await log_in();
        const sandbox = await create_sandbox(host.page);

        const { page, context, log, google_sub, wallet } = await open();
        await google_sign_in(page);
        await register(page);

        const [arena] = (await (await fetch(`${SERVER}/servers`)).json()).filter(server => !server.host);
        const guest = await browser.newContext();
        const checks =
        [
            ["GET", `/scoring?id=${arena.id}`, 101, 101],
            ["GET", `/scoring?id=${sandbox.id}`, 101, 101],
            ["GET", "/1v1?id=null", 401, 101],
            ["POST", "/register", 401, 200]
        ];
        for (const [method, path, as_guest, as_google] of checks)
        {
            assert.equal(await status_of(guest, method, path), as_guest, `guest ${path}`);
            assert.equal(await status_of(context, method, path), as_google, `Google ${path}`);
        }

        // An invite link leads into the sandbox.
        await page.goto(`${CLIENT}/#${sandbox.id}?region=nyc`);
        await page.reload();
        await page.getByText("Connected to server!").waitFor();
        await page.locator("#discord-modal-close").click({ timeout: 3_000 }).catch(() => {});
        assert.ok(await page.locator("#wallet-button").isVisible());
        await page.click("#wallet-button");
        await page.getByText("Your wallet and Google login are now linked.").waitFor();
        assert.deepEqual(log.errors, []);

        // Google alone now reaches the full account from another browser.
        const other = await open({ wallet: null, google_sub });
        await google_sign_in(other.page);
        await other.page.locator("#wallet-button").waitFor({ state: "hidden" });

        const leaks = [...log.bodies, ...other.log.bodies].filter(body => body.includes(google_sub)
            || (body.toLowerCase().includes(wallet.address.toLowerCase()) && !body.includes("wants you to sign in")));
        assert.deepEqual(leaks, []);
    });
```

In `links Google to a wallet account and refuses a second one`, nothing changes.

- [ ] **Step 2: Run the browser tests** against the server from Task 6 and the old client.
Expected: the two changed tests FAIL, because the client still locks sandboxes and names.

- [ ] **Step 3: `session.ts`.** Export `API_URL`. Change the two comments in `User` to `/** Null until the player registers a name. */` and `/** Whether the player has linked a wallet. */`. Replace the `has_wallet` member with:

```ts
    /** This browser's guest ID, or null if it does not have one yet. */
    guest_id: null as string | null,

    /** The ID other players see, or null for guests who have not needed one yet. */
    player_id: (): string | null => user?.uid ?? session.guest_id,
```

In `refresh`, replace the `if (config.ok)` line with:

```ts
            if (config.ok) ({ google_client_id: session.google_client_id, guest_id: session.guest_id } = await config.json());
```

- [ ] **Step 4: `websocket.ts`.** Replace the body of `is_host`, so guests can configure their own sandbox:

```ts
        const uid = session.player_id();
        return uid !== null && this.current_server?.host == uid;
```

- [ ] **Step 5: `elements.ts`.**

1. In the `new_server` handler, delete the `disabled` check, and after `const server = JSON.parse(server_info);` add:

```ts
                if (!session.current_user()) session.guest_id = server.host;
```

2. In the `session.on_change` callback, replace the last line with:

```ts
            if (user && !user.name)
            {
                this.choose_name(user.has_wallet ? undefined
                    : "Enter the name you want for 1v1 games. If you already have a wallet account, cancel and connect your wallet instead.");
            }
```

3. In the play button handler, make the start of the `else` branch refuse guests, and move the tank conversion into a method:

```ts
                else
                {
                    if (!session.current_user()) return this.notify_locked();

                    const url = SERVER_URLS[this.client.tankwager_connection.preferred_region] + "/1v1?id=null";
                    const tanks = this.current_tanks();
```

Delete the old `const tanks: any[] = [];`, `current_team` and `for` lines, and add this method below `get_query_variable`:

```ts
    /** The six tanks of the selected team, in the form the server expects. */
    public current_tanks(): { identity: number, build: number[] }[]
    {
        /** @ts-ignore */
        const { teams, team_idx } = window.teams_state;
        return teams[team_idx].tanks.map((tank: { name: string, build: string }) => (
        {
            identity: Math.max(0, TANK_DEFS.findIndex(definition => definition.name == tank.name)),
            build: tank.build.split("/").map(Number)
        }));
    }
```

4. In `reload_servers`, delete the `if (!session.has_wallet() && ...) { ... }` block, delete the line `if (selected.host && !session.has_wallet()) return this.notify_locked();`, and change the automatic selection to `if (!already_selected && !server.host)`, so nobody lands in a stranger's sandbox. Change the error text `The ID you entered is invalid, the lobby is full, or you need to connect a wallet to join.` to `The ID you entered is invalid, the lobby is full, or you are not allowed to join.`

5. In `update_account`, replace the first five lines of the body with:

```ts
        this.clan_button.classList.remove("disabled");
        this.ranked.onclick = this.ranked_onclick.bind(this);
```

   and the `wallet_button` line with `this.wallet_button.style.display = user?.has_wallet ? "none" : "";`

6. Make `notify_locked` public and change it to:

```ts
    /** Tells guests why something is unavailable. */
    public notify_locked(): void
    {
        /** @ts-ignore */
        window.Swal.fire({ icon: "info", title: "Sign-in needed", text: "Sign in to unlock this." });
    };
```

7. Change `ranked_onclick` to take no parameter, and remove its `if (disabled) { ... } else { ... }` wrapper, keeping the `else` body. As its first line add `this.team.replaceChildren(this.set);`, which restores the team after an earlier "Match found!".

- [ ] **Step 6: Build and test.** `PROD=false npm run build`, then `grep -rn 'session.has_wallet\|Connect a wallet to unlock' views/ts` prints nothing. Restart `npm run serve` and run the browser tests.
Expected: PASS.

- [ ] **Step 7: Commit**

```bash
git add views/ts e2e/wallet.test.mjs
git commit -m "feat: unlock sandboxes for guests and ranked games for Google players" -m "Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>"
```

---

### Task 8: Invitations in the client

**Files:**
- Create: `views/ts/rendering/invites.ts`
- Modify: `views/ts/connection/websocket.ts`, `views/ts/rendering/elements.ts`, `views/ts/rendering/canvas.ts:1456`, `views/public/index.html`, `views/public/style.css`
- Test: `e2e/wallet.test.mjs`

**Interfaces:**
- Consumes: the endpoints of Task 6, and `API_URL`, `post`, `current_tanks`
- Produces: `InviteMenu` with `open(id: string)` and `refresh()`, and `WebSocketManager.enter_match(id: string, rated: boolean)`

- [ ] **Step 1: Write the failing browser tests.** Add to the `wallet login` suite:

```js
    it("lets two guests play a free game through a link", { timeout: 60_000 }, async () =>
    {
        const host = await open({ wallet: null });
        await open_1v1(host.page);
        await host.page.fill("#name", "host");
        await host.page.click("#invite-player");
        await host.page.click(".swal2-confirm");
        await host.page.getByText("Waiting for an opponent").waitFor();
        const link = await host.page.locator(".swal2-input").inputValue();
        assert.match(link, /#invite=[0-9a-f]{32}$/);

        // It was not listed, and reloading does not lose it.
        const id = link.split("=")[1];
        assert.ok(!(await (await fetch(`${SERVER}/invites`)).json()).some(invite => invite.id === id));
        await host.page.reload();
        await host.page.getByText("Waiting for an opponent").waitFor();

        const guest = await open({ wallet: null });
        await guest.page.goto(link);
        await guest.page.reload();
        await guest.page.getByText("host invites you to a free 1v1").waitFor();
        await guest.page.locator("#discord-modal-close").click({ timeout: 3_000, force: true }).catch(() => {});
        await guest.page.click(".swal2-confirm");

        for (const { page, log } of [host, guest])
        {
            await page.getByText("Match found!").waitFor({ timeout: 20_000 });
            await page.waitForTimeout(1_000);
            await spawn(page, "player");
            assert.ok(await page.locator("#ready-checkbox").isVisible());
            assert.match(page.url(), /ranked=true&rated=false/);
            assert.deepEqual(log.errors, []);
        }

        const late = await open({ wallet: null });
        await late.page.goto(link);
        await late.page.reload();
        await late.page.getByText("This invitation was already accepted, or it has expired.").waitFor();
    });

    it("lists public games and removes cancelled ones", async () =>
    {
        const host = await log_in();
        await open_1v1(host.page);
        await host.page.click("#invite-player");
        await host.page.locator(".swal2-checkbox input").check({ force: true });
        await host.page.click(".swal2-confirm");
        await host.page.getByText("Waiting for an opponent").waitFor();

        const guest = await open({ wallet: null });
        await open_1v1(guest.page);
        const entry = guest.page.locator(".invite-entry", { hasText: host.name });
        await entry.waitFor();
        assert.match(await entry.innerText(), /1500 ELO/);

        await host.page.click(".swal2-cancel");
        await entry.waitFor({ state: "detached", timeout: 10_000 });
        await host.page.locator("#server-entry.selected").waitFor({ state: "attached" });
        assert.deepEqual([...host.log.errors, ...guest.log.errors], []);
    });
```

- [ ] **Step 2: Run the browser tests.** Expected: both FAIL, `#invite-player` does not exist.

- [ ] **Step 3: Markup and style.** In `index.html`, inside `#1v1-menu`, above `<div id="teams">`:

```html
                            <div id="invite-bar">
                                <button id="invite-player">Invite a player</button>
                                <span>Free, no sign-in needed</span>
                            </div>
                            <div id="invites"></div>
```

In `style.css`, after the `#server-entry.selected > span` rule:

```css
#invite-bar, .invite-entry
{
    display: flex;
    justify-content: space-around;
    align-items: center;
    width: 95%;
    margin-bottom: 5px;
}

#invites
{
    max-height: 120px;
    overflow-y: auto;
}

#invite-player, .invite-entry button
{
    background-color: #42F15C;
    border-radius: 5px;
    font-size: 16px;
    padding: 8px 16px;
    border: 3px solid rgba(0, 0, 0, 0.3);
}
```

- [ ] **Step 4: Create `views/ts/rendering/invites.ts`.**

```ts
import session, { API_URL, post } from "../auth/session";
import Client from "../client";
import { SERVER_URLS } from "../const/consts";

/** An open invitation to a free 1v1. */
interface Invite
{
    id: string,
    host_name: string,
    /** Null for players without a registered name. */
    host_elo: number | null,
    listed: boolean,
    /** Whether this player created it. */
    mine: boolean,
    host_online: boolean
}

const REFRESH_INTERVAL: number = 5_000;
const EXPIRED: string = "This invitation was already accepted, or it has expired.";

const show_error = (text: string) =>
    /** @ts-ignore */
    window.Swal.fire({ icon: "error", title: "Error", text });

/** Creating, listing and accepting invitations to free 1v1 games. */
export default class InviteMenu
{
    private readonly list: HTMLDivElement = document.getElementById("invites")! as HTMLDivElement;

    public constructor(private readonly client: Client)
    {
        document.getElementById("invite-player")!.addEventListener("click", () => this.create());
        setInterval(() =>
        {
            const { container, menu_1v1 } = this.client.tankwager_elements;
            if (container.classList.contains("show") && menu_1v1.style.display === "block") this.refresh();
        }, REFRESH_INTERVAL);
    }

    /** What the server needs to know about this player. */
    private seat()
    {
        const { textbox } = this.client.tankwager_elements;
        return { name: textbox.value || session.current_user()?.name || "Guest", tanks: this.client.tankwager_elements.current_tanks() };
    }

    private team_name(): string
    {
        /** @ts-ignore */
        return window.teams_state.teams[window.teams_state.team_idx].name;
    }

    /** Updates the list of public games. */
    public async refresh(): Promise<void>
    {
        const response = await fetch(API_URL + "/invites", { credentials: "include" }).catch(() => null);
        if (!response?.ok) return;
        const invites: Invite[] = await response.json();

        // Names come from other players, so they are only ever inserted as text.
        this.list.replaceChildren(...invites.filter(invite => !invite.mine).map(invite =>
        {
            const entry = document.createElement("div");
            entry.className = "invite-entry";
            const name = document.createElement("span");
            name.textContent = invite.host_name;
            const elo = document.createElement("span");
            elo.textContent = invite.host_elo === null ? "Guest" : `${invite.host_elo} ELO`;
            const join = document.createElement("button");
            join.textContent = "Join";
            join.addEventListener("click", () => this.offer(invite));
            entry.append(name, elo, join);
            return entry;
        }));
    }

    private async create(): Promise<void>
    {
        /** @ts-ignore */
        const result = await window.Swal.fire(
        {
            title: "Invite a player",
            icon: "info",
            text: `You will play with "${this.team_name()}". The game is free and does not change ELO.`,
            input: "checkbox",
            inputPlaceholder: "Let anybody join from the list of open games",
            confirmButtonText: "Create invitation",
            showCancelButton: true
        });
        if (!result.isConfirmed) return;

        const response = await post("/invites", { ...this.seat(), listed: Boolean(result.value) }).catch(() => null);
        if (!response?.ok) return show_error(await response?.text() || "Could not create the invitation. Please try again.");
        await this.wait((await response.json()).id);
    }

    /** Follows an invitation link. Hosts continue to wait, and others can accept. */
    public async open(id: string): Promise<void>
    {
        const response = await fetch(`${API_URL}/invites/${encodeURIComponent(id)}`, { credentials: "include" }).catch(() => null);
        const invite: Invite | null = response?.ok ? await response.json() : null;
        if (invite?.mine) return this.wait(invite.id);

        // The arena loads behind the dialog, in case the player does not accept.
        window.location.hash = "";
        this.client.tankwager_elements.reload_servers();
        if (!invite) return show_error(EXPIRED);
        await this.offer(invite);
    }

    /** Shows the link until somebody accepts. */
    private async wait(id: string): Promise<void>
    {
        const connection = this.client.tankwager_connection;
        // Kept in the address, so reloading the page continues to wait.
        window.location.hash = `invite=${id}`;
        const link = window.location.origin + window.location.pathname + `#invite=${id}`;
        /** @ts-ignore */
        connection.reconnect(`${SERVER_URLS[connection.preferred_region]}/1v1/invite?id=${id}`);

        /** @ts-ignore */
        const result = await window.Swal.fire(
        {
            title: "Waiting for an opponent",
            text: "Share this link, and keep this page open.",
            input: "text",
            inputValue: link,
            inputAttributes: { readonly: "true" },
            confirmButtonText: "Copy link",
            // Returning false keeps the dialog open.
            preConfirm: async () =>
            {
                await navigator.clipboard.writeText(link).catch(() => {});
                return false;
            },
            showCancelButton: true,
            cancelButtonText: "Cancel invitation",
            allowOutsideClick: false,
            allowEscapeKey: false
        });
        // Also closes when a match starts or the connection ends.
        if (result.dismiss !== "cancel") return;

        if (connection.tankwager_connection) connection.tankwager_connection.onclose = null;
        await post(`/invites/${id}/cancel`, {}).catch(() => {});
        connection.tankwager_connection?.close();
        this.client.tankwager_elements.disconnect_server.click();
    }

    private async offer(invite: Invite): Promise<void>
    {
        const elo = invite.host_elo === null ? "" : ` (${invite.host_elo} ELO)`;
        /** @ts-ignore */
        const result = await window.Swal.fire(
        {
            title: "1v1 invitation",
            icon: "info",
            text: `${invite.host_name}${elo} invites you to a free 1v1. You will play with "${this.team_name()}". ELO does not change.`,
            confirmButtonText: "Accept",
            showCancelButton: true
        });
        if (!result.isConfirmed) return;

        const response = await post(`/invites/${encodeURIComponent(invite.id)}/accept`, this.seat()).catch(() => null);
        if (!response?.ok) return show_error(await response?.text() || "Could not accept the invitation. Please try again.");
        this.client.tankwager_connection.enter_match((await response.json()).game_id, false);
    }
};
```

The first browser test expects the text `host invites you to a free 1v1`, which matches because guests have no ELO.

- [ ] **Step 5: `websocket.ts`.** Add below `is_ranked`:

```ts
    /** Whether the current 1v1 changes ELO. */
    public get is_rated()
    {
        return this.client.tankwager_elements.get_query_variable(window.location.hash.split("?")[1], "rated") != "false";
    }
```

In `on_open`, change `includes("/1v1?")` to `includes("/1v1")`. Replace the whole `if (event.code === 4069 && ...) { ... }` block of `on_close`, up to its `else if`, with:

```ts
        const is_invite = this.tankwager_connection?.url.includes("/1v1/invite");
        // Closes the host's waiting dialog, whatever the reason.
        /** @ts-ignore */
        if (is_invite) window.Swal.close();

        if (event.code === 4069) this.enter_match(event.reason, !is_invite);
```

Add the method above `notify_disconnected`:

```ts
    /** Joins the game server of a 1v1. */
    public enter_match(id: string, rated: boolean): void
    {
        const elements = this.client.tankwager_elements;
        elements.team.innerText = "Match found!";
        elements.menu_scoring.style.display = "none";
        elements.menu_1v1.style.display = "block";
        elements.scoring.classList.remove("selected");
        elements.play_button.classList.remove("disabled");
        elements.play_button.innerText = "Play";
        elements.ranked.classList.add("selected");
        if (!elements.textbox.value) elements.textbox.value = session.current_user()?.name || "Guest";

        window.location.hash = `${id}?region=${this.preferred_region}&ranked=true&rated=${rated}`;
        this.reconnect(`${SERVER_URLS[this.preferred_region]}/scoring?id=${id}`);
    }
```

In `reconnect`, inside `if (this.tankwager_connection?.readyState === 1)`, add before `close()`:

```ts
            // Otherwise a late close event of the old connection hides the new one.
            this.tankwager_connection.onclose = null;
```

- [ ] **Step 6: `elements.ts` and `canvas.ts`.** Import `InviteMenu from "./invites"`, and add the field after `client` is assigned at the start of the constructor: `this.invites = new InviteMenu(this.client);`, declared as `public readonly invites: InviteMenu;`.

At the end of `ranked_onclick`, add `this.invites.refresh();`.

In `reload_servers`, make this the first statement inside `if (window.location.hash)`:

```ts
                const invite = window.location.hash.match(/^#invite=([0-9a-f]+)$/);
                if (invite)
                {
                    clearInterval(interval);
                    this.invites.open(invite[1]);
                    return;
                }
```

In `canvas.ts`, so that free games do not show an ELO change of zero:

```ts
        let ranked = this.client.tankwager_connection.is_ranked && this.client.tankwager_connection.is_rated;
```

- [ ] **Step 7: Build and run all browser tests.** `PROD=false npm run build && (cd e2e && npm test)`
Expected: PASS, including `plays a 1v1 and changes both ELO ratings` and the spectator tests.

- [ ] **Step 8: Look at it.** Take screenshots of the 1v1 menu with one listed game, the waiting dialog and the offer, at 1280×720 and 844×390. Nothing may overlap or be cut off.

- [ ] **Step 9: Commit**

```bash
git add views e2e/wallet.test.mjs
git commit -m "feat: invite players to free 1v1 games" -m "Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>"
```

---

### Task 9: Documentation and final check

**Files:**
- Modify: `docs/LOCAL_SETUP.md`, `docs/DEPLOYMENT.md`, `README.md`

- [ ] **Step 1: `LOCAL_SETUP.md`.** Replace the table under "What each login unlocks" with:

```markdown
| Signed in with | Arena, sandboxes and free 1v1 invitations | Registered name, ELO and ranked 1v1 |
|---|---|---|
| Nothing | Yes | No |
| Google or a wallet | Yes | Yes |

A guest can host one sandbox per IP address. Linking a wallet and a Google login merges two accounts, but not if both already have a name.
```

Under "Gameplay", add after the multiplayer sentence:

```markdown
To try a free 1v1, open **1v1**, click **Invite a player** and open the link in a second browser profile. Both click **Play** and then tick **Ready**. Tabs of one profile count as the same player, so they cannot play each other.
```

In "Wallet login" step 3, delete `, and **New** can now create a sandbox`. In "Google login", replace the sentence `**New** and **1v1** stay locked.` with `Then choose a player name.`, and step 5's `This links the wallet and unlocks everything.` with `This links the wallet.`

- [ ] **Step 2: `DEPLOYMENT.md`.** In step 9 of "Google login", replace `**Log out** appears, while **New** and **1v1** stay locked until you connect a wallet.` with `**Log out** appears and you can choose a player name.`

- [ ] **Step 3: `README.md`.** Add under "Mechanics/Features":

```markdown
- Free 1v1 invitations by link or from the list of open games, no login needed
```

- [ ] **Step 4: Run everything once more.**

```sh
(cd server && cargo test --locked -- --include-ignored)
PROD=false npm run build
(cd e2e && npm test)
git grep -n 'require_wallet\|Connect a wallet to unlock' -- server views e2e docs/LOCAL_SETUP.md docs/DEPLOYMENT.md
```

Expected: all tests pass and the last command prints nothing.

- [ ] **Step 5: Commit**

```bash
git add README.md docs/LOCAL_SETUP.md docs/DEPLOYMENT.md
git commit -m "docs: describe guest access and free invitations" -m "Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>"
```

**Release note:** the client and server must be released together. The new client expects `/invites` and `guest_id`, so update the server on the VPS first, then push `gh-pages`.

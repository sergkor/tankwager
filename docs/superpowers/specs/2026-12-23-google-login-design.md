# Google login with account linking

Status: approved

Extends `2026-12-23-wallet-login-design.md`. Everything there still applies unless this document changes it.

## Goal

Add Google sign-in next to wallet login, let players link the two, and limit players without a wallet to the guest arena.

## Decisions

- Use Google Identity Services directly. No Firebase.
- A player without a linked wallet can only play in the arena, whether they are a guest or signed in with Google.
- Once a wallet is linked, either login gives full access.
- An account has at most one wallet and one Google login.
- Only Google's account ID (`sub`) is stored. Email, name and photo are ignored.
- Google login is optional. Without a configured client ID it is hidden and wallet login works as before.

## Out of scope

- Unlinking, changing the wallet or Google login, and merging two accounts that both have wallets.
- Staking. A payout should ask for a fresh wallet signature rather than trust a Google session.

## Access rules

The arena is any server without a host that is not a ranked match. Today that is the public FFA server.

| Action | No wallet linked | Wallet linked |
|---|---|---|
| Join the arena, chat, use clans there | Yes | Yes |
| View leaderboards and player stats | Yes | Yes |
| Join a sandbox, including by invite link | No | Yes |
| Create a sandbox | No | Yes |
| Play 1v1 and earn ELO | No | Yes |
| Register a name | No | Yes |

Guests can currently join other players' sandboxes. This stops.

The server enforces the rules:

- `/create_server` and `/register` return `403` when the account has no wallet, and `401` without a session.
- `/1v1` and, for servers other than the arena, `/scoring` refuse the WebSocket handshake with the same codes.

## Google login flow

1. The player clicks **Sign in with Google**. A dialog opens, and the client requests a one-time code from `POST /auth/google/nonce`.
2. The client loads Google's script, only at this point, and shows Google's official button with the client ID and code.
3. Google returns a signed ID token to the page.
4. The client sends the token to `POST /auth/google`.
5. The server verifies the token, then logs in or links the account and sets the session cookie.

### Token checks

- Signed with RS256 by a current Google key. Other algorithms are rejected.
- `iss` is `https://accounts.google.com` or `accounts.google.com`.
- `aud` equals our client ID.
- `exp` has not passed, allowing 60 seconds of clock difference.
- `nonce` is one this server issued in the last 5 minutes. It is consumed, so a token works once.

Google's keys come from `https://www.googleapis.com/oauth2/v3/certs`. They are cached for as long as the response allows. An unknown key ID triggers a refresh, at most once a minute. Requests time out after 5 seconds. If no usable keys are available, login returns `503`.

Google codes are stored separately from wallet sign-in messages, with their own limit of 10,000, so one method cannot block the other.

## Linking

Login requests carry `link: true` when a signed-in player adds a second method. Without it, they are a normal login. Linking without a valid session returns `401`; it never falls back to a login.

"Current" is the signed-in account. "Other" is the account that already owns the login being added, if any.

| Current account | Adding | Other account | Result |
|---|---|---|---|
| Google only | Wallet | None | Wallet is added to the current account |
| Google only | Wallet | Wallet only | Google moves to the other account; the current one is deleted |
| Google only | Wallet | Wallet and Google | `409` |
| Wallet only | Google | None | Google is added to the current account |
| Wallet only | Google | Google only | Google moves to the current account; the other one is deleted |
| Wallet only | Google | Wallet and Google | `409` |
| Any | A login it already has | Itself | Success, nothing changes |
| Has a wallet | A different wallet | Any | `409` |
| Has Google | A different Google login | Any | `409` |

Only accounts without a wallet are ever deleted. They cannot have a name or ELO, so nothing is lost.

Each link runs in one database transaction that locks the affected rows. The unique indexes are the final guard against two simultaneous links. All sessions of a deleted account are removed, and the player gets a new session token after every login or link.

## Server

### Files

| File | Change |
|---|---|
| `auth/google.rs` | New. Token verification and key cache. Verification takes the keys as input, so it is testable offline. |
| `auth/account.rs` | New. Finding, creating and linking accounts. `find_or_create_account` moves here from `session.rs`. |
| `auth/challenge.rs` | Adds the store for Google codes. |
| `auth/session.rs` | Session lookup also returns whether the account has a wallet. |
| `auth/routes.rs` | New endpoints and the `link` field. |
| `server.rs` | Applies the access rules. |

Token verification uses `jsonwebtoken` 9.3.0, which already compiled on the pinned toolchain as a Firebase dependency. Keys are fetched with the existing `reqwest`.

### Endpoints

| Endpoint | Success | Failure |
|---|---|---|
| `GET /auth/config` | `200 {google_client_id}`, `null` when not configured | |
| `POST /auth/google/nonce` | `200 {nonce}` | `404` not configured, `503` too many pending logins |
| `POST /auth/google` `{token, link}` | `200` user and cookie | `401` invalid token or no session to link, `404` not configured, `409` conflict, `503` keys unavailable |
| `POST /auth/verify` `{nonce, signature, link}` | `200` user and cookie | As before, plus `409` conflict |

The user object is now `{uid, name, has_wallet, has_google}` in every response that returns it. The wallet address and Google ID are never sent to clients.

### Database

```sql
ACCOUNTS (
    uid CHAR(32) PRIMARY KEY,
    wallet CHAR(42) NULL UNIQUE,
    google_id VARCHAR(255) NULL UNIQUE,
    created_at DATETIME NOT NULL
)
```

`google_id` uses a case-sensitive collation. This replaces the `ACCOUNTS` table from the wallet work, which has not been deployed. No migration is written; local databases are recreated.

### Settings in `tokens.txt`

- `GOOGLE_CLIENT_ID`: optional. Missing or empty turns Google login off.
- `GOOGLE_KEYS_URL`: optional, for tests. Ignored when `PRODUCTION` is `true`.

## Client

- The menu shows **Connect wallet** and **Sign in with Google** to guests. A signed-in player sees **Log out** and a button for the method they have not linked.
- `views/ts/auth/google.ts` loads Google's script and returns a token. `wallet.ts` keeps the wallet code. The signed-in user, session calls and change listener move to `views/ts/auth/session.ts`, which both use.
- Without a wallet, creating a sandbox, choosing a sandbox and opening 1v1 show "Connect a wallet to unlock this." instead of connecting.
- The name prompt appears only for accounts that have a wallet and no name.
- An invite link to a sandbox shows the same message and returns the player to the arena. Private sandboxes are not in the server list, so for them the existing "Invalid ID" message also mentions needing a wallet.
- Logging out returns the player to the arena.

### Messages

| Situation | Message |
|---|---|
| Linked | "Your wallet and Google login are now linked." |
| `409` | "This login belongs to another account, or your account already has a different one linked." |
| Google's script is blocked or offline | "Could not load Google sign-in. You can still connect a wallet." |
| Code or token expired | "Sign-in expired. Please try again." |

## Testing

**Rust unit tests** with a generated RSA key
- A valid token passes. Wrong signature, algorithm, issuer, audience, expired token, and unknown or reused code fail.
- The key cache honours expiry and limits refreshes.

**Integration tests** against MySQL
- Every row of the linking table, including that names and ELO survive.
- Two simultaneous links of the same login leave exactly one owner.
- Sessions of a deleted account stop working.
- The access rules for guests, Google-only and wallet accounts on each endpoint, including joining a sandbox.

**Browser tests** with a simulated Google script and test keys
- A Google-only player plays in the arena and is refused sandboxes and 1v1.
- Linking a wallet unlocks them, and a later Google login reaches the same account.
- Google login is hidden when not configured, and Google's script is not requested before the dialog opens.
- The existing wallet, guest and 1v1 tests still pass on the development and production builds.

**Manual check:** one real Google login, because the automated tests simulate Google.

## Documentation

`docs/LOCAL_SETUP.md` gains steps for creating the Google OAuth client ID. For local use, both `http://localhost` and `http://localhost:3000` are registered as JavaScript origins. No client secret is needed. The guide also covers the new settings, access rules and recreating the local database.

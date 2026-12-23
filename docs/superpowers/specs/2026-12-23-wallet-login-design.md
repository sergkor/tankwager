# Wallet login (replaces Firebase)

Status: approved

## Goal

Remove Firebase and Google Analytics so the game runs on a private VPS without a third-party login service. Players log in by signing a message with a browser wallet. Guest FFA keeps working without a wallet.

## Decisions

- Browser (injected) wallets only, using externally owned accounts. The server verifies signatures itself and makes no blockchain calls.
- Players start with an empty database. Firebase accounts are not migrated.
- Production has one domain with HTTPS, and a reverse proxy on the same machine as the server.

## Out of scope

- WalletConnect and smart contract wallets. Signature checking is isolated so they can be added later.
- Staking, escrow and payouts.
- VPS deployment guide (nginx, systemd, backups).
- Other external resources in the page: Google Fonts, jQuery, Font Awesome, SweetAlert and YouTube.
- Limiting one person to one account. Wallets are free, so ELO can still be gamed with several accounts.

## Login flow

1. The client finds wallets through EIP-6963, falling back to `window.ethereum`. If there are several, the player picks one.
2. The client requests the address with `eth_requestAccounts` and sends it to `POST /auth/nonce`.
3. The server builds the complete EIP-4361 message (domain, address, URI, version, chain ID 8453, nonce, issue and expiry times). It stores the message under the nonce for 5 minutes and returns both.
4. The wallet signs the message with `personal_sign`.
5. The client sends the nonce and signature to `POST /auth/verify`.
6. The server removes the stored message, whether or not verification succeeds, so a nonce works once. It recovers the signer from the stored text and compares it with the stored address.
7. On success, the server finds or creates the account, creates a session and sets the cookie.

The server never parses a message supplied by the client. The chain ID is only part of the signed text; the wallet does not need to switch networks.

## Server

### New module: `server/src/auth/`

| File | Responsibility |
|---|---|
| `signature.rs` | Recover an address from a message and a 65-byte signature. Pure functions; uses `k256` and `sha3`. |
| `challenge.rs` | Create, store, expire and consume sign-in messages. In memory, capped at 10,000 entries. |
| `session.rs` | Create, look up and revoke sessions, and build cookies. |
| `request.rs` | Allowed origins and the client IP. |
| `routes.rs` | The HTTP endpoints below. |

### Endpoints

| Endpoint | Success | Failure |
|---|---|---|
| `POST /auth/nonce` `{address}` | `200 {nonce, message}` | `400` invalid address, `503` too many pending logins |
| `POST /auth/verify` `{nonce, signature}` | `200 {uid, name}` and cookie | `401` expired, reused or wrong signature |
| `GET /auth/me` | `200 {uid, name}` | `401` not logged in |
| `POST /auth/logout` | `204`, session revoked, cookie cleared | |

`name` is `null` until the player registers one. `/auth/me` and `/auth/verify` make `/is_registered` unnecessary, so it is removed.

### Database

```sql
ACCOUNTS (wallet CHAR(42) PRIMARY KEY, uid CHAR(32) UNIQUE NOT NULL, created_at DATETIME NOT NULL)
SESSIONS (token_hash CHAR(64) PRIMARY KEY, uid CHAR(32) NOT NULL, expires_at DATETIME NOT NULL)
```

- `wallet` is stored in lowercase. `uid` is random and is the ID the existing game code uses, so wallet addresses never reach other players.
- `USERS` keeps its structure and gains a unique index on `name`.
- Session tokens are 32 random bytes. Only their SHA-256 hash is stored. Expired rows are deleted at startup and hourly.

### Session cookie

`session=<token>; HttpOnly; SameSite=Strict; Path=/; Max-Age=604800`, plus `Secure` when `PRODUCTION` is `true`.

### Changes to existing code

- `/create_server` and `/register` read the session cookie and return `401` without a valid session. `/create_server` becomes `POST`, because it changes state.
- `/scoring` and `/1v1` read the cookie during the WebSocket handshake. The `token` query parameter is removed. `/scoring` still accepts guests; `/1v1` returns `401`.
- `/register` changes only the name of an existing player. Today it also resets their ELO.
- The allow-everything CORS policy is replaced by an `ALLOWED_ORIGINS` list in `tokens.txt`. Authenticated endpoints and WebSocket handshakes reject other origins with `403`. The sign-in domain comes from the matching list entry.
- In production, the client IP comes from `X-Real-IP` only when the connection is from loopback. Otherwise the socket address is used. A missing header no longer crashes the connection.
- `get_token_information`, `FIREBASE_API_KEY` and the `firebase-auth` crate are removed.

Session lookups happen before the global game lock is taken, and run on a blocking thread, so logins do not stall the game loop.

## Client

- `views/ts/auth/firebase.ts` is replaced by `views/ts/auth/wallet.ts`. It exposes `current_user`, `connect()`, `logout()` and `on_change()`.
- `views/public/index.html` loses the Firebase script and the Google Analytics tag. The Google button becomes **Connect wallet** / **Log out**.
- `elements.ts`, `websocket.ts` and `base_entity.ts` use the new module. Text mentioning Google is updated, including `information.txt`.
- On page load, `/auth/me` restores the session. If the server is unreachable, the player is treated as a guest.
- After login or logout, the client reconnects so the game connection uses the new identity.
- Local server URLs use the page's hostname, because a strict cookie is not sent between `127.0.0.1` and `localhost`.
- The `firebase` npm package is removed.

### Messages shown to players

| Situation | Message |
|---|---|
| No wallet found | "No wallet found. Install a browser wallet, or open this page in your wallet app's browser." |
| Request rejected | "Sign-in cancelled." |
| Expired code | "Sign-in expired. Please try again." |
| Signature is not 65 bytes | "Smart contract wallets are not supported yet." |

## Testing

**Rust unit tests**
- Signature recovery against a known test vector; wrong signer, altered message and malformed input fail.
- Nonces expire, work once, and respect the cap.
- Origin matching and client IP selection, including a spoofed `X-Real-IP`.

**Integration tests** against the local MySQL container
- Login creates one account; a second login reuses it.
- Expired and revoked sessions are rejected.
- Registering again keeps ELO. A name already in use returns `409`.

**Browser tests** with throwaway keys behind a mock wallet
- Guest FFA still works.
- Log in, register, reload, and log out.
- Create a sandbox as host; a guest cannot.
- Two players complete a 1v1 and both ELO ratings change.
- No requests go to Firebase or Google Analytics, and no wallet address appears in responses to other players.

## Documentation

`docs/LOCAL_SETUP.md` is updated: new `tokens.txt` keys, wallet login steps, running the tests, and the `X-Real-IP` and `ALLOWED_ORIGINS` production settings.

# Pot Games on the Game Server (part 3b)

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans. This plan is carried out in the session that wrote it, so it records decisions, interfaces and tests instead of repeating the code.

**Goal:** Let the game server run 1v1 games for USDC: invitations, seats, results and recovery.

**Architecture:** `game/pot.rs` decides the one result of a game. `pots/` follows the chain through the signing service, keeps records in MySQL, and starts games. The game loop only sends results through a channel, so it never waits for the database or network.

**Tech Stack:** Rust nightly-2024-07-20, axum 0.7, `mysql` 25, `reqwest` 0.12. No new dependencies.

**Spec:** `docs/superpowers/specs/2026-12-25-optional-wallet-usdc-pots-design.md`. The API comes from `2026-12-26-pot-signing-service.md`.

## Global Constraints

- Without `SETTLER_URL` and `SETTLER_SECRET` in `tokens.txt`, nothing changes for players.
- No database or network call of a pot runs under the game lock.
- A result is written once, before it is sent for signing.
- Deposits, players and states come from the chain, never from the client.
- Pot games need a session, a linked wallet and a registered name. They change ELO.
- Build and test with `--locked`. Work on `gh-pages` and commit locally.

## Decisions

| Decision | Reason |
|---|---|
| Players are identified by wallet, and their player ID is looked up when the game starts | Linking accounts can change a player ID while an invitation is open |
| A second table, `POT_SEATS`, keeps every ticket given out | A released ticket still works on-chain until it expires. If its owner deposits after all, the server knows their tanks and ELO |
| A wallet gets at most 3 tickets per match, with the ELO and tanks of the first | One player could otherwise hold a seat forever, or pick tanks after seeing the ELO |
| A seat is held for the ticket's 5 minutes plus 1 minute | A deposit made in the last second still needs 3 confirmations |
| An invitation accepts players only while its host is waiting, as in free games | Otherwise the opponent pays gas for a certain draw |
| A match with less than 30 minutes until its refund deadline becomes a draw | The loser could otherwise take a refund before the result arrives. The contract's timeout must therefore stay above 30 minutes |
| ELO for rating changes is read again when the game starts | An invitation can stay open for days |
| A round starts automatically only when both players are present | A player alone for 2 minutes would crash the server. Ranked games end before that, pots do not |

## API

| Request | Answer |
|---|---|
| `GET /pots/config` | `{enabled, escrow}`, where `escrow` is the signing service's `/status`, or null while it is unavailable |
| `GET /pots` | Listed games whose host is waiting and whose seat is free |
| `GET /pots/mine` | The player's own games that are not finished, and their latest results |
| `POST /pots` `{tanks, listed}` | `{id, elo, expires_at, signature}`, the host's ticket |
| `GET /pots/:id` | One game. Only its players see `game_id` and `signature` |
| `POST /pots/:id/join` `{tanks}` | The opponent's ticket |
| `POST /pots/:id/release` | Gives up the held seat |
| `POST /pots/:id/check` | Makes the server look at the chain again, for example after a cancellation |
| `GET /1v1/pot?id=` | The host's waiting WebSocket. Closes with 4069 and the game ID |

## Tasks

- [x] **1. Game rules.** `server/src/game/pot.rs`, `game/server.rs`, `game/entity/tank_entity.rs`, `server.rs`. Produces `PotRules::new(match_id, [host, opponent], results, now)`, `GameServer.pot` and `PotResult {match_id, winner}`. Tests: every row of the spec's rules table, exactly one result, and a player waiting alone.
- [x] **2. Signing service client and records.** `server/src/pots/settler.rs`, `store.rs`. Tests: seat races, ticket limits, one result only.
- [x] **3. Service and routes.** `server/src/pots/mod.rs`, `routes.rs`, `server.rs`. Tests against a fake signing service: a full game, late deposits, a returned ticket, cancellation, outages, retries and restarts.
- [x] **4. Documentation.** `docs/LOCAL_SETUP.md`: the two settings. The deployment guide follows in 3c.

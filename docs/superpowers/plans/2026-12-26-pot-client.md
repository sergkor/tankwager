# Pot Games in the Browser (part 3c)

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans. This plan was carried out in the session that wrote it, so it records decisions, interfaces and tests instead of repeating the code.

**Goal:** Let players create, join, cancel and finish 1v1 games for USDC in the browser, and claim their balance.

**Architecture:** `views/ts/pots/escrow.ts` talks to the player's wallet. `views/ts/rendering/pots.ts` holds the screens and talks to the game server. Both follow the free invitations in `rendering/invites.ts`.

**Tech Stack:** TypeScript, webpack, Playwright. No new dependencies.

**Spec:** `docs/superpowers/specs/2026-12-25-optional-wallet-usdc-pots-design.md`. The API comes from `2026-12-26-pot-game-server.md`.

## Global Constraints

- Servers without a signing service show nothing about USDC.
- Names of other players are inserted as text only.
- Only the exact deposit is approved, never an unlimited amount.
- Players see both the possible win and loss, calculated by the contract, before they join.
- Money can always be taken out, even while new games are paused.

## Decisions

| Decision | Reason |
|---|---|
| Calls are encoded by hand | The contract has 8 functions with simple arguments. A library would add more code than the whole feature, and would have to survive the obfuscator |
| `GET /pots/config` returns the player's own wallet | The client must check that the selected address is the linked one |
| A pot has `holding` when its seat is held for the viewer | After a reload, the opponent must find the way back to a deposit that is not confirmed yet |
| The balance is read only from a wallet that already shares its address | Opening the menu must not open a wallet dialog |
| The address of a running game contains its pot | The client can show the result when the game closes, also after a reload |
| Pot games end with the usual "Arena closed" message | They can end by a draw or a player leaving, without a sixth win |
| After 1 minute without a result on the chain, the winner can send it | The service may have no ETH |

## Tasks

- [x] **1. Server:** `wallet` and `holding`, and the closing message. Tests: `cargo test --locked -- --include-ignored`.
- [x] **2. Wallet calls:** `EscrowWallet.connect`, `find`, `balance`, `quote`, `deposit`, `cancel`, `settle`, `refund`, `claim`.
- [x] **3. Screens:** `PotMenu.create`, `open`, `offer`, `connection_lost`, `game_over`, `refresh`.
- [x] **4. Browser tests:** `e2e/pots.test.mjs`, with its own chain and signing service. Helpers moved to `e2e/helpers.mjs`.
- [x] **5. Guides:** `docs/DEPLOYMENT.md`, `docs/LOCAL_SETUP.md` and the READMEs.

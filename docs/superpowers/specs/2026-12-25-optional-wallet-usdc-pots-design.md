# Optional wallet and USDC pots

Status: approved in discussion, awaiting review of this document

Extends the wallet and Google login designs of 2026-12-23. It replaces their access rules, changes one linking rule, and
replaces `MatchEscrow`.

## Goal

Nobody needs a wallet to play. A player who links one can put USDC into a 1v1, and anybody can accept the invitation
with their own amount. The contract calculates the prize from both deposits and both ELO ratings. Afterwards each player
can claim everything left in their balance.

## Decisions

- Each player risks an amount proportional to their chance of winning the match, up to their deposit.
- The chance is for the whole match (first to 6), not one round, and is capped at 90%.
- The fee is 2% of the winnings only. It goes to the collector address. Deposits, claims, draws and refunds are free.
- Invitations are links that can also be listed publicly.
- A separate signing service holds the keys, talks to the chain and submits results.
- Runs on Base Sepolia only until there is an independent audit and legal advice.

## Out of scope

- Mainnet deployment, pots in FFA or sandboxes, and more than two players.
- Smart contract wallets and WalletConnect.
- Using a claimable balance as the next deposit.
- Detecting players who lose on purpose or use several accounts.

## Access rules

| Action | Guest | Google or wallet login | Wallet linked |
|---|---|---|---|
| Arena, sandboxes, free 1v1 invites | Yes | Yes | Yes |
| Name, saved ELO, ranked matchmaking | No | Yes | Yes |
| Create or accept a pot game, claim USDC | No | No | Yes |

- `/register` and `/1v1` need a session, no longer a wallet. `/create_server` and sandbox connections need neither.
- Ranked matchmaking and pot games also need a registered name, because ELO is stored with it.
- Free invite games never change ELO. Ranked matchmaking and pot games do.

### Guest identity

Hosting a sandbox or holding a 1v1 seat needs an identity that survives a reconnect. The server gives guests a random
token in an `HttpOnly`, `SameSite=Strict` cookie and maps it in memory to a public ID starting with `guest:`. The token
never reaches other players. Guest IDs are never written to the database. An IP address can host one guest sandbox
at a time.

### Account linking

A Google-only account can now have a name and ELO, so linking may no longer delete it freely. This replaces the merge
rule for a wallet-only account meeting a Google-only account:

| Accounts with a registered name | Result |
|---|---|
| Neither | As today: the wallet account is kept |
| One | That account is kept and receives the other login |
| Both | `409`, nothing changes |

## Contract: `PotEscrow`

### Lifecycle

```
None --createMatch--> Open --joinMatch--> Active --settle---------> Settled
                       +--cancelMatch--> Cancelled <--refundExpired--+ (from Active)
```

| Function | Who | Effect |
|---|---|---|
| `createMatch(id, deposit, elo, expiresAt, signature)` | Host | Deposits any amount within the limits |
| `joinMatch(id, deposit, elo, expiresAt, signature)` | Opponent | Deposits their own amount and fixes both risks |
| `cancelMatch(id)` | Host, while Open | Returns the full deposit |
| `settle(id, winner, signature)` | Anyone | Credits balances. The zero address means a draw |
| `refundExpired(id)` | Either player, after the deadline | Credits both risks back |
| `claim()` | Anyone with a balance | Sends the caller's whole balance |

- Deposits need a USDC approval first. Limits start at 1 and 100 USDC, and the owner can change them for new deposits.
- The refund deadline is 1 hour after joining and is fixed at that moment.
- `cancelMatch` and the fee are paid out directly. If USDC refuses the transfer, the amount is added to the
  recipient's balance instead, so it cannot block anyone else.
- Pausing stops only creating and joining.
- Ownership, signer, collector, limits and timeout settings carry over from `MatchEscrow`.

### Signatures

EIP-712 domain: name `PotEscrow`, version `1`, chain ID and contract address.

- `Ticket(bytes32 id,address player,uint8 seat,uint16 elo,uint40 expiresAt)`: lets one wallet take one seat with one
  rating. Seat 1 is the host and seat 2 the opponent. Tickets last 5 minutes. No one can take an ID or seat without one.
- `Result(bytes32 id,address winner)`: `winner` must be one of the two players or the zero address.

### Prize calculation

The ELO difference gives the stronger player's match chance in basis points, using linear interpolation between these
points and a cap of 9000. The weaker player has the rest. A round chance is `1 / (1 + 10^(-gap/400))`; the table is the
chance of reaching 6 round wins first.

| Gap | 0 | 10 | 20 | 30 | 40 | 50 | 60 | 70 | 80 | 90 | 100 | 110 | 120 | 130 | 140+ |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| Chance | 5000 | 5389 | 5774 | 6152 | 6518 | 6870 | 7206 | 7522 | 7817 | 8090 | 8340 | 8567 | 8771 | 8953 | 9000 |

Between 130 and 140, interpolate towards the uncapped 9114, then apply the cap.

With deposits `dA`, `dB` and chances `pA`, `pB`:

- If `dA * pB <= dB * pA`: `riskA = dA` and `riskB = dA * pB / pA`.
- Otherwise: `riskB = dB` and `riskA = dB * pA / pB`.

Divisions round down. On joining, each player's `deposit - risk` is added to their balance and can be claimed at once.
On settlement:

- `fee = loserRisk * 200 / 10000`, paid to the collector.
- The winner's balance gets `winnerRisk + loserRisk - fee`. The loser's gets nothing more.
- In a draw or refund, each balance gets its own risk back, without a fee.

Example: the host is 100 ELO higher and both deposit 10 USDC. The host risks 10 and the opponent 1.990407, so the
opponent can claim 8.009593 at once.

| Result | Host | Opponent | Collector |
|---|---|---|---|
| Host wins | +1.950599 | -1.990407 | 0.039808 |
| Opponent wins | -10 | +9.80 | 0.20 |

Public view functions return the chance and both risks for given inputs, so the client shows the contract's own numbers.

## Invitations

1. The host picks six tanks, chooses free or pot, and whether to list the game publicly. A pot also needs an amount.
2. For a pot, the server fixes the host's ELO and tanks and requests a ticket. The invitation opens once the deposit
   is confirmed.
3. The host gets a link. Listed games also appear in the menu with the host's name, ELO and deposit.
4. The opponent opens the invitation and picks tanks. For a pot they enter an amount and see both risks and the
   possible win or loss before depositing.
5. For a free game, the first to accept gets the seat. For a pot, the first confirmed deposit gets it. The server holds
   the seat for a ticket's 5 minutes, so two people do not pay for the same seat.
6. The game starts when both players are connected.

- A pot invitation needs a deposit from both players. Without a wallet, the client offers to link one.
- ELO is the average rating over the categories of the six chosen tanks, as matchmaking uses today, rounded to the
  nearest whole number. Tanks cannot be changed after the ticket is issued.
- A listed game is hidden while its host is disconnected. Free invitations expire 10 minutes after the host leaves.
  Pot invitations stay until the host cancels.

## Game rules for pots

| Situation | Result |
|---|---|
| A player reaches 6 | They win |
| 20 minutes pass | More round wins wins; equal is a draw |
| A player disconnects after the start | 60 seconds to return, then the other wins |
| Both are disconnected for 60 seconds | Draw |
| A player does not connect within 3 minutes of the join | Draw |
| The game server restarts during the game | Draw |

The longest game ends about 25 minutes after joining, well before the 1 hour refund deadline.

## Components

### Signing service: `settler/`

A Node.js and TypeScript process using `viem`. It listens on loopback only and requires a shared secret. It holds two
keys: one signs tickets and results, the other pays gas. It stores nothing.

| Endpoint | Purpose |
|---|---|
| `POST /ticket` | Signs a ticket |
| `GET /match/:id` | Match state as of 3 confirmations |
| `POST /result` | Signs a result, submits it, and returns the signature and transaction hash |

`/result` checks the chain first, so repeating a request is safe. The keys come from the environment.

### Game server

| Unit | Responsibility |
|---|---|
| `server/src/auth/` | Guest identity, the new access rules and the linking rule |
| `server/src/invites.rs` | Creating, listing, accepting and expiring invitations |
| `server/src/pots.rs` | Pot records, calls to the signing service, and result retries |
| `server/src/game/server.rs` | An invite 1v1 mode, the time limit, and reporting one final result |

`POT_MATCHES` stores the match ID, both players' IDs and wallets, ELO, tanks, state, result, signature and transaction
hash. The result is written once, before it is sent for signing, so two different results can never be signed.
Unsubmitted results are retried with increasing delays, and at startup. Network and database calls never hold the
game lock.

The server checks the players, deposits and state on-chain before starting a pot game. The client's word is never used.

### Client

- The menu no longer locks sandboxes, names or 1v1 behind a wallet.
- New screens: create an invitation, open games, accept an invitation, and wallet balance with a **Claim** button.
- The client reads balances and sends approvals and transactions through the player's wallet, and asks it to switch to
  the configured network. It checks that the selected wallet address is the linked one.
- The claim button appears only with a balance above zero.
- If the server has not settled a finished game, the winner can submit the signed result themselves.

## Failures

| Failure | Behaviour |
|---|---|
| Signing service or chain unavailable | Free play is unaffected. New pots are disabled with a message. Results are retried |
| Player rejects a transaction | The invitation stays unopened, or the seat is released |
| Two confirmed deposits for one seat | Impossible: the contract accepts only the first |
| A deposit confirms after the seat hold ended | It still counts if the match was Open, and the server follows the chain |
| Gas wallet is empty | Logged as an error. Players can submit the signed result themselves |
| Pots are not configured | All pot features are hidden |

## What players have to trust

- The result signer decides ELO and winners. A stolen key cannot pay an outside wallet directly, but a thief could
  play and sign themselves as the winner. The owner can pause and replace the signer.
- The 90% cap means nobody risks more than 9 times the other. It limits, but does not prevent, gains from deliberately
  lowering ELO. Above a gap of about 133, the odds favour the stronger player.

## Testing

- **Contract:** unit, fuzz and invariant tests. The contract always holds at least all balances, open deposits and
  active risks; a risk never exceeds its deposit; a winner never ends with less than they risked; the table matches
  the formula.
- **Signing service:** against a temporary local chain, including repeated, failed and conflicting results.
- **Server:** access rules, guest identity, all linking cases, seat races, every game ending, and restart recovery.
- **Browser:** a guest plays a sandbox and a free invite; a Google player registers and plays ranked; two wallets
  complete a pot with unequal deposits and both claim; an account without deposits has nothing to claim.
- **Base Sepolia:** one full pot game before release.

## Build order

Each part gets its own implementation plan and can be released alone.

1. Optional wallet, guest identity, linking rule and free invitations.
2. `PotEscrow` with tests, deployment script and documentation. `MatchEscrow` is removed.
3. Signing service, pot games, client screens, deployment guide and end-to-end tests.

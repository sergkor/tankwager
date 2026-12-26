# Tankwager signing service

A small HTTP service that signs tickets and results for the [PotEscrow contract](../contracts/README.md) and submits
the results. It keeps the keys out of the game server. It listens on this machine only, stores nothing, and refuses every
chain except Base Sepolia and local test chains.

The game server uses it once `SETTLER_URL` and `SETTLER_SECRET` are set in `server/tokens.txt`. To run it on a server, see
[DEPLOYMENT.md](../docs/DEPLOYMENT.md#games-for-usdc).

## Setup

You need Node.js 18 or newer, and a deployed `PotEscrow`. From this directory:

```sh
npm ci
npm run build
cp .env.example .env
```

Fill in `.env`. Its comments explain each setting. It holds two keys:

| Key | Purpose | Funds |
| --- | --- | --- |
| `SIGNER_PRIVATE_KEY` | Signs tickets and results. Must belong to the contract's `signer`. | None |
| `GAS_PRIVATE_KEY` | Pays for submitting results. | A little ETH on Base Sepolia |

Then start it:

```sh
(set -a && . ./.env && npm start)
```

It prints `Signing for 0x...`. If a setting cannot work, it stops and says which one.

## API

Every request needs the header `Authorization: Bearer <SHARED_SECRET>`. Addresses in answers are lowercase, and amounts
are strings in units of 0.000001 USDC.

| Request | Body | Answer |
| --- | --- | --- |
| `GET /status` | | `chain_id`, `escrow`, `usdc`, `min_deposit`, `max_deposit`, `paused` |
| `POST /ticket` | `id`, `player`, `seat` (1 host, 2 opponent), `elo` | `expires_at` (in 5 minutes), `signature` |
| `GET /match/<id>` | | The match as of 3 confirmations: `status`, and for both players the address, ELO, deposit and risk; `refundable_at` |
| `POST /result` | `id`, `winner` (`null` for a draw) | `state`, `signature`, `transaction` |

The `state` of a result:

| State | Meaning | What to do |
| --- | --- | --- |
| `settled` | Final | Nothing |
| `submitted` | Sent, but not in a block yet | Ask again later |
| `signed` | Could not be sent, for example because the gas wallet is empty | Ask again later. Players can submit the signature themselves |

| Error | Meaning |
| --- | --- |
| `400`, `413` | The request is invalid |
| `401` | Wrong secret |
| `409` | The chain's state does not allow this result. Asking again will not help |
| `503` | The chain is unavailable. Ask again later |

Repeating a result is safe. **Never ask for two different winners of one match.** The service refuses the second one
only once the first is being submitted or is on the chain, so the caller must save its result before asking.

## Tests

```sh
npm test
```

They need [Foundry](https://getfoundry.sh) and the contract's packages (`npm ci` in `../contracts`). They start their own
local chain with new random keys, and stop it afterwards.

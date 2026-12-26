# Tankwager pot escrow

`PotEscrow` holds the USDC of 1v1 matches played off-chain. Each player deposits any amount, and the contract works out
from both ELO ratings how much of it they risk. The winner gets the other player's risk minus a fixed 2% fee. Everything
a player can take out collects in one balance, which they claim.

**Status: unaudited testnet prototype. Do not use it with real funds yet.** See [Before mainnet](#before-mainnet).

## Setup

You need [Foundry](https://getfoundry.sh) and Node.js 18 or newer. From this directory:

```sh
npm ci
forge build
```

npm installs OpenZeppelin and forge-std too, so there are no git submodules.

## Tests

```sh
forge test          # unit, fuzz and invariant tests
npm run test:ts     # signs with viem, plays matches on a temporary local chain and recalculates the odds
```

`npm run test:ts` starts its own `anvil` with new random keys and stops it afterwards.

## Match lifecycle

```
None --createMatch--> Open --joinMatch--> Active --settle---------> Settled
                       +--cancelMatch--> Cancelled <--refundExpired--+ (from Active)
```

| Step | Who | What happens |
| --- | --- | --- |
| `createMatch(id, deposit, elo, expiresAt, signature)` | Host | Deposits any amount within the limits. Needs a USDC approval first. |
| `joinMatch(id, deposit, elo, expiresAt, signature)` | Opponent | Deposits their own amount. Both risks and the refund deadline are fixed now. |
| `cancelMatch(id)` | Host | Before anyone joins: the whole deposit is sent back. |
| `settle(id, winner, signature)` | Anyone | Adds the winnings to the winner's balance. A zero `winner` is a draw: both get their risk back, no fee. |
| `refundExpired(id)` | Either player | After the deadline (1 hour by default): both get their risk back. |
| `claim()` | Anyone with a balance | Sends the caller their whole balance. |

- **Tickets.** Creating and joining need a ticket signed by the server. It lets one wallet take one seat of one match
  with one rating, and it expires.
- **Failed payments.** USDC can block addresses. If it refuses a returned deposit or the fee, the amount is added to the
  recipient's balance, and everyone else is still paid.
- **Pausing** stops only `createMatch` and `joinMatch`. Players can always get out.
- **Ids** can never be reused, even after a cancellation.
- **Late results** are still accepted after the deadline, until a player takes the refund.

## How the prize is calculated

The rating difference gives the stronger player's chance of winning a first-to-6 match. It is capped at 90%, which
applies from a difference of 133. The chances in between are interpolated:

| Difference | 0 | 20 | 40 | 60 | 80 | 100 | 120 | 133 or more |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Chance | 50% | 57.74% | 65.18% | 72.06% | 78.17% | 83.40% | 87.71% | 90% |

Each player risks an amount proportional to their chance. One of them risks their whole deposit, and the rest of the
other's deposit can be claimed at once. The fee is 2% of what the loser risked.

Example: the host is rated 100 higher and both deposit 10 USDC. The host risks 10 and the opponent 1.990407, so the
opponent can claim 8.009593 right after joining.

| Result | Host | Opponent | Collector |
| --- | --- | --- | --- |
| Host wins | +1.950599 | -1.990407 | 0.039808 |
| Opponent wins | -10 | +9.80 | 0.20 |

`quote` returns both risks for any deposits and ratings, and `winChance` returns the chance. Both use the same code as
`joinMatch`.

## What the server must do

[`ts/signatures.ts`](ts/signatures.ts) shows how to sign. This is the EIP-712 data:

| Part | Value |
| --- | --- |
| Domain | `name: "PotEscrow"`, `version: "1"`, `chainId`, `verifyingContract` |
| Ticket | `Ticket(bytes32 id,address player,uint8 seat,uint16 elo,uint40 expiresAt)`. Seat 1 is the host, seat 2 the opponent. |
| Result | `Result(bytes32 id,address winner)` |

1. **Use a new random id for every match**, and let tickets expire after 5 minutes.
2. **Check the match on-chain before starting the game**, after a few confirmations: both players, both deposits and
   the status. Never rely on what a client says.
3. **End every game well before the refund deadline.** After it, the losing player can take a refund before the result
   arrives.
4. **Sign exactly one result per match, and submit it promptly.** If you signed two, whichever is submitted first counts.

The [signing service](../settler/README.md) does the signing and submitting for the game server.

## Deploy to Base Sepolia

Base Sepolia is Base's test network (chain ID `84532`). Its ETH and USDC are free and worth nothing. Finish
[Setup](#setup) first, and run everything below from this directory in one terminal.

### 1. Prepare the wallets

| Setting | What it is | Needs |
| --- | --- | --- |
| `DEPLOYER_PRIVATE_KEY` | Pays for the deployment and gets no rights over the contract. Use a new throwaway wallet. | Base Sepolia ETH |
| `OWNER_ADDRESS` | Can pause new matches and change settings. Keep its key safe. | ETH only to change settings |
| `SIGNER_ADDRESS` | The wallet that signs tickets and results. The [signing service](../settler/README.md) needs its key. | Nothing |
| `COLLECTOR_ADDRESS` | Receives the 2% fee on winnings. | Nothing |

Use a different wallet for each. `cast wallet new` creates one and prints its address and private key.

Get Base Sepolia ETH for the deployer's address from one of
[Base's faucets](https://docs.base.org/base-chain/network-information/network-faucets). The deployment costs well under
0.001 ETH.

### 2. Fill in the settings

```sh
cp .env.example .env
```

Edit `.env`. Git ignores it. On Base Sepolia, `USDC_ADDRESS` is `0x036CbD53842c5426634e7929541eC2318f3dCF7e`; check it
against [Circle's list](https://developers.circle.com/stablecoins/usdc-contract-addresses).

Then load the settings and check the deployer's balance:

```sh
set -a; source .env; set +a
cast balance --ether "$(cast wallet address "$DEPLOYER_PRIVATE_KEY")" --rpc-url "$BASE_SEPOLIA_RPC_URL"
```

The balance must be above 0. The simulation in the next step does not notice an empty wallet.

### 3. Simulate

This sends nothing:

```sh
forge script script/Deploy.s.sol --rpc-url "$BASE_SEPOLIA_RPC_URL"
```

Check that the chain ID is `84532` and that every printed address is right. USDC cannot be changed after deployment.

### 4. Deploy

```sh
forge script script/Deploy.s.sol --rpc-url "$BASE_SEPOLIA_RPC_URL" --broadcast
```

Wait for `ONCHAIN EXECUTION COMPLETE & SUCCESSFUL`, then save the address printed after `PotEscrow:`. It is also in
`broadcast/Deploy.s.sol/84532/run-latest.json`, which Git ignores.

### 5. Check the contract

```sh
ESCROW=0xYourDeployedAddress
for getter in usdc owner signer collector; do
  echo "$getter: $(cast call "$ESCROW" "$getter()(address)" --rpc-url "$BASE_SEPOLIA_RPC_URL")"
done
```

The four addresses must match `.env`. You can also open `https://sepolia.basescan.org/address/<address>`.

### 6. Publish the source code

This lets anyone read the contract on a block explorer. `ESCROW` is still set from step 5:

```sh
ARGS=$(cast abi-encode "constructor(address,address,address,address)" \
  "$USDC_ADDRESS" "$OWNER_ADDRESS" "$SIGNER_ADDRESS" "$COLLECTOR_ADDRESS")

# Blockscout, no API key needed
forge verify-contract "$ESCROW" src/PotEscrow.sol:PotEscrow --chain 84532 --constructor-args "$ARGS" \
  --verifier blockscout --verifier-url https://base-sepolia.blockscout.com/api/ --watch

# BaseScan, with a free Etherscan API key in ETHERSCAN_API_KEY
forge verify-contract "$ESCROW" src/PotEscrow.sol:PotEscrow --chain 84532 --constructor-args "$ARGS" \
  --verifier etherscan --etherscan-api-key "$ETHERSCAN_API_KEY" --watch
```

To play for USDC in the game, continue with [Games for USDC](../docs/DEPLOYMENT.md#games-for-usdc). Players get test USDC
from [Circle's faucet](https://faucet.circle.com).

### If something goes wrong

| Message | Fix |
| --- | --- |
| `Insufficient funds for gas` | The deployer has no Base Sepolia ETH. ETH on Sepolia or Base mainnet does not count. |
| `environment variable ... not found` | Load the settings again: `set -a; source .env; set +a`. |
| `429` or timeouts | The public RPC limits requests. Wait, or put another provider's Base Sepolia URL in `.env`. |

Every deployment creates a new, separate contract. To replace one, `pause()` the old contract and deploy again.

## Owner settings

| Function | Default | Limits |
| --- | --- | --- |
| `setDepositBounds` | 1 to 100 USDC | Minimum at least 0.01. Applies to new deposits, also in matches already open. |
| `setTimeout` | 1 hour | 15 minutes to 24 hours. Applies to matches joined afterwards. Keep it well above 30 minutes, or the game server makes every game a draw. |
| `setSigner` | From deployment | Unused tickets and results of the old signer stop working. |
| `setCollector` | From deployment | Also applies to matches being played. |
| `pause`, `unpause` | Not paused | |

The 2% fee and the odds are fixed in the code and cannot be changed. Ownership moves in two steps: `transferOwnership`,
then `acceptOwnership` from the new owner.

## What you have to trust

- **The signer decides ratings and winners.** A stolen signer key cannot pay an outside wallet, but a thief can join
  matches as a player and sign themselves as the winner. If that happens: `pause()`, then `setSigner(newAddress)`.
- **The owner can replace the signer**, so the owner has the same power.
- **Players can lower their rating on purpose** to get better odds. The 90% cap limits what that can earn, but does not
  prevent it.
- **USDC's issuer** can block any address, including this contract. Then nothing can be paid out until it is unblocked.

## Before mainnet

- Get an independent audit.
- Use a multisig as the owner.
- Keep the signer key in a key management service or on hardware.
- Add an overall time limit to 1v1 games.
- Get legal advice: staking money on games is regulated in many countries.

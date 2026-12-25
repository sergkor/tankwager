# Tankwager match escrow

`MatchEscrow` holds the USDC stakes of 1v1 matches. Both players deposit the same amount, the game is played off-chain,
and the winner takes the pot minus a fixed 2% fee.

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
npm run test:ts     # signs with viem and settles on a temporary local chain
```

`npm run test:ts` starts its own `anvil` with new random keys and stops it afterwards.

## Match lifecycle

```
None --createMatch--> Open --joinMatch--> Active --settle---------> Settled
                       |                    |
                       +--cancelMatch--+    +--refundExpired--> Cancelled
                                       +----------------------> Cancelled
```

| Step | Who | What happens |
| --- | --- | --- |
| `createMatch(id, stake)` | Player 1 | Deposits the stake. Needs a USDC approval first. |
| `joinMatch(id)` | Player 2 | Deposits the same stake. The refund deadline is fixed now. |
| `cancelMatch(id)` | Player 1 | Before anyone joins: full refund. |
| `settle(id, winner, signature)` | Anyone | Pays the winner the pot minus 2%. A zero `winner` is a draw: both get a full refund, no fee. |
| `refundExpired(id)` | Either player | After the deadline (1 hour by default): both get a full refund. |
| `withdraw()` | Anyone owed money | Collects a payment that failed earlier. |

With 10 USDC each, the winner gets 19.60 and the fee wallet 0.40.

- **Failed payments.** USDC can block addresses. If a payment is refused, the contract records it in `owed` and emits
  `PaymentOwed`, and everyone else is still paid. The account collects it later with `withdraw()`.
- **Pausing** stops only `createMatch` and `joinMatch`. Players can always get out.
- **Ids** can never be reused, even after a cancellation.
- **Late results** are still accepted after the deadline, until a player takes the refund.

## What the game server must do

[`ts/signResult.ts`](ts/signResult.ts) shows how to sign a result. The server signs this EIP-712 data:

| Part | Value |
| --- | --- |
| Domain | `name: "MatchEscrow"`, `version: "1"`, `chainId`, `verifyingContract` |
| Type | `Result(bytes32 id,address winner)` |

1. **Check the match before starting the game.** When `MatchJoined` arrives, call `getMatch(id)` and compare both
   players and the stake with what you expect. Anyone can use an id first or take the second seat. If a stranger did,
   do not start the game: sign a draw, which refunds both.
2. **Wait for confirmations** before trusting an event.
3. **End every game well before the deadline.** After it, the losing player can take a refund before the result
   arrives. The game currently has no overall time limit, so it needs one before stakes are used.
4. **Sign exactly one result per match, and submit it promptly.** If you signed two, whichever is submitted first counts.

The server has not been connected to this contract yet.

## Deploy to Base Sepolia

Base Sepolia is Base's test network (chain ID `84532`). Its ETH and USDC are free and worth nothing. Finish
[Setup](#setup) first, and run everything below from this directory in one terminal.

### 1. Prepare the wallets

| Setting | What it is | Needs |
| --- | --- | --- |
| `DEPLOYER_PRIVATE_KEY` | Pays for the deployment and gets no rights over the contract. Use a new throwaway wallet. | Base Sepolia ETH |
| `OWNER_ADDRESS` | Can pause new matches and change settings. Keep its key safe. | ETH only to change settings |
| `RESULT_SIGNER_ADDRESS` | The wallet the game server signs results with. The server will need its key later. | Nothing |
| `FEE_RECIPIENT_ADDRESS` | Receives the 2% fee. | Nothing |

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

Wait for `ONCHAIN EXECUTION COMPLETE & SUCCESSFUL`, then save the address printed after `MatchEscrow:`. It is also in
`broadcast/Deploy.s.sol/84532/run-latest.json`, which Git ignores.

### 5. Check the contract

```sh
ESCROW=0xYourDeployedAddress
for getter in usdc owner resultSigner feeRecipient; do
  echo "$getter: $(cast call "$ESCROW" "$getter()(address)" --rpc-url "$BASE_SEPOLIA_RPC_URL")"
done
```

The four addresses must match `.env`. You can also open `https://sepolia.basescan.org/address/<address>`.

### 6. Publish the source code

This lets anyone read the contract on a block explorer. `ESCROW` is still set from step 5:

```sh
ARGS=$(cast abi-encode "constructor(address,address,address,address)" \
  "$USDC_ADDRESS" "$OWNER_ADDRESS" "$RESULT_SIGNER_ADDRESS" "$FEE_RECIPIENT_ADDRESS")

# Blockscout, no API key needed
forge verify-contract "$ESCROW" src/MatchEscrow.sol:MatchEscrow --chain 84532 --constructor-args "$ARGS" \
  --verifier blockscout --verifier-url https://base-sepolia.blockscout.com/api/ --watch

# BaseScan, with a free Etherscan API key in ETHERSCAN_API_KEY
forge verify-contract "$ESCROW" src/MatchEscrow.sol:MatchEscrow --chain 84532 --constructor-args "$ARGS" \
  --verifier etherscan --etherscan-api-key "$ETHERSCAN_API_KEY" --watch
```

To try a match, get test USDC for two player wallets from [Circle's faucet](https://faucet.circle.com).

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
| `setStakeBounds` | 1 to 100 USDC | Minimum above 0. Applies to new matches. |
| `setTimeout` | 1 hour | 15 minutes to 24 hours. Applies to matches joined afterwards. |
| `setResultSigner` | From deployment | Unused signatures of the old signer stop working. |
| `setFeeRecipient` | From deployment | Also applies to matches being played. |
| `pause`, `unpause` | Not paused | |

The 2% fee is a constant and cannot be changed. Ownership moves in two steps: `transferOwnership`, then
`acceptOwnership` from the new owner.

## What you have to trust

- **The result signer decides who wins.** A stolen signer key cannot pay an outside wallet, but a thief can join
  matches as a player and sign themselves as the winner. If that happens: `pause()`, then `setResultSigner(newAddress)`.
- **The owner can replace the signer**, so the owner has the same power.
- **USDC's issuer** can block any address, including this contract. Then nothing can be paid out until it is unblocked.

## Before mainnet

- Get an independent audit.
- Use a multisig as the owner.
- Keep the signer key in a key management service or on hardware.
- Add an overall time limit to 1v1 games.
- Get legal advice: staking money on games is regulated in many countries.

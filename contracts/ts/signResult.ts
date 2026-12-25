// How the game server signs a match result for MatchEscrow.
import { zeroAddress, type Address, type Hex, type LocalAccount } from "viem";

/** Must match RESULT_TYPEHASH and the EIP712 constructor arguments in src/MatchEscrow.sol. */
export const RESULT_TYPES = {
    Result: [
        { name: "id", type: "bytes32" },
        { name: "winner", type: "address" },
    ],
} as const;

export interface MatchResult
{
    /** The on-chain match id. */
    id: Hex;
    /** The winner's wallet, or null for a draw or an aborted game. */
    winner: Address | null;
}

/** The exact data the contract hashes. The chain ID and address stop a signature from working anywhere else. */
export function resultTypedData(escrow: Address, chainId: number, { id, winner }: MatchResult)
{
    return {
        domain: { name: "MatchEscrow", version: "1", chainId, verifyingContract: escrow },
        types: RESULT_TYPES,
        primaryType: "Result",
        message: { id, winner: winner ?? zeroAddress },
    } as const;
}

/**
 * Signs a result. Anyone can then submit it with `settle(id, winner, signature)`.
 * Load the account from a secret store or an environment variable, never from code.
 * Sign only one result per match: whichever is submitted first counts.
 */
export function signResult(account: LocalAccount, escrow: Address, chainId: number, result: MatchResult): Promise<Hex>
{
    return account.signTypedData(resultTypedData(escrow, chainId, result));
}

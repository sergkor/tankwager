// How the signing service signs tickets and results for PotEscrow.
import { zeroAddress, type Address, type Hex, type LocalAccount } from "viem";

/** Must match TICKET_TYPEHASH in src/PotEscrow.sol. */
export const TICKET_TYPES = {
    Ticket: [
        { name: "id", type: "bytes32" },
        { name: "player", type: "address" },
        { name: "seat", type: "uint8" },
        { name: "elo", type: "uint16" },
        { name: "expiresAt", type: "uint40" },
    ],
} as const;

/** Must match RESULT_TYPEHASH in src/PotEscrow.sol. */
export const RESULT_TYPES = {
    Result: [
        { name: "id", type: "bytes32" },
        { name: "winner", type: "address" },
    ],
} as const;

export const HOST_SEAT = 1;
export const OPPONENT_SEAT = 2;

export interface Ticket
{
    /** The on-chain match id. */
    id: Hex;
    /** The only wallet that can use the ticket. */
    player: Address;
    seat: typeof HOST_SEAT | typeof OPPONENT_SEAT;
    /** The player's rating as a whole number from 0 to 65535. */
    elo: number;
    /** Unix time in seconds. The ticket still works in this second. */
    expiresAt: number;
}

export interface MatchResult
{
    /** The on-chain match id. */
    id: Hex;
    /** The winner's wallet, or null for a draw or an aborted game. */
    winner: Address | null;
}

/** The chain ID and address stop a signature from working anywhere else. */
const domain = (escrow: Address, chainId: number) =>
    ({ name: "PotEscrow", version: "1", chainId, verifyingContract: escrow }) as const;

/** The exact ticket data the contract hashes. */
export function ticketTypedData(escrow: Address, chainId: number, ticket: Ticket)
{
    const { id, player, seat, elo, expiresAt } = ticket;
    return {
        domain: domain(escrow, chainId),
        types: TICKET_TYPES,
        primaryType: "Ticket",
        message: { id, player, seat, elo, expiresAt },
    } as const;
}

/** The exact result data the contract hashes. */
export function resultTypedData(escrow: Address, chainId: number, { id, winner }: MatchResult)
{
    return {
        domain: domain(escrow, chainId),
        types: RESULT_TYPES,
        primaryType: "Result",
        message: { id, winner: winner ?? zeroAddress },
    } as const;
}

/**
 * Lets one wallet take one seat with one rating. The player passes it to `createMatch` or `joinMatch`.
 * Load the account from a secret store or an environment variable, never from code.
 */
export function signTicket(account: LocalAccount, escrow: Address, chainId: number, ticket: Ticket): Promise<Hex>
{
    return account.signTypedData(ticketTypedData(escrow, chainId, ticket));
}

/**
 * Signs a result. Anyone can then submit it with `settle(id, winner, signature)`.
 * Sign only one result per match: whichever is submitted first counts.
 */
export function signResult(account: LocalAccount, escrow: Address, chainId: number, result: MatchResult): Promise<Hex>
{
    return account.signTypedData(resultTypedData(escrow, chainId, result));
}

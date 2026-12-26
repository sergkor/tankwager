import {
    createPublicClient, createWalletClient, http, isAddressEqual, parseAbi, zeroAddress,
    type Address, type Hex, type PublicClient
} from "viem";
import { signResult, signTicket, type Ticket } from "../../contracts/ts/signatures.js";
import type { Config } from "./config.js";

/** The parts of contracts/src/PotEscrow.sol that the service uses. */
const ABI = parseAbi([
    "struct Match { address host; uint16 hostElo; uint16 opponentElo; uint40 refundableAt; uint8 status; address opponent; uint64 hostDeposit; uint64 opponentDeposit; uint64 hostRisk; uint64 opponentRisk; }",
    "function getMatch(bytes32 id) view returns (Match)",
    "function settle(bytes32 id, address winner, bytes signature)",
    "function signer() view returns (address)",
    "function usdc() view returns (address)",
    "function minDeposit() view returns (uint256)",
    "function maxDeposit() view returns (uint256)",
    "function paused() view returns (bool)",
    "event MatchSettled(bytes32 indexed id, address indexed winner, uint256 prize, uint256 fee)"
]);

/** Base Sepolia, and local test chains. Real money needs an audit first, so other chains are refused. */
const ALLOWED_CHAINS = [84_532, 31_337];
const TICKET_LIFETIME = 5 * 60;
/** A block counts as its own first confirmation. */
const CONFIRMATIONS = 3n;
/** Blocks per search for a settlement. The public Base Sepolia RPC allows no more. */
const LOG_RANGE = 200n;
/** The longest refund deadline the contract allows, in seconds. */
const MAX_TIMEOUT = 24n * 60n * 60n;

const STATUSES = ["none", "open", "active", "settled", "cancelled"] as const;
export type Status = typeof STATUSES[number];

/** Amounts are strings in units of 0.000001 USDC. Addresses are in lowercase, as the game server stores them. */
export interface MatchState
{
    status: Status;
    host: Address | null;
    host_elo: number;
    host_deposit: string;
    host_risk: string;
    opponent: Address | null;
    opponent_elo: number;
    opponent_deposit: string;
    opponent_risk: string;
    /** Unix time in seconds, or 0 while nobody has joined. */
    refundable_at: number;
}

export interface EscrowStatus
{
    chain_id: number;
    escrow: Address;
    usdc: Address;
    min_deposit: string;
    max_deposit: string;
    paused: boolean;
}

export interface Settlement
{
    /** "signed": not submitted. "submitted": sent, but not in a block yet. "settled": final. */
    state: "signed" | "submitted" | "settled";
    signature: Hex;
    transaction: Hex | null;
}

/** The chain's state does not allow the request, and repeating it will not help. */
export class Conflict extends Error {}

const same_winner = (a: Address | null, b: Address | null) => isAddressEqual(a ?? zeroAddress, b ?? zeroAddress);

const lowercase = (address: Address) => address.toLowerCase() as Address;

export class Escrow
{
    /** Results being submitted, so that a repeated request does not send a second transaction. */
    private readonly settling = new Map<string, { winner: Address | null, result: Promise<Settlement> }>();
    /** The last transaction being sent. Sending one at a time gives each its own nonce. */
    private sending: Promise<unknown> = Promise.resolve();

    private constructor(
        private readonly config: Config,
        private readonly chain_id: number,
        private readonly client: PublicClient,
        private readonly receipt_timeout: number
    ) {}

    /** Connects, and refuses settings that cannot work. */
    public static async connect(config: Config, receipt_timeout: number = 30_000): Promise<Escrow>
    {
        const client = createPublicClient({ transport: http(config.rpc_url), pollingInterval: 1_000 });
        const chain_id = await client.getChainId();
        if (!ALLOWED_CHAINS.includes(chain_id)) throw new Error(`RPC_URL leads to chain ${chain_id}, not Base Sepolia (84532).`);

        const signer = await client.readContract({ address: config.escrow, abi: ABI, functionName: "signer" })
            .catch(() => { throw new Error("ESCROW_ADDRESS is not a PotEscrow on this chain."); });
        if (!isAddressEqual(signer, config.signer.address))
            throw new Error(`The contract expects signatures from ${signer}, but SIGNER_PRIVATE_KEY belongs to ${config.signer.address}.`);

        const escrow = new Escrow(config, chain_id, client, receipt_timeout);
        const latest = await client.getBlockNumber();
        await escrow.settlements(latest > LOG_RANGE ? latest - LOG_RANGE + 1n : 0n, latest)
            .catch(() => { throw new Error(`RPC_URL does not allow eth_getLogs over ${LOG_RANGE} blocks.`); });
        return escrow;
    }

    /** What the contract accepts now. Fails if the chain cannot be reached. */
    public async status(): Promise<EscrowStatus>
    {
        const read = <Name extends "usdc" | "minDeposit" | "maxDeposit" | "paused">(functionName: Name) =>
            this.client.readContract({ address: this.config.escrow, abi: ABI, functionName });
        const [usdc, min, max, paused] = await Promise.all([read("usdc"), read("minDeposit"), read("maxDeposit"), read("paused")]);
        return {
            chain_id: this.chain_id,
            escrow: lowercase(this.config.escrow),
            usdc: lowercase(usdc as Address),
            min_deposit: String(min),
            max_deposit: String(max),
            paused: paused as boolean
        };
    }

    public async ticket(ticket: Omit<Ticket, "expiresAt">): Promise<{ expires_at: number, signature: Hex }>
    {
        const expires_at = Math.floor(Date.now() / 1000) + TICKET_LIFETIME;
        const signature = await signTicket(this.config.signer, this.config.escrow, this.chain_id, { ...ticket, expiresAt: expires_at });
        return { expires_at, signature };
    }

    /** A match as of 3 confirmations. */
    public async confirmed_match(id: Hex): Promise<MatchState>
    {
        const latest = await this.client.getBlockNumber({ cacheTime: 0 });
        return this.read_match(id, latest >= CONFIRMATIONS ? latest - CONFIRMATIONS + 1n : 0n);
    }

    /**
     * Signs a result and submits it. Safe to repeat: a settled match is not submitted again.
     * The caller must never ask for two different winners, because an earlier signature stays valid.
     */
    public settle(id: Hex, winner: Address | null): Promise<Settlement>
    {
        const key = id.toLowerCase();
        const running = this.settling.get(key);
        if (running)
        {
            if (same_winner(running.winner, winner)) return running.result;
            return Promise.reject(new Conflict("Another result for this match is being submitted."));
        }
        const result = this.settle_once(id, winner).finally(() => this.settling.delete(key));
        this.settling.set(key, { winner, result });
        return result;
    }

    private async settle_once(id: Hex, winner: Address | null): Promise<Settlement>
    {
        const match = await this.read_match(id);
        if (match.status === "settled") return this.settled(id, winner, match);
        if (match.status !== "active") throw new Conflict(`The match is ${match.status}, not active.`);
        if (winner && ![match.host, match.opponent].some(player => same_winner(player, winner)))
            throw new Conflict("The winner is not a player of this match.");

        const signature = await this.sign(id, winner);
        let transaction: Hex | null = null;
        try
        {
            transaction = await this.submit(id, winner, signature);
            const receipt = await this.client.waitForTransactionReceipt({ hash: transaction, timeout: this.receipt_timeout });
            if (receipt.status === "success") return { state: "settled", signature, transaction };
        }
        catch (error)
        {
            // Only the short message: the full one repeats the whole request.
            const reason = (error as { shortMessage?: string }).shortMessage ?? (error as Error).message;
            console.error(`Could not ${transaction ? "confirm" : "submit"} the result of ${id}: ${reason}`);
        }

        // Somebody else may have submitted the same signature first.
        const now = await this.read_match(id).catch(() => null);
        if (now?.status === "settled") return this.settled(id, winner, now);
        if (now?.status === "cancelled") throw new Conflict("The match is cancelled, not active.");
        return { state: transaction ? "submitted" : "signed", signature, transaction };
    }

    private sign(id: Hex, winner: Address | null): Promise<Hex>
    {
        return signResult(this.config.signer, this.config.escrow, this.chain_id, { id, winner });
    }

    private submit(id: Hex, winner: Address | null, signature: Hex): Promise<Hex>
    {
        const send = async () =>
        {
            const call = { address: this.config.escrow, abi: ABI, functionName: "settle", args: [id, winner ?? zeroAddress, signature] } as const;
            const { request } = await this.client.simulateContract({ ...call, account: this.config.gas });
            const nonce = await this.client.getTransactionCount({ address: this.config.gas.address, blockTag: "pending" });
            const wallet = createWalletClient({ account: this.config.gas, transport: http(this.config.rpc_url) });
            return wallet.writeContract({ ...request, chain: null, nonce });
        };
        const sent = this.sending.then(send);
        this.sending = sent.catch(() => {});
        return sent;
    }

    /** Finds the transaction that settled a match, and checks that it had the same result. */
    private async settled(id: Hex, winner: Address | null, match: MatchState): Promise<Settlement>
    {
        const oldest = BigInt(match.refundable_at) - MAX_TIMEOUT; // Before this, nobody had joined.
        let to = await this.client.getBlockNumber({ cacheTime: 0 });
        for (;;)
        {
            const from = to >= LOG_RANGE ? to - LOG_RANGE + 1n : 0n;
            const [event] = await this.settlements(from, to, id);
            if (event)
            {
                if (!same_winner(event.args.winner!, winner)) throw new Conflict("The match was settled with another result.");
                return { state: "settled", signature: await this.sign(id, winner), transaction: event.transactionHash };
            }
            if (from === 0n || (await this.client.getBlock({ blockNumber: from })).timestamp < oldest)
                throw new Error(`Could not find the settlement of ${id}.`);
            to = from - 1n;
        }
    }

    private settlements(fromBlock: bigint, toBlock: bigint, id?: Hex)
    {
        return this.client.getContractEvents({
            address: this.config.escrow, abi: ABI, eventName: "MatchSettled", args: { id }, fromBlock, toBlock, strict: false
        });
    }

    /** Reads a match as of a block, or as of the latest one. */
    private async read_match(id: Hex, blockNumber?: bigint): Promise<MatchState>
    {
        const match = await this.client.readContract({ address: this.config.escrow, abi: ABI, functionName: "getMatch", args: [id], blockNumber });
        const player = (address: Address) => same_winner(address, null) ? null : lowercase(address);
        return {
            status: STATUSES[match.status],
            host: player(match.host),
            host_elo: match.hostElo,
            host_deposit: String(match.hostDeposit),
            host_risk: String(match.hostRisk),
            opponent: player(match.opponent),
            opponent_elo: match.opponentElo,
            opponent_deposit: String(match.opponentDeposit),
            opponent_risk: String(match.opponentRisk),
            refundable_at: match.refundableAt
        };
    }
}

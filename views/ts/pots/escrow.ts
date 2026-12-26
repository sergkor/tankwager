import { choose_provider, provider_of, REJECTED, WalletProvider } from "../auth/wallet";

/** What the contract accepts, as the server reports it. */
export interface EscrowInfo
{
    chain_id: number,
    escrow: string,
    usdc: string,
    min_deposit: string,
    max_deposit: string,
    paused: boolean
}

/** The server's permission to take a seat with a certain ELO. */
export interface Ticket
{
    id: string,
    elo: number,
    expires_at: number,
    signature: string
}

/** The first four bytes of each function's hash. The browser tests compare them with the contract. */
export const SELECTORS =
{
    "createMatch(bytes32,uint256,uint16,uint40,bytes)": "51913c66",
    "joinMatch(bytes32,uint256,uint16,uint40,bytes)": "cc6e9a9d",
    "cancelMatch(bytes32)": "c82db8f9",
    "settle(bytes32,address,bytes)": "1369b2b4",
    "refundExpired(bytes32)": "cc3e049b",
    "claim()": "4e71d92d",
    "balances(address)": "27e235e3",
    "quote(uint64,uint16,uint64,uint16)": "0f998a21",
    "approve(address,uint256)": "095ea7b3",
    "allowance(address,address)": "dd62ed3e",
    "balanceOf(address)": "70a08231"
};

/** Lets wallets add the network. Others only exist for tests. */
const NETWORKS: { [chain_id: number]: object } =
{
    84532:
    {
        chainId: "0x14a34",
        chainName: "Base Sepolia",
        nativeCurrency: { name: "Ether", symbol: "ETH", decimals: 18 },
        rpcUrls: ["https://sepolia.base.org"],
        blockExplorerUrls: ["https://sepolia.basescan.org"]
    }
};
/** The EIP-3085 error code for a network the wallet does not know. */
const UNKNOWN_NETWORK: number = 4902;
const NO_ADDRESS: string = "0x" + "0".repeat(40);

const RECEIPT_INTERVAL: number = 1_500;
const RECEIPT_TIMEOUT: number = 180_000;
/** Seconds a ticket must still be valid for when the deposit is sent. */
const TICKET_MARGIN: number = 20;

export const sleep = (duration: number) => new Promise(resolve => setTimeout(resolve, duration));

/** Amounts are in units of 0.000001 USDC. The contract's limits keep them exact as numbers. */
export const format_usdc = (units: number | string): string => String(Number(units) / 1_000_000);

/** Reads an amount typed by a player, or returns null if it is not one. */
export function parse_usdc(text: string): number | null
{
    return /^\d{1,9}(\.\d{1,6})?$/.test(text.trim()) ? Math.round(Number(text) * 1_000_000) : null;
}

/** One 32-byte word: a number, an address or a 32-byte ID. */
const word = (value: number | string): string =>
    (typeof value === "number" ? value.toString(16) : value.slice(2).toLowerCase()).padStart(64, "0");

/** Encodes a call whose last argument may be bytes, such as a signature. */
export function encode(name: keyof typeof SELECTORS, args: (number | string)[], bytes?: string): string
{
    let data = "0x" + SELECTORS[name] + args.map(word).join("");
    if (bytes !== undefined)
    {
        const content = bytes.slice(2);
        data += word((args.length + 1) * 32) + word(content.length / 2) + content.padEnd(Math.ceil(content.length / 64) * 64, "0");
    }
    return data;
}

/** The player's linked wallet, connected to the contract's network. */
export class EscrowWallet
{
    private constructor(private readonly provider: WalletProvider, private readonly info: EscrowInfo, private readonly address: string) {}

    /** Asks for the linked wallet and the right network. Returns null if the player picks no wallet. */
    public static async connect(info: EscrowInfo, address: string): Promise<EscrowWallet | null>
    {
        const provider = await provider_of(address) ?? await choose_provider();
        if (!provider) return null;

        const accounts: string[] = await provider.request({ method: "eth_requestAccounts" });
        if (!accounts.some(account => account.toLowerCase() === address))
            throw new Error(`Switch your wallet to ${address.slice(0, 6)}...${address.slice(-4)}, the address linked to your account.`);

        const chainId = "0x" + info.chain_id.toString(16);
        const is_ready = async () => Number(await provider.request({ method: "eth_chainId" })) === info.chain_id;
        if (!await is_ready())
        {
            try
            {
                await provider.request({ method: "wallet_switchEthereumChain", params: [{ chainId }] });
            }
            catch (error: any)
            {
                const network = NETWORKS[info.chain_id];
                if (error?.code !== UNKNOWN_NETWORK || !network) throw error;
                await provider.request({ method: "wallet_addEthereumChain", params: [network] });
            }
            if (!await is_ready()) throw new Error("Your wallet is on another network. Please switch it to Base Sepolia.");
        }
        return new EscrowWallet(provider, info, address);
    }

    /** The linked wallet if it can be read without asking the player for anything. */
    public static async find(info: EscrowInfo, address: string): Promise<EscrowWallet | null>
    {
        const provider = await provider_of(address);
        if (!provider || Number(await provider.request({ method: "eth_chainId" })) !== info.chain_id) return null;
        return new EscrowWallet(provider, info, address);
    }

    /** Calls a view function. Returns the words of its answer as numbers. */
    private async read(to: string, data: string): Promise<number[]>
    {
        const answer: string = await this.provider.request({ method: "eth_call", params: [{ from: this.address, to, data }, "latest"] });
        return (answer.slice(2).match(/.{64}/g) ?? []).map(word => parseInt(word, 16));
    }

    /** Sends a transaction and waits until it is in a block. */
    private async send(to: string, data: string, on_sent: () => void = () => {}): Promise<void>
    {
        const hash: string = await this.provider.request({ method: "eth_sendTransaction", params: [{ from: this.address, to, data }] });
        on_sent();
        for (const end = Date.now() + RECEIPT_TIMEOUT; Date.now() < end; await sleep(RECEIPT_INTERVAL))
        {
            const receipt = await this.provider.request({ method: "eth_getTransactionReceipt", params: [hash] }).catch(() => null);
            if (receipt && Number(receipt.status) === 1) return;
            if (receipt) throw new Error("The network refused the transaction. Only the network fee was spent.");
        }
        throw new Error("The network is slow. Check the transaction in your wallet before you try again.");
    }

    /** What the player can claim. */
    public async balance(): Promise<number>
    {
        const [balance] = await this.read(this.info.escrow, encode("balances(address)", [this.address]));
        if (balance === undefined) throw new Error("Could not read your balance.");
        return balance;
    }

    /** The host's and the opponent's risk, calculated by the contract. */
    public async quote(host_deposit: number, host_elo: number, deposit: number, elo: number): Promise<[number, number]>
    {
        const [host, opponent] = await this.read(this.info.escrow,
            encode("quote(uint64,uint16,uint64,uint16)", [host_deposit, host_elo, deposit, elo]));
        if (opponent === undefined) throw new Error("Could not calculate the risk.");
        return [host, opponent];
    }

    /** Deposits for a seat, after an approval if one is needed. `on_sent` runs once money may move. */
    public async deposit(seat: "host" | "opponent", ticket: Ticket, amount: number, on_sent: () => void): Promise<void>
    {
        const { usdc, escrow } = this.info;
        const [owned] = await this.read(usdc, encode("balanceOf(address)", [this.address]));
        if (!(owned >= amount)) throw new Error(`Your wallet has ${format_usdc(owned || 0)} USDC, which is not enough.`);

        const [allowed] = await this.read(usdc, encode("allowance(address,address)", [this.address, escrow]));
        // Only this deposit is approved, so the contract can never take more.
        if (!(allowed >= amount)) await this.send(usdc, encode("approve(address,uint256)", [escrow, amount]));

        if (Date.now() / 1_000 > ticket.expires_at - TICKET_MARGIN) throw new Error("That took more than 5 minutes. Please try again.");
        const name = seat === "host" ? "createMatch(bytes32,uint256,uint16,uint40,bytes)" : "joinMatch(bytes32,uint256,uint16,uint40,bytes)";
        await this.send(escrow, encode(name, [ticket.id, amount, ticket.elo, ticket.expires_at], ticket.signature), on_sent);
    }

    public cancel(id: string): Promise<void>
    {
        return this.send(this.info.escrow, encode("cancelMatch(bytes32)", [id]));
    }

    /** Submits a signed result. No winner is a draw. */
    public settle(id: string, winner: string | null, signature: string): Promise<void>
    {
        return this.send(this.info.escrow, encode("settle(bytes32,address,bytes)", [id, winner ?? NO_ADDRESS], signature));
    }

    public refund(id: string): Promise<void>
    {
        return this.send(this.info.escrow, encode("refundExpired(bytes32)", [id]));
    }

    public claim(): Promise<void>
    {
        return this.send(this.info.escrow, encode("claim()", []));
    }
}

/** What to tell the player about a failed wallet request. */
export function wallet_error(error: any): string
{
    if (error?.code === REJECTED) return "You cancelled the request in your wallet.";
    return error?.message || "Something went wrong. Please try again.";
}

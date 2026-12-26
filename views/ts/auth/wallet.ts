import session, { post } from "./session";

/** The part of an EIP-1193 wallet that the game uses. */
export interface WalletProvider
{
    request(args: { method: string, params?: unknown[] }): Promise<any>;
}

/** A wallet that announced itself through EIP-6963. */
interface AnnouncedWallet
{
    info: { uuid: string, name: string };
    provider: WalletProvider;
}

/** "0x" and 65 bytes. Smart contract wallets return other lengths. */
const SIGNATURE_LENGTH: number = 132;
/** The EIP-1193 error code for a request the player declined. */
export const REJECTED: number = 4001;

const wallets: Map<string, AnnouncedWallet> = new Map();

window.addEventListener("eip6963:announceProvider", (event: any) =>
{
    wallets.set(event.detail.info.uuid, event.detail);
});
window.dispatchEvent(new Event("eip6963:requestProvider"));

/** The wallet that already shares an address with this page. Never asks the player. */
export async function provider_of(address: string): Promise<WalletProvider | null>
{
    /** @ts-ignore */
    const providers: WalletProvider[] = [...[...wallets.values()].map(wallet => wallet.provider), window.ethereum].filter(Boolean);
    for (const provider of providers)
    {
        const accounts: string[] = await provider.request({ method: "eth_accounts" }).catch(() => []);
        if (accounts.some(account => account.toLowerCase() === address)) return provider;
    }
    return null;
}

/** Lets the player pick a wallet if they have several. Returns null if they cancel. */
export async function choose_provider(): Promise<WalletProvider | null>
{
    const announced = [...wallets.values()];
    if (announced.length === 0)
    {
        /** @ts-ignore */
        if (window.ethereum) return window.ethereum;
        throw new Error("No wallet found. Install a browser wallet, or open this page in your wallet app's browser.");
    }
    if (announced.length === 1) return announced[0].provider;

    /** @ts-ignore */
    const choice = await window.Swal.fire({
        title: "Choose a wallet",
        input: "select",
        inputOptions: new Map(announced.map(wallet => [wallet.info.uuid, wallet.info.name])),
        showCancelButton: true
    });
    return wallets.get(choice.value)?.provider ?? null;
}

async function sign_in(provider: WalletProvider): Promise<void>
{
    const [address] = await provider.request({ method: "eth_requestAccounts" });

    const challenge = await post("/auth/nonce", { address });
    if (!challenge.ok) throw new Error(await challenge.text() || "Could not start the login.");
    const { nonce, message } = await challenge.json();

    const hex = [...new TextEncoder().encode(message)].map(byte => byte.toString(16).padStart(2, "0")).join("");
    const signature: string = await provider.request({ method: "personal_sign", params: ["0x" + hex, address] });
    if (signature.length !== SIGNATURE_LENGTH) throw new Error("Smart contract wallets are not supported yet.");

    await session.finish("/auth/verify", { nonce, signature });
}

/** Logs in with a browser wallet. Throws an error whose message can be shown to the player. */
export default async function connect_wallet(): Promise<void>
{
    const provider = await choose_provider();
    if (!provider) return;

    try
    {
        await sign_in(provider);
    }
    catch (error: any)
    {
        throw error?.code === REJECTED ? new Error("Sign-in cancelled.") : error;
    }
}

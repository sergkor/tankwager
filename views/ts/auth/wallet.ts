import { SERVER_URLS } from "../const/consts";

/** A logged-in player. `name` is null until they register one. */
export interface User { uid: string, name: string | null }

/** The part of an EIP-1193 wallet that login uses. */
interface WalletProvider
{
    request(args: { method: string, params?: unknown[] }): Promise<any>;
}

/** A wallet that announced itself through EIP-6963. */
interface AnnouncedWallet
{
    info: { uuid: string, name: string };
    provider: WalletProvider;
}

type Listener = (user: User | null) => void;

/** "0x" and 65 bytes. Smart contract wallets return other lengths. */
const SIGNATURE_LENGTH: number = 132;
/** The EIP-1193 error code for a request the player declined. */
const REJECTED: number = 4001;

const API_URL: string = SERVER_URLS.nyc.replace("wss", "https").replace("ws", "http");

const wallets: Map<string, AnnouncedWallet> = new Map();
let user: User | null = null;
let listener: Listener = () => {};

window.addEventListener("eip6963:announceProvider", (event: any) =>
{
    wallets.set(event.detail.info.uuid, event.detail);
});
window.dispatchEvent(new Event("eip6963:requestProvider"));

function post(path: string, body: object): Promise<Response>
{
    return fetch(API_URL + path,
    {
        method: "POST",
        credentials: "include",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(body)
    });
}

function set_user(new_user: User | null): void
{
    user = new_user;
    listener(user);
}

/** Lets the player pick a wallet if they have several. Returns null if they cancel. */
async function choose_provider(): Promise<WalletProvider | null>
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

async function sign_in(provider: WalletProvider): Promise<User>
{
    const [address] = await provider.request({ method: "eth_requestAccounts" });

    const challenge = await post("/auth/nonce", { address });
    if (!challenge.ok) throw new Error(await challenge.text() || "Could not start the login.");
    const { nonce, message } = await challenge.json();

    const hex = [...new TextEncoder().encode(message)].map(byte => byte.toString(16).padStart(2, "0")).join("");
    const signature: string = await provider.request({ method: "personal_sign", params: ["0x" + hex, address] });
    if (signature.length !== SIGNATURE_LENGTH) throw new Error("Smart contract wallets are not supported yet.");

    const verified = await post("/auth/verify", { nonce, signature });
    if (verified.status === 401) throw new Error("Sign-in expired. Please try again.");
    if (!verified.ok) throw new Error("Could not log in. Please try again.");
    return verified.json();
}

const wallet =
{
    /** The logged-in player, or null for guests. */
    current_user: (): User | null => user,

    /** Logs in with a browser wallet. Throws an error whose message can be shown to the player. */
    async connect(): Promise<void>
    {
        const provider = await choose_provider();
        if (!provider) return;

        try
        {
            set_user(await sign_in(provider));
        }
        catch (error: any)
        {
            throw error?.code === REJECTED ? new Error("Sign-in cancelled.") : error;
        }
    },

    async logout(): Promise<void>
    {
        const response = await post("/auth/logout", {});
        if (!response.ok) throw new Error("Could not log out. Please try again.");
        set_user(null);
    },

    /** Loads the player from the session cookie. Falls back to guest if the server is unreachable. */
    async refresh(): Promise<void>
    {
        let restored: User | null = null;
        try
        {
            const response = await fetch(API_URL + "/auth/me", { credentials: "include" });
            if (response.ok) restored = await response.json();
        }
        catch (_) {}
        set_user(restored);
    },

    /** Sets the function called after every login, logout and refresh. */
    on_change(callback: Listener): void
    {
        listener = callback;
    }
};

export default wallet;

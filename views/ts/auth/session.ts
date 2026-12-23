import { SERVER_URLS } from "../const/consts";

/** A logged-in player. */
export interface User
{
    uid: string,
    /** Null until the player registers a name, which needs a wallet. */
    name: string | null,
    /** Players without a wallet can only play in the arena. */
    has_wallet: boolean,
    has_google: boolean
}

type Listener = (user: User | null) => void;

const API_URL: string = SERVER_URLS.nyc.replace("wss", "https").replace("ws", "http");

let user: User | null = null;
let listener: Listener = () => {};

export function post(path: string, body: object): Promise<Response>
{
    return fetch(API_URL + path,
    {
        method: "POST",
        credentials: "include",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(body)
    });
}

const session =
{
    /** Google's client ID, or null when Google login is turned off. */
    google_client_id: null as string | null,

    /** The logged-in player, or null for guests. */
    current_user: (): User | null => user,

    /** Whether everything beyond the arena is unlocked. */
    has_wallet: (): boolean => user !== null && user.has_wallet,

    /** Sends a verified login. Links it to the current account if the player is logged in. */
    async finish(path: string, body: object): Promise<void>
    {
        const response = await post(path, { ...body, link: user !== null });
        if (response.status === 401) throw new Error("Sign-in expired. Please try again.");
        if (response.status === 409) throw new Error("This login belongs to another account, or your account already has a different one linked.");
        if (!response.ok) throw new Error("Could not log in. Please try again.");
        user = await response.json();
        listener(user);
    },

    async logout(): Promise<void>
    {
        const response = await post("/auth/logout", {});
        if (!response.ok) throw new Error("Could not log out. Please try again.");
        // Guests cannot stay in a sandbox, so go back to the arena.
        window.location.hash = "";
        user = null;
        listener(user);
    },

    /** Loads the settings and the player. Falls back to guest if the server is unreachable. */
    async refresh(): Promise<void>
    {
        let restored: User | null = null;
        try
        {
            const [config, me] = await Promise.all(["/auth/config", "/auth/me"].map(path =>
                fetch(API_URL + path, { credentials: "include" })));
            if (config.ok) session.google_client_id = (await config.json()).google_client_id;
            if (me.ok) restored = await me.json();
        }
        catch (_) {}
        user = restored;
        listener(user);
    },

    /** Sets the function called after every login, link, logout and refresh. */
    on_change(callback: Listener): void
    {
        listener = callback;
    }
};

export default session;

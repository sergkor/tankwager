import { SERVER_URLS } from "../const/consts";

/** A logged-in player. */
export interface User
{
    uid: string,
    /** Null until the player registers a name. */
    name: string | null,
    /** Whether the player has linked a wallet. */
    has_wallet: boolean,
    has_google: boolean
}

type Listener = (user: User | null) => void;

export const API_URL: string = SERVER_URLS.nyc.replace("wss", "https").replace("ws", "http");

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

    /** This browser's guest ID, or null if it does not have one yet. */
    guest_id: null as string | null,

    /** The ID other players see, or null for guests who have not needed one yet. */
    player_id: (): string | null => user?.uid ?? session.guest_id,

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
        // The address may name a match or an invitation of this account, which a guest cannot continue.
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
            if (config.ok) ({ google_client_id: session.google_client_id, guest_id: session.guest_id = null } = await config.json());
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

import session, { API_URL, post } from "../auth/session";
import Client from "../client";
import { SERVER_URLS } from "../const/consts";

/** An open invitation to a free 1v1. */
interface Invite
{
    id: string,
    host_name: string,
    /** Null for players without a registered name. */
    host_elo: number | null,
    listed: boolean,
    /** Whether this player created it. */
    mine: boolean,
    host_online: boolean
}

const REFRESH_INTERVAL: number = 5_000;
const RETRY_DELAY: number = 2_000;
/** A connection open this long was not part of a series of drops. */
const STABLE_AFTER: number = 10_000;
const EXPIRED: string = "This invitation was already accepted, or it has expired.";

const BUSY: string = "Finish or leave your current 1v1 first.";

const show_error = (text: string) =>
    /** @ts-ignore */
    window.Swal.fire({ icon: "error", title: "Error", text });

/** Creating, listing and accepting invitations to free 1v1 games. */
export default class InviteMenu
{
    private readonly list: HTMLDivElement = document.getElementById("invites")! as HTMLDivElement;

    /** Whether a dialog to create or accept an invitation is open. */
    private asking: boolean = false;
    /** Whether the waiting connection has been retried, and has not been stable since. */
    private retried: boolean = false;

    public constructor(private readonly client: Client)
    {
        document.getElementById("invite-player")!.addEventListener("click", () => this.create());
        setInterval(() =>
        {
            const { container, menu_1v1 } = this.client.tankwager_elements;
            if (container.classList.contains("show") && menu_1v1.style.display === "block") this.client.tankwager_elements.refresh_games();
        }, REFRESH_INTERVAL);
    }

    /** What the server needs to know about this player. */
    private seat()
    {
        const { textbox } = this.client.tankwager_elements;
        return { name: textbox.value || session.current_user()?.name || "Guest", tanks: this.client.tankwager_elements.current_tanks() };
    }

    public team_name(): string
    {
        /** @ts-ignore */
        return window.teams_state.teams[window.teams_state.team_idx].name;
    }

    /** Says why there is no inviting or joining during a match. */
    public refused(): boolean
    {
        if (!this.client.tankwager_connection.in_match) return false;
        show_error(BUSY);
        return true;
    }

    /** Shows a dialog which closes if a match is found meanwhile. */
    public async ask(options: object): Promise<any>
    {
        this.asking = true;
        /** @ts-ignore */
        const result = await window.Swal.fire(options);
        this.asking = false;
        return result;
    }

    /** Makes room for "Match found!". */
    public match_found(): void
    {
        /** @ts-ignore */
        if (this.asking) window.Swal.close();
    }

    /** Checks again after a dialog, and leaves a finished match or a ranked search. False during a match. */
    public leave_search(): boolean
    {
        if (this.refused()) return false;
        const elements = this.client.tankwager_elements;
        this.client.tankwager_connection.leave_finished_match();
        // Not for an invitation link opened over the Scoring tab.
        if (elements.ranked.classList.contains("selected")) elements.abandon_search();
        return true;
    }

    /** Reports a failed create or accept. Leaving a match or a search may have left no connection. */
    public async failed(text: string): Promise<void>
    {
        if (!this.client.tankwager_connection.tankwager_connection) this.client.tankwager_elements.disconnect_server.click();
        await show_error(text);
    }

    /** Updates the list of public games. */
    public async refresh(): Promise<void>
    {
        const response = await fetch(API_URL + "/invites", { credentials: "include" }).catch(() => null);
        if (!response?.ok) return;
        const invites: Invite[] = await response.json();

        // Names come from other players, so they are only ever inserted as text.
        this.list.replaceChildren(...invites.filter(invite => !invite.mine).map(invite =>
        {
            const entry = document.createElement("div");
            entry.className = "invite-entry";
            const name = document.createElement("span");
            name.textContent = invite.host_name;
            const elo = document.createElement("span");
            elo.textContent = invite.host_elo === null ? "Guest" : `${invite.host_elo} ELO`;
            const join = document.createElement("button");
            join.textContent = "Join";
            join.addEventListener("click", () => this.offer(invite));
            entry.append(name, elo, join);
            return entry;
        }));
    }

    private async create(): Promise<void>
    {
        if (this.refused()) return;
        const result = await this.ask(
        {
            title: "Invite a player",
            icon: "info",
            text: `You will play with "${this.team_name()}". The game is free and does not change ELO.`,
            input: "checkbox",
            inputPlaceholder: "Let anybody join from the list of open games",
            confirmButtonText: "Create invitation",
            showCancelButton: true
        });
        if (!result.isConfirmed || !this.leave_search()) return;

        const response = await post("/invites", { ...this.seat(), listed: Boolean(result.value) }).catch(() => null);
        if (!response?.ok) return this.failed(await response?.text() || "Could not create the invitation. Please try again.");
        this.wait((await response.json()).id);
    }

    /** Follows an invitation link. Hosts continue to wait, and others can accept. */
    public async open(id: string): Promise<void>
    {
        const response = await this.load(id);
        const invite: Invite | null = response?.ok ? await response.json().catch(() => null) : null;
        if (invite?.mine) return this.wait(invite.id);
        if (!invite && response?.status !== 404) return this.open_failed(id);
        if (!invite) return this.expired();

        this.show_arena();
        await this.offer(invite);
    }

    private load(id: string): Promise<Response | null>
    {
        return fetch(`${API_URL}/invites/${encodeURIComponent(id)}`, { credentials: "include" }).catch(() => null);
    }

    /** The arena loads behind the dialog, in case the player does not accept. */
    private show_arena(): void
    {
        window.location.hash = "";
        this.client.tankwager_elements.reload_servers();
    }

    private expired(): void
    {
        this.show_arena();
        show_error(EXPIRED);
    }

    /** The invitation may still be there, so its address is kept for another try. */
    private async open_failed(id: string): Promise<void>
    {
        /** @ts-ignore */
        const result = await window.Swal.fire(
        {
            icon: "error",
            title: "Error",
            text: "Could not open the invitation. Please try again.",
            confirmButtonText: "Try again",
            showCancelButton: true,
            cancelButtonText: "Play without it",
            allowOutsideClick: false,
            allowEscapeKey: false
        });
        if (result.isConfirmed) return this.open(id);
        this.show_arena();
    }

    /** Connects as the host, and shows the link once connected. */
    private wait(id: string, retried: boolean = false): void
    {
        const connection = this.client.tankwager_connection;
        this.retried = retried;
        // Kept in the address, so reloading the page continues to wait.
        window.location.hash = `invite=${id}`;
        /** @ts-ignore */
        connection.reconnect(`${SERVER_URLS[connection.preferred_region]}/1v1/invite?id=${id}`);
        const socket = connection.tankwager_connection!;
        connection.listen("open", () =>
        {
            setTimeout(() =>
            {
                if (connection.tankwager_connection === socket && socket.readyState === WebSocket.OPEN) this.retried = false;
            }, STABLE_AFTER);
            this.show_link(id);
        });
    }

    /** Shows the link until somebody accepts. */
    private async show_link(id: string): Promise<void>
    {
        const link = window.location.origin + window.location.pathname + `#invite=${id}`;
        /** @ts-ignore */
        const result = await window.Swal.fire(
        {
            title: "Waiting for an opponent",
            text: "Share this link, and keep this page open.",
            input: "text",
            inputValue: link,
            inputAttributes: { readonly: "true" },
            confirmButtonText: "Copy link",
            // Returning false keeps the dialog open.
            preConfirm: async () =>
            {
                await navigator.clipboard.writeText(link).catch(() => {});
                return false;
            },
            showCancelButton: true,
            cancelButtonText: "Cancel invitation",
            allowOutsideClick: false,
            allowEscapeKey: false
        });
        // Also closes when a match starts or the connection ends.
        if (result.dismiss === "cancel") await this.cancel(id);
    }

    /** Cancels, unless somebody has accepted meanwhile. The connection stays until that is known. */
    private async cancel(id: string): Promise<void>
    {
        const connection = this.client.tankwager_connection;
        const socket = connection.tankwager_connection!;
        const response = await post(`/invites/${id}/cancel`, {}).catch(() => null);
        if (response?.ok) return this.stop_waiting();
        // Accepted or gone. The connection says which, with a match or by closing.
        if (response?.status === 404) return;

        if (connection.tankwager_connection !== socket) return;
        await show_error("Could not cancel the invitation. Please try again.");
        if (connection.tankwager_connection === socket && socket.readyState === WebSocket.OPEN) await this.show_link(id);
    }

    /** Leaves the waiting connection, and goes back to the arena. */
    private stop_waiting(): void
    {
        // A retry may have reopened the dialog while the cancel was on its way.
        /** @ts-ignore */
        window.Swal.close();
        const connection = this.client.tankwager_connection;
        if (connection.tankwager_connection?.url.includes("/1v1/invite")) connection.detach();
        this.client.tankwager_elements.disconnect_server.click();
    }

    /** Retries once, for example after a phone suspended the page, and then asks the host. */
    public async connection_lost(): Promise<void>
    {
        const id = window.location.hash.match(/^#invite=([0-9a-f]+)$/)?.[1];
        if (!id) return;
        const connection = this.client.tankwager_connection;
        const socket = connection.tankwager_connection;
        const unchanged = () => connection.tankwager_connection === socket && window.location.hash === `#invite=${id}`;

        if (!this.retried)
        {
            this.client.tankwager_elements.disconnected_message.innerText = "Connection lost. Reconnecting...";
            setTimeout(() => { if (unchanged()) this.wait(id, true); }, RETRY_DELAY);
            return;
        }

        const response = await this.load(id);
        if (!unchanged()) return;
        if (response?.status === 404) return this.expired();

        /** @ts-ignore */
        const result = await window.Swal.fire(
        {
            icon: "warning",
            title: "Connection lost",
            text: "The connection to your invitation was lost.",
            confirmButtonText: "Reconnect",
            showCancelButton: true,
            cancelButtonText: "Cancel invitation",
            allowOutsideClick: false,
            allowEscapeKey: false
        });
        if (result.isConfirmed) return this.wait(id, true);
        if (result.dismiss !== "cancel") return;

        // If this does not reach the server, the invitation expires by itself.
        await post(`/invites/${id}/cancel`, {}).catch(() => {});
        this.stop_waiting();
    }

    private async offer(invite: Invite): Promise<void>
    {
        if (this.refused()) return;
        const elo = invite.host_elo === null ? "" : ` (${invite.host_elo} ELO)`;
        const result = await this.ask(
        {
            title: "1v1 invitation",
            icon: "info",
            text: `${invite.host_name}${elo} invites you to a free 1v1. You will play with "${this.team_name()}". ELO does not change.`,
            confirmButtonText: "Accept",
            showCancelButton: true
        });
        if (!result.isConfirmed || !this.leave_search()) return;

        const response = await post(`/invites/${encodeURIComponent(invite.id)}/accept`, this.seat()).catch(() => null);
        if (!response?.ok) return this.failed(await response?.text() || "Could not accept the invitation. Please try again.");
        this.client.tankwager_connection.enter_match((await response.json()).game_id, false);
    }
};

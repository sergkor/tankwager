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
const EXPIRED: string = "This invitation was already accepted, or it has expired.";

const show_error = (text: string) =>
    /** @ts-ignore */
    window.Swal.fire({ icon: "error", title: "Error", text });

/** Creating, listing and accepting invitations to free 1v1 games. */
export default class InviteMenu
{
    private readonly list: HTMLDivElement = document.getElementById("invites")! as HTMLDivElement;

    public constructor(private readonly client: Client)
    {
        document.getElementById("invite-player")!.addEventListener("click", () => this.create());
        setInterval(() =>
        {
            const { container, menu_1v1 } = this.client.tankwager_elements;
            if (container.classList.contains("show") && menu_1v1.style.display === "block") this.refresh();
        }, REFRESH_INTERVAL);
    }

    /** What the server needs to know about this player. */
    private seat()
    {
        const { textbox } = this.client.tankwager_elements;
        return { name: textbox.value || session.current_user()?.name || "Guest", tanks: this.client.tankwager_elements.current_tanks() };
    }

    private team_name(): string
    {
        /** @ts-ignore */
        return window.teams_state.teams[window.teams_state.team_idx].name;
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
        /** @ts-ignore */
        const result = await window.Swal.fire(
        {
            title: "Invite a player",
            icon: "info",
            text: `You will play with "${this.team_name()}". The game is free and does not change ELO.`,
            input: "checkbox",
            inputPlaceholder: "Let anybody join from the list of open games",
            confirmButtonText: "Create invitation",
            showCancelButton: true
        });
        if (!result.isConfirmed) return;

        const response = await post("/invites", { ...this.seat(), listed: Boolean(result.value) }).catch(() => null);
        if (!response?.ok) return show_error(await response?.text() || "Could not create the invitation. Please try again.");
        await this.wait((await response.json()).id);
    }

    /** Follows an invitation link. Hosts continue to wait, and others can accept. */
    public async open(id: string): Promise<void>
    {
        const response = await fetch(`${API_URL}/invites/${encodeURIComponent(id)}`, { credentials: "include" }).catch(() => null);
        const invite: Invite | null = response?.ok ? await response.json() : null;
        if (invite?.mine) return this.wait(invite.id);

        // The arena loads behind the dialog, in case the player does not accept.
        window.location.hash = "";
        this.client.tankwager_elements.reload_servers();
        if (!invite) return show_error(EXPIRED);
        await this.offer(invite);
    }

    /** Shows the link until somebody accepts. */
    private async wait(id: string): Promise<void>
    {
        const connection = this.client.tankwager_connection;
        // Kept in the address, so reloading the page continues to wait.
        window.location.hash = `invite=${id}`;
        const link = window.location.origin + window.location.pathname + `#invite=${id}`;
        /** @ts-ignore */
        connection.reconnect(`${SERVER_URLS[connection.preferred_region]}/1v1/invite?id=${id}`);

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
        if (result.dismiss !== "cancel") return;

        if (connection.tankwager_connection) connection.tankwager_connection.onclose = null;
        await post(`/invites/${id}/cancel`, {}).catch(() => {});
        connection.tankwager_connection?.close();
        this.client.tankwager_elements.disconnect_server.click();
    }

    private async offer(invite: Invite): Promise<void>
    {
        const elo = invite.host_elo === null ? "" : ` (${invite.host_elo} ELO)`;
        /** @ts-ignore */
        const result = await window.Swal.fire(
        {
            title: "1v1 invitation",
            icon: "info",
            text: `${invite.host_name}${elo} invites you to a free 1v1. You will play with "${this.team_name()}". ELO does not change.`,
            confirmButtonText: "Accept",
            showCancelButton: true
        });
        if (!result.isConfirmed) return;

        const response = await post(`/invites/${encodeURIComponent(invite.id)}/accept`, this.seat()).catch(() => null);
        if (!response?.ok) return show_error(await response?.text() || "Could not accept the invitation. Please try again.");
        this.client.tankwager_connection.enter_match((await response.json()).game_id, false);
    }
};

import { API_URL, post } from "../auth/session";
import Client from "../client";
import { SERVER_URLS } from "../const/consts";
import { EscrowInfo, EscrowWallet, format_usdc, parse_usdc, sleep, Ticket, wallet_error } from "../pots/escrow";
import InviteMenu from "./invites";

/** A game for USDC. Amounts are in units of 0.000001 USDC. */
interface Pot
{
    id: string,
    /** `finished` games have a result which is not on the chain yet. */
    status: "new" | "open" | "playing" | "finished" | "settled" | "cancelled",
    /** This player's own seat. */
    seat: "host" | "opponent" | null,
    host_name: string,
    host_elo: number,
    host_deposit: string,
    host_risk: string,
    opponent_name: string | null,
    opponent_risk: string,
    /** Whether somebody else is depositing right now. */
    seat_taken: boolean,
    /** Whether the seat is held for this player's deposit. */
    holding: boolean,
    refundable_at: number,
    result: "host" | "opponent" | "draw" | null,
    game_id: string | null,
    signature: string | null,
    winner: string | null
}

interface PotConfig
{
    /** Whether this server has games for USDC. */
    enabled: boolean,
    /** Null while the chain cannot be reached. */
    escrow: EscrowInfo | null,
    /** The wallet linked to this player's account. */
    wallet: string | null
}

const POLL_INTERVAL: number = 2_000;
const RETRY_DELAY: number = 3_000;
/** How long the server gets to put a result on the chain before players can do it themselves. */
const PATIENCE: number = 60_000;
const TITLE: string = "Play for USDC";
/** The contract's fee on winnings. */
const FEE: number = 0.02;

/** @ts-ignore */
const swal = () => window.Swal;
const show_error = (text: string) => swal().fire({ icon: "error", title: "Error", text });

/** What the winner gets on top of their own money, rounded as the contract does. */
const prize = (risk: number | string): number => Number(risk) - Math.floor(Number(risk) * FEE);

/** Creating, joining and finishing 1v1 games for USDC. */
export default class PotMenu
{
    private readonly bar: HTMLDivElement = document.getElementById("pot-bar")! as HTMLDivElement;
    private readonly list: HTMLDivElement = document.getElementById("pots")! as HTMLDivElement;
    private readonly balance: HTMLSpanElement = document.getElementById("pot-balance")! as HTMLSpanElement;
    private readonly claim_button: HTMLButtonElement = document.getElementById("claim")! as HTMLButtonElement;

    private config: PotConfig | null = null;
    /** Whether a wallet request or a deposit is running, so that buttons cannot start a second one. */
    private is_busy: boolean = false;

    public constructor(private readonly client: Client, private readonly invites: InviteMenu)
    {
        document.getElementById("play-for-usdc")!.addEventListener("click", () => this.run(() => this.create()));
        this.claim_button.addEventListener("click", () => this.run(() => this.claim()));
    }

    // ------------------------------------------------------------- Requests

    private async load_config(): Promise<PotConfig | null>
    {
        const response = await fetch(API_URL + "/pots/config", { credentials: "include" }).catch(() => null);
        if (response?.ok) this.config = await response.json();
        return this.config;
    }

    /** Returns null if the game does not exist, and undefined if the server cannot be reached. */
    private async load(id: string): Promise<Pot | null | undefined>
    {
        const response = await fetch(`${API_URL}/pots/${encodeURIComponent(id)}`, { credentials: "include" }).catch(() => null);
        if (response?.ok) return response.json().catch(() => undefined);
        return response?.status === 404 ? null : undefined;
    }

    private async load_list(path: string): Promise<Pot[]>
    {
        const response = await fetch(API_URL + path, { credentials: "include" }).catch(() => null);
        return response?.ok ? response.json() : [];
    }

    private async ticket(path: string, body: object): Promise<Ticket>
    {
        const response = await post(path, body).catch(() => null);
        if (!response?.ok) throw new Error(await response?.text() || "The server cannot be reached. Please try again.");
        return response.json();
    }

    // ----------------------------------------------------------------- Menu

    /** Updates the bar, the list and the balance. Servers without pots are asked only once. */
    public async refresh(): Promise<void>
    {
        if (this.config && !this.config.enabled) return;
        const config = await this.load_config();
        if (!config?.enabled) return;
        this.bar.style.display = "";

        const [open, mine] = await Promise.all([this.load_list("/pots"), config.wallet ? this.load_list("/pots/mine") : []]);
        const labels: { [status: string]: string } = { new: "Open", open: "Open", playing: "Return", finished: "Result" };
        this.list.replaceChildren(
            ...mine.filter(pot => labels[pot.status] && (pot.seat || pot.holding)).map(pot =>
                this.entry("Your game", pot, labels[pot.status], () => this.enter(pot.id))),
            ...open.filter(pot => !pot.seat && !pot.holding).map(pot =>
                this.entry(pot.host_name, pot, "Join", () => this.offer(pot))));
        await this.refresh_balance(config);
    }

    /** Names come from other players, so they are only ever inserted as text. */
    private entry(name: string, pot: Pot, label: string, action: () => Promise<void>): HTMLElement
    {
        const entry = document.createElement("div");
        entry.className = "invite-entry pot-entry";
        const texts = [name, `${pot.host_elo} ELO`, Number(pot.host_deposit) ? `${format_usdc(pot.host_deposit)} USDC` : "No deposit yet"];
        const button = document.createElement("button");
        button.textContent = label;
        button.addEventListener("click", () => this.run(action));
        entry.append(...texts.map(text =>
        {
            const span = document.createElement("span");
            span.textContent = text;
            return span;
        }), button);
        return entry;
    }

    /** Shows the balance if the wallet can be read without asking. Otherwise a click asks for it. */
    private async refresh_balance({ escrow, wallet }: PotConfig): Promise<void>
    {
        const show = (text: string, button: string | null) =>
        {
            this.balance.textContent = text;
            this.claim_button.textContent = button ?? "";
            this.claim_button.style.display = button ? "" : "none";
        };
        if (!wallet) return show("Needs a linked wallet", null);
        if (!escrow) return show("Unavailable right now", null);
        try
        {
            const balance = await (await EscrowWallet.find(escrow, wallet))?.balance();
            if (balance === undefined) return show("", "Show balance");
            show(`Balance: ${format_usdc(balance)} USDC`, balance > 0 ? "Claim" : null);
        }
        catch
        {
            show("", "Show balance");
        }
    }

    // -------------------------------------------------------------- Dialogs

    /** Runs one action at a time and shows its errors. */
    private async run(action: () => Promise<void>): Promise<void>
    {
        if (this.is_busy) return;
        this.is_busy = true;
        try
        {
            await action();
        }
        catch (error: any)
        {
            // Until it is closed, so that no other dialog replaces it.
            await this.invites.failed(wallet_error(error));
        }
        this.is_busy = false;
    }

    /** Shows that something is going on. The returned object says whether the player closed it. */
    private progress(text: string, cancel?: string): { cancelled: boolean }
    {
        const state = { cancelled: false };
        swal().fire(
        {
            title: TITLE,
            text,
            showConfirmButton: false,
            showCancelButton: cancel !== undefined,
            cancelButtonText: cancel,
            allowOutsideClick: false,
            allowEscapeKey: false,
            didOpen: () => { if (cancel === undefined) swal().showLoading(); }
        }).then((result: any) => { state.cancelled = result.dismiss === "cancel"; });
        return state;
    }

    /** The contract's settings and the player's wallet, or null after telling the player what is missing. */
    private async prepare(): Promise<{ escrow: EscrowInfo, wallet: string } | null>
    {
        const config = await this.load_config();
        if (!config?.enabled) throw new Error("Games for USDC are not available here.");
        if (!config.wallet)
        {
            const result = await swal().fire(
            {
                icon: "info",
                title: "Wallet needed",
                text: "Connect a wallet to play for USDC. Everything else works without one.",
                confirmButtonText: "Connect wallet",
                showCancelButton: true
            });
            if (result.isConfirmed) this.client.tankwager_elements.wallet_button.click();
            return null;
        }
        if (!config.escrow) throw new Error("Games for USDC are unavailable right now. You can still play free games.");
        if (config.escrow.paused) throw new Error("Games for USDC are paused right now.");
        return { escrow: config.escrow, wallet: config.wallet };
    }

    /** Asks for an amount. `can_list` adds the choice to show the game publicly. */
    private async ask_amount(escrow: EscrowInfo, text: string, button: string, can_list: boolean): Promise<{ amount: number, listed: boolean } | null>
    {
        const [min, max] = [Number(escrow.min_deposit), Number(escrow.max_deposit)];
        const body = document.createElement("div");
        const description = document.createElement("p");
        description.textContent = text;
        const input = document.createElement("input");
        input.id = "pot-amount";
        input.className = "swal2-input";
        input.inputMode = "decimal";
        input.placeholder = `${format_usdc(min)} to ${format_usdc(max)} USDC`;
        input.setAttribute("aria-label", "Amount in USDC");
        body.append(description, input);
        const listed = document.createElement("input");
        listed.id = "pot-listed";
        listed.type = "checkbox";
        if (can_list)
        {
            const label = document.createElement("label");
            label.append(listed, " Let anybody join from the list of open games");
            label.className = "pot-listed";
            body.append(label);
        }

        const result = await this.invites.ask(
        {
            title: TITLE,
            html: body,
            confirmButtonText: button,
            showCancelButton: true,
            focusConfirm: false,
            didOpen: () => input.focus(),
            preConfirm: () =>
            {
                const amount = parse_usdc(input.value);
                if (amount !== null && amount >= min && amount <= max) return { amount };
                swal().showValidationMessage(`Enter an amount from ${format_usdc(min)} to ${format_usdc(max)} USDC.`);
                return false;
            }
        });
        // Read here, because the production build can turn a boolean inside an object into 0 or 1.
        return result.isConfirmed ? { amount: result.value.amount, listed: Boolean(listed.checked) } : null;
    }

    private tanks()
    {
        return this.client.tankwager_elements.current_tanks();
    }

    // --------------------------------------------------------------- Hosting

    private async create(): Promise<void>
    {
        if (this.invites.refused()) return;
        const ready = await this.prepare();
        if (!ready) return;
        const choice = await this.ask_amount(ready.escrow,
            `You will play with "${this.invites.team_name()}". You risk at most your deposit, and less if your opponent deposits less. The winner pays a 2% fee on the winnings. The game changes ELO.`,
            "Deposit", true);
        if (!choice || !this.invites.leave_search()) return;

        this.progress("Continue in your wallet.");
        const wallet = await EscrowWallet.connect(ready.escrow, ready.wallet);
        if (!wallet) return this.leave();
        const ticket = await this.ticket("/pots", { tanks: this.tanks(), listed: choice.listed });
        this.progress("Confirm the deposit in your wallet. You may have to approve the amount first.");
        // From here on, the page finds its way back to the game after a reload.
        await wallet.deposit("host", ticket, choice.amount, () => { window.location.hash = `pot=${ticket.id}`; });
        this.wait(ticket.id);
    }

    /** Waits for an opponent as the host. */
    private wait(id: string): void
    {
        const connection = this.client.tankwager_connection;
        window.location.hash = `pot=${id}`;
        connection.reconnect(`${SERVER_URLS[connection.preferred_region]}/1v1/pot?id=${id}`);
        connection.listen("open", () => this.show_waiting(id));
    }

    /** Shows the link until somebody has paid. */
    private async show_waiting(id: string): Promise<void>
    {
        const socket = this.client.tankwager_connection.tankwager_connection;
        const is_waiting = () => this.client.tankwager_connection.tankwager_connection === socket && socket?.readyState === WebSocket.OPEN;

        let state: { cancelled: boolean } | null = null;
        for (let pot = await this.load(id); pot === undefined || pot?.status === "new"; pot = await this.load(id))
        {
            state = state ?? this.progress("Waiting for your deposit to be confirmed...", "Leave");
            await sleep(POLL_INTERVAL);
            if (!is_waiting()) return;
            if (state.cancelled) return this.leave();
        }
        if (!is_waiting()) return;

        const link = window.location.origin + window.location.pathname + `#pot=${id}`;
        const result = await swal().fire(
        {
            title: "Waiting for an opponent",
            text: "Your deposit is confirmed. Share this link, and keep this page open.",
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
            cancelButtonText: "Cancel and get the deposit back",
            allowOutsideClick: false,
            allowEscapeKey: false
        });
        // Also closes when the game starts or the connection ends.
        if (result.dismiss !== "cancel") return;
        await this.run(() => this.cancel(id));
        if (is_waiting()) await this.show_waiting(id);
    }

    private async cancel(id: string): Promise<void>
    {
        const ready = await this.prepare_wallet();
        if (!ready) return;
        this.progress("Confirm the cancellation in your wallet.");
        await ready.cancel(id);
        await post(`/pots/${id}/check`, {}).catch(() => {});
        this.leave();
        swal().fire({ icon: "success", title: "Cancelled", text: "Your deposit is back in your wallet." });
    }

    /** The connected wallet, even while new games are paused. */
    private async prepare_wallet(): Promise<EscrowWallet | null>
    {
        const config = await this.load_config();
        if (!config?.wallet || !config.escrow) throw new Error("The network cannot be reached right now. Please try again later.");
        this.progress("Continue in your wallet.");
        const wallet = await EscrowWallet.connect(config.escrow, config.wallet);
        if (!wallet) swal().close();
        return wallet;
    }

    /** Closes the dialog and goes back to the arena. */
    private leave(): void
    {
        swal().close();
        const connection = this.client.tankwager_connection;
        if (connection.tankwager_connection?.url.includes("/1v1/pot")) connection.detach();
        window.location.hash = "";
        this.client.tankwager_elements.disconnect_server.click();
    }

    /** Waits again after a lost connection, for as long as the game is open. */
    public connection_lost(id: string): void
    {
        const connection = this.client.tankwager_connection;
        const socket = connection.tankwager_connection;
        this.client.tankwager_elements.disconnected_message.innerText = "Connection lost. Reconnecting...";
        setTimeout(async () =>
        {
            // A wallet request, such as a cancellation, has to end first.
            const pot = this.is_busy ? undefined : await this.load(id);
            if (connection.tankwager_connection !== socket || window.location.hash !== `#pot=${id}`) return;
            if (pot === undefined) return this.connection_lost(id);
            await this.open(id);
        }, RETRY_DELAY);
    }

    // --------------------------------------------------------------- Joining

    /** Follows a link to a game, or returns to one of the player's own. */
    public open(id: string): Promise<void>
    {
        return this.run(() => this.enter(id));
    }

    private async enter(id: string): Promise<void>
    {
        const pot = await this.load(id);
        if (pot === undefined)
        {
            window.location.hash = `pot=${id}`;
            this.connection_lost(id);
            return;
        }
        if (pot?.seat === "host" && (pot.status === "new" || pot.status === "open")) return this.wait(id);
        if (pot?.seat && pot.status === "playing" && pot.game_id) return this.play(id, pot.game_id);
        if (pot?.holding) return this.wait_for_game(id);

        window.location.hash = "";
        this.client.tankwager_elements.reload_servers();
        if (pot?.seat && pot.status !== "cancelled") return this.show_result(id);
        if (pot?.status === "open") return this.offer(pot);
        show_error("This game is no longer open.");
    }

    private play(id: string, game_id: string): void
    {
        swal().close();
        this.client.tankwager_connection.enter_match(game_id, true, id);
    }

    private async offer(pot: Pot): Promise<void>
    {
        if (this.invites.refused()) return;
        if (pot.seat_taken) throw new Error("Another player is joining this game. Please try again in a few minutes.");
        const ready = await this.prepare();
        if (!ready) return;
        const choice = await this.ask_amount(ready.escrow,
            `${pot.host_name} (${pot.host_elo} ELO) has deposited ${format_usdc(pot.host_deposit)} USDC. You will play with "${this.invites.team_name()}". Before you pay, you will see what you risk and what you can win.`,
            "Continue", false);
        if (!choice || !this.invites.leave_search()) return;

        this.progress("Continue in your wallet.");
        const wallet = await EscrowWallet.connect(ready.escrow, ready.wallet);
        if (!wallet) return this.leave();
        const ticket = await this.ticket(`/pots/${pot.id}/join`, { tanks: this.tanks() });

        let is_sent = false;
        try
        {
            const [host_risk, risk] = await wallet.quote(Number(pot.host_deposit), pot.host_elo, choice.amount, ticket.elo);
            const rest = choice.amount - risk;
            const answer = await this.invites.ask(
            {
                title: TITLE,
                icon: "info",
                text: `You risk ${format_usdc(risk)} USDC. If you win, you gain ${format_usdc(prize(host_risk))} USDC. If you lose, you lose ${format_usdc(risk)} USDC.`
                    + (rest > 0 ? ` You can claim the other ${format_usdc(rest)} USDC of your deposit at once.` : ""),
                confirmButtonText: `Deposit ${format_usdc(choice.amount)} USDC`,
                showCancelButton: true
            });
            if (answer.isConfirmed)
            {
                this.progress("Confirm the deposit in your wallet. You may have to approve the amount first.");
                await wallet.deposit("opponent", ticket, choice.amount, () =>
                {
                    is_sent = true;
                    window.location.hash = `pot=${pot.id}`;
                });
            }
        }
        finally
        {
            // Somebody else can join at once.
            if (!is_sent) await post(`/pots/${pot.id}/release`, {}).catch(() => {});
        }
        if (is_sent) return this.wait_for_game(pot.id);
        this.leave();
    }

    /** Waits until the server has seen the opponent's deposit. */
    private async wait_for_game(id: string): Promise<void>
    {
        window.location.hash = `pot=${id}`;
        const state = this.progress("Waiting for your deposit to be confirmed...", "Leave");
        for (;;)
        {
            const pot = await this.load(id);
            if (state.cancelled) return this.leave();
            if (pot?.game_id) return this.play(id, pot.game_id);
            if (pot?.seat && pot.status !== "playing") return this.show_result(id);
            if (pot && !pot.seat && !pot.holding)
            {
                this.leave();
                show_error("Your deposit has not arrived, so the seat is free again.");
                return;
            }
            await sleep(POLL_INTERVAL);
        }
    }

    // --------------------------------------------------------------- Results

    /** Called when the game for USDC has closed. */
    public game_over(id: string): void
    {
        this.run(() => this.show_result(id));
    }

    /** Waits for the result to be on the chain, and says what it means. */
    private async show_result(id: string): Promise<void>
    {
        const state = this.progress("Recording the result...", "Close");
        const end = Date.now() + PATIENCE;
        let pot = await this.load(id);
        while (!pot || pot.status === "playing" || pot.status === "finished")
        {
            if (state.cancelled || pot === null) return;
            if (pot && pot.refundable_at < Date.now() / 1_000) return this.offer_refund(id);
            if (pot?.signature && Date.now() > end) return this.offer_settling(pot);
            await sleep(POLL_INTERVAL);
            pot = await this.load(id);
        }
        if (state.cancelled) return;

        const [own, other] = pot.seat === "host" ? [pot.host_risk, pot.opponent_risk] : [pot.opponent_risk, pot.host_risk];
        const has_won = pot.result === pot.seat;
        const text = pot.status === "cancelled" || pot.result === "draw" || !pot.result ? `Nobody won. You get back the ${format_usdc(own)} USDC that you risked.`
            : has_won ? `You won ${format_usdc(prize(other))} USDC. You can claim it together with your own ${format_usdc(own)} USDC.`
            : `You lost ${format_usdc(own)} USDC.`;
        const result = await swal().fire(
        {
            icon: has_won ? "success" : "info",
            title: has_won ? "You won!" : pot.result === "draw" ? "Draw" : "Game over",
            text,
            confirmButtonText: has_won || pot.result === "draw" ? "Claim" : "OK",
            showCancelButton: has_won || pot.result === "draw",
            cancelButtonText: "Later"
        });
        if (result.isConfirmed && (has_won || pot.result === "draw")) await this.claim();
    }

    /** The server could not submit the result, so the player can. */
    private async offer_settling(pot: Pot): Promise<void>
    {
        const result = await swal().fire(
        {
            icon: "info",
            title: TITLE,
            text: "The result is signed, but the server could not send it yet. It keeps trying, or you can send it yourself for a small network fee.",
            confirmButtonText: "Send it myself",
            showCancelButton: true,
            cancelButtonText: "Wait"
        });
        if (!result.isConfirmed) return;
        const wallet = await this.prepare_wallet();
        if (!wallet) return;
        await wallet.settle(pot.id, pot.winner, pot.signature!);
        await this.claim();
    }

    private async offer_refund(id: string): Promise<void>
    {
        const result = await swal().fire(
        {
            icon: "info",
            title: TITLE,
            text: "This game has no result on the network. Both players can get back what they risked.",
            confirmButtonText: "Take the refund",
            showCancelButton: true
        });
        if (!result.isConfirmed) return;
        const wallet = await this.prepare_wallet();
        if (!wallet) return;
        await wallet.refund(id);
        await this.claim();
    }

    /** Sends the player their whole balance. */
    private async claim(): Promise<void>
    {
        const wallet = await this.prepare_wallet();
        if (!wallet) return;
        const balance = await wallet.balance();
        if (balance === 0)
        {
            swal().fire({ icon: "info", title: "Nothing to claim", text: "Your balance is 0 USDC." });
        }
        else
        {
            this.progress(`Confirm in your wallet to claim ${format_usdc(balance)} USDC.`);
            await wallet.claim();
            swal().fire({ icon: "success", title: "Claimed", text: `${format_usdc(balance)} USDC is in your wallet.` });
        }
        this.refresh();
    }
}

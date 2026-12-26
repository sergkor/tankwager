import session from "../auth/session";
import Client from "../client";
import { IS_PROD, PROTIPS, SERVER_URLS } from "../const/consts";
import { OutgoingPacketHeader, RenderPhase } from "../const/enums";
import TankEntity from "../entity/tank_entity";
import { lerp } from "../utils/functions";
import PacketHandler from "./packets";
import SwiftStream from "./stream";

const MAX_RETRIES: number = 5;

/** A class which represents the WebSocket connection between the client and the server. */
export default class WebSocketManager
{
    /** The WebSocket connection. */
    public tankwager_connection: WebSocket | null = null;

    /** The packet handler. */
    public packet_handler: PacketHandler = new PacketHandler(this);
    /** The client using this WebSocketManager. */
    public client: Client;

    /** Whether or not the connection has been established. */
    public connected: boolean = false;
    /** The number of retries which have been made for the connection. */
    private retries: number = 0;
    /** Whether or not the connection has failed. */
    public failed: boolean = false;

    /** The last timestamp when a ping was sent. */
    public last_ping: number = 0;

    /** The latency of the client. */
    public latency: number = 0;
    /** The target latency. */
    public target_latency: number = 0;

    /** The mspt of the server. */
    public mspt: number = 0;
    /** The target mspt of the client. */
    public target_mspt: number = 0;

    public in_1v1 = false;
    /** Whether the current 1v1 has been decided. */
    public match_over = false;
    public should_reconnect = false;

    /** The cipher the client and server agree on. */
    public cipher: number = 0;

    /** The servers available for connection. */
    public servers: ({
        id: string,
        gamemode: string,
        region: string,
        player_count: number,
        private: boolean,
        host: string
    })[] = [];
    /** Whether or not all the servers loaded. */
    public servers_loaded: boolean = false;
    /** The latency of each fetch request. */
    public fetch_latency: Array<{ region: string, latency: number }> = [];
    /** The preferred region for requests. */
    public preferred_region: string = "nyc";

    public elo_changes = [[0, 0], [0, 0]];

    public get current_server()
    {
        return this.servers.find(server => server.id === window.location.hash.slice(1).split("?")[0]);
    }

    public get is_ranked()
    {
        return this.client.tankwager_elements.get_query_variable(window.location.hash.split("?")[1], "ranked") == "true";
    }

    /** Whether the current 1v1 changes ELO. */
    public get is_rated()
    {
        return this.client.tankwager_elements.get_query_variable(window.location.hash.split("?")[1], "rated") != "false";
    }

    /** The ID of the game for USDC that is being played, or null for other games. */
    public get pot_id(): string | null
    {
        return this.client.tankwager_elements.get_query_variable(window.location.hash.split("?")[1], "pot") || null;
    }

    /** Whether matchmaking is looking for an opponent. */
    public get is_searching()
    {
        return this.tankwager_connection?.url.includes("/1v1?") ?? false;
    }

    /** Whether a 1v1 was found or is running. Finished and left matches do not count. */
    public get in_match()
    {
        const socket = this.tankwager_connection;
        return this.is_ranked && !this.match_over && socket !== null &&
            socket.url.includes("/scoring") && socket.readyState <= WebSocket.OPEN;
    }

    public get is_host()
    {
        const uid = session.player_id();
        return uid !== null && this.current_server?.host == uid;
    }

    public calculate_latency(): number
    {
        this.latency = lerp(this.latency, 0.1, this.target_latency);
        return this.latency;
    }

    public lerp_mspt(): number
    {
        this.mspt = lerp(this.mspt, 0.1, this.target_mspt);
        return this.mspt;
    }

    public constructor(client: Client)
    {
        this.client = client;
        this.find_servers();
    };

    public async find_servers()
    {
        this.servers = [];

        let used_urls: Array<string> = [];
        for (const [region, url] of Object.entries(SERVER_URLS))
        {
            if (used_urls.includes(url)) continue;
            used_urls.push(url);

            let start = performance.now();
            const response = await fetch(url.replace("wss", "https").replace("ws", "http") + "/servers");
            this.fetch_latency.push({ region: region, latency: performance.now() - start });

            const servers = await response.json();
                
            this.servers.push(...(servers.map((server: any) =>
            {
                server.region = region.toUpperCase();
                server.gamemode = (/([a-z])/g).test(server.gamemode) ? server.gamemode.replace(/([A-Z])/g, ' $1').trim() : server.gamemode;
                return server;
            })));
        }

        this.preferred_region = this.fetch_latency.sort((a, b) => a.latency - b.latency)[0].region;
        this.servers_loaded = true;

        /**
         * servers should be sorted with priorities:
         * - preferred region
         * - player count
         */
        this.servers.sort((a, b) =>
        {
            if (a.region === this.preferred_region && b.region !== this.preferred_region) return -1;
            if (a.region !== this.preferred_region && b.region === this.preferred_region) return 1;

            if (a.player_count > b.player_count) return -1;
            if (a.player_count < b.player_count) return 1;

            return 0;
        });
    }

    /** The event listener for when the connection is opened. */
    private on_open(): void
    {
        if (this.should_reconnect) {
            this.client.tankwager_elements.ranked.click();
            this.client.tankwager_elements.stats.click();
        }
        this.should_reconnect = false;

        this.client.tankwager_elements.connect_elements.style.display = "block";
        this.client.tankwager_elements.disconnect_elements.style.display = "none";
        
        if (this.tankwager_connection?.url.includes("/1v1"))
        {

        }
        else
        {
            this.packet_handler.initial_packet = this.connected = true;
        }

        if (this.client.tankwager_elements.get_query_variable(window.location.hash.split("?")[1], "ranked") == "true")
        {
            this.client.tankwager_elements.clan_button.classList.add("disabled");
        }

        // this.packet_handler.parse_pong();
    };

    /** The event listener for when the connection has an error. */
    private on_error(error: Event): void
    {
        // this.notify_disconnected("Error occured. Attempting to reconnect to server...");

        // if (++this.retries <= MAX_RETRIES)
        // {
        //     this.tankwager_connection = new WebSocket(this.tankwager_connection!.url);
        //     this.tankwager_connection.binaryType = "arraybuffer";
        //     this.tankwager_connection.onopen = this.on_open.bind(this);
        //     this.tankwager_connection.onerror = this.on_error.bind(this);
        //     this.tankwager_connection.onmessage = this.on_message.bind(this);
        //     this.tankwager_connection.onclose = this.on_close.bind(this);
        // } 
        // else
        // {
        //     this.failed = true;
        //     this.notify_failed();
        // };
    };

    /** The event listener for when a message is received. */
    private on_message(message: MessageEvent): void
    {
        this.packet_handler.parse(message.data);
    };

    /** The event listener for when the connection is closed. */
    public on_close(event: CloseEvent, unexpected = true): void
    {
        const is_invite = this.tankwager_connection?.url.includes("/1v1/invite");
        const waiting_pot = this.tankwager_connection?.url.match(/\/1v1\/pot\?id=(\w+)$/)?.[1];
        // Closes the host's waiting dialog, whatever the reason.
        /** @ts-ignore */
        if (is_invite || waiting_pot) window.Swal.close();

        if (event.code === 4069) this.enter_match(event.reason, !is_invite, waiting_pot);
        else if (unexpected)
        {
            if (this.should_reconnect) {
                if (this.pot_id) this.client.tankwager_elements.pots.game_over(this.pot_id);
                // A finished 1v1 is gone, so its address is not tried again.
                if (this.is_ranked) window.location.hash = "";
                this.client.tankwager_elements.reload_servers();
            }

            console.log("Connection closed.", this.tankwager_connection?.url);
            console.log(event);
            this.notify_disconnected(event.reason || "Connection closed.");
            // 4000 means the invitation is gone. Anything else may only be a dropped connection.
            if (is_invite && event.code !== 4000) this.client.tankwager_elements.invites.connection_lost();
            if (waiting_pot && event.code !== 4000) this.client.tankwager_elements.pots.connection_lost(waiting_pot);
        }

        // this.tankwager_connection?.close();

        // this.failed = true;
        // this.notify_failed();
    };

    /** Joins the game server of a 1v1. `pot` is the ID of a game for USDC. */
    public enter_match(id: string, rated: boolean, pot?: string): void
    {
        const elements = this.client.tankwager_elements;
        elements.invites.match_found();
        // A match that has just ended must not send this one back to the menu.
        this.should_reconnect = false;
        elements.team.innerText = "Match found!";
        elements.menu_scoring.style.display = "none";
        elements.menu_1v1.style.display = "block";
        elements.scoring.classList.remove("selected");
        elements.play_button.classList.remove("disabled");
        elements.play_button.innerText = "Play";
        elements.ranked.classList.add("selected");
        if (!elements.textbox.value) elements.textbox.value = session.current_user()?.name || "Guest";

        window.location.hash = `${id}?region=${this.preferred_region}&ranked=true&rated=${rated ? "true" : "false"}${pot ? `&pot=${pot}` : ""}`; // The production build can turn a boolean into 0 or 1.
        this.reconnect(`${SERVER_URLS[this.preferred_region]}/scoring?id=${id}`);
    }

    /** Closes the current connection. Nothing it still reports reaches the client. */
    public detach(): void
    {
        const socket = this.tankwager_connection;
        if (!socket) return;
        socket.onopen = socket.onerror = socket.onmessage = socket.onclose = null;
        socket.close();
        this.tankwager_connection = null;
    }

    /** Adds a listener which only runs while its socket is still the current one. */
    public listen(type: "open" | "error", listener: () => void): void
    {
        const socket = this.tankwager_connection!;
        socket.addEventListener(type, () =>
        {
            if (this.tankwager_connection === socket) listener();
        });
    }

    /** Leaves a 1v1 which is over, so that nothing of it can interrupt what comes next. */
    public leave_finished_match(): void
    {
        if (!this.match_over && !this.should_reconnect) return;
        this.match_over = this.should_reconnect = false;
        this.detach();
        window.location.hash = "";
    }

    /** Notifies the client that the connection has been broken. */
    private notify_disconnected(reason: string): void
    {
        this.connected = false;
        this.client.tankwager_canvas.phase = RenderPhase.Home;
        this.client.entity = new TankEntity(this.client);

        this.client.tankwager_elements.container.classList.add("show");

        this.client.tankwager_canvas.minimap_canvas.style.display = "none";
        this.client.tankwager_elements.game_buttons.style.display = "none";
        this.client.tankwager_elements.clan_modal.style.opacity = "0";
        this.client.tankwager_elements.clan_modal.style.zIndex = "-2";

        this.client.tankwager_elements.disconnected_message.innerText = reason;
        this.client.tankwager_elements.disconnect_elements.style.display = "flex";
        this.client.tankwager_elements.connect_elements.style.display = "none";
    };
    
    /** Notifies the client that the connection has failed. */
    private notify_failed(): void
    {
        this.client.tankwager_elements.container.classList.add("show");

        this.client.tankwager_canvas.minimap_canvas.style.display = "none";
        this.client.tankwager_elements.disconnected_message.innerText = "Failed to connect to the server.";
        this.client.tankwager_elements.disconnect_elements.style.display = "flex";
        this.client.tankwager_elements.connect_elements.style.display = "none";
    };

    public reconnect(url: string): void
    {
        this.match_over = false;
        // Nor may it close a search or a waiting invitation.
        if (url.includes("/1v1")) this.should_reconnect = false;
        this.detach();
        
        if (this.client.tankwager_elements) this.notify_disconnected("Connecting to server...");
        
        this.tankwager_connection = new WebSocket(url);
        // this.tankwager_connection = new WebSocket(url, undefined);
        this.tankwager_connection.binaryType = "arraybuffer";
        this.tankwager_connection.onopen = this.on_open.bind(this);
        this.tankwager_connection.onerror = this.on_error.bind(this);
        this.tankwager_connection.onmessage = this.on_message.bind(this);
        this.tankwager_connection.onclose = this.on_close.bind(this);
    }
};
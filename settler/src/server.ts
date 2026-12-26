import { createHash, timingSafeEqual } from "node:crypto";
import { createServer, type IncomingMessage, type Server } from "node:http";
import { isAddress, isHex, type Address, type Hex } from "viem";
import { HOST_SEAT, OPPONENT_SEAT } from "../../contracts/ts/signatures.js";
import { Conflict, type Escrow } from "./escrow.js";

const MAX_BODY = 2_048;

/** An answer that is not a success. */
class Refusal extends Error
{
    public constructor(public readonly status: number, message: string) { super(message); }
}

const digest = (text: string) => createHash("sha256").update(text).digest();

async function read_json(request: IncomingMessage): Promise<Record<string, unknown>>
{
    const chunks: Buffer[] = [];
    let size = 0;
    for await (const chunk of request)
    {
        size += chunk.length;
        if (size > MAX_BODY) throw new Refusal(413, "The request is too large.");
        chunks.push(chunk);
    }
    try
    {
        const body = JSON.parse(Buffer.concat(chunks).toString());
        if (body && typeof body === "object") return body;
    }
    catch {}
    throw new Refusal(400, "The body is not a JSON object.");
}

function match_id(value: unknown): Hex
{
    if (isHex(value) && value.length === 66) return value;
    throw new Refusal(400, "The match ID must be 0x and 64 hex digits.");
}

function address(value: unknown, name: string): Address
{
    // The game server stores addresses in lowercase, so the checksum is not required.
    if (typeof value === "string" && isAddress(value, { strict: false })) return value;
    throw new Refusal(400, `${name} is not an address.`);
}

async function answer(escrow: Escrow, request: IncomingMessage): Promise<object>
{
    const route = `${request.method} ${request.url}`;
    if (route === "GET /status") return escrow.status();
    if (route.startsWith("GET /match/")) return escrow.confirmed_match(match_id(route.slice("GET /match/".length)));

    if (route === "POST /ticket")
    {
        const { id, player, seat, elo } = await read_json(request);
        if (seat !== HOST_SEAT && seat !== OPPONENT_SEAT) throw new Refusal(400, "The seat must be 1 or 2.");
        if (typeof elo !== "number" || !Number.isInteger(elo) || elo < 0 || elo > 65_535)
            throw new Refusal(400, "The ELO must be a whole number from 0 to 65535.");
        return escrow.ticket({ id: match_id(id), player: address(player, "The player"), seat, elo });
    }
    if (route === "POST /result")
    {
        const { id, winner } = await read_json(request);
        // Only null means a draw. A missing winner is more likely a mistake.
        return escrow.settle(match_id(id), winner === null ? null : address(winner, "The winner"));
    }
    throw new Refusal(404, "Not found.");
}

/** The service's HTTP API. Every request needs the shared secret. */
export function create_api(escrow: Escrow, secret: string): Server
{
    const expected = digest(`Bearer ${secret}`);
    return createServer(async (request, response) =>
    {
        const reply = (status: number, body: object) =>
            response.writeHead(status, { "Content-Type": "application/json" }).end(JSON.stringify(body));
        try
        {
            if (!timingSafeEqual(digest(request.headers.authorization ?? ""), expected)) throw new Refusal(401, "Wrong secret.");
            reply(200, await answer(escrow, request));
        }
        catch (error)
        {
            if (error instanceof Refusal) return reply(error.status, { error: error.message });
            if (error instanceof Conflict) return reply(409, { error: error.message });
            console.error(`${request.method} ${request.url}: ${(error as { shortMessage?: string }).shortMessage ?? (error as Error).message}`);
            reply(503, { error: "The chain is unavailable. Try again later." });
        }
    });
}

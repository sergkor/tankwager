// Shared by the browser tests. Importing it starts a browser before the tests and closes it after them.
import assert from "node:assert/strict";
import { after, before, it } from "node:test";
import { createPrivateKey, createPublicKey, generateKeyPairSync, randomBytes, sign as sign_bytes } from "node:crypto";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { createServer, request as http_request } from "node:http";
import { Wallet } from "ethers";
import { chromium } from "playwright";

export const CLIENT = process.env.CLIENT_URL ?? "http://localhost:3000";
export const SERVER = "http://127.0.0.1:8081";
export const random_name = () => "t" + randomBytes(5).toString("hex");

const KEY_FILE = new URL("test-key.pem", import.meta.url);
const KEYS_PORT = 3999;
export const IPHONE = "Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.0 Mobile/15E148 Safari/604.1";

// Stands in for Google's signing key. Kept between runs, because the server caches it.
if (!existsSync(KEY_FILE))
    writeFileSync(KEY_FILE, generateKeyPairSync("rsa", { modulusLength: 2048 }).privateKey.export({ type: "pkcs8", format: "pem" }));
const google_key = createPrivateKey(readFileSync(KEY_FILE));
const google_keys = JSON.stringify({ keys: [{ ...createPublicKey(google_key).export({ format: "jwk" }), kid: "e2e", alg: "RS256", use: "sig" }] });

function google_token(sub, client_id, nonce)
{
    const encode = value => Buffer.from(JSON.stringify(value)).toString("base64url");
    const claims = { iss: "https://accounts.google.com", aud: client_id, sub, nonce, exp: Math.floor(Date.now() / 1000) + 600 };
    const content = encode({ alg: "RS256", kid: "e2e", typ: "JWT" }) + "." + encode(claims);
    return content + "." + sign_bytes("sha256", Buffer.from(content), google_key).toString("base64url");
}

/** Replaces Google's script with a button that signs in as `window.google_sub`. */
const GOOGLE_SCRIPT = `
    let options;
    window.google = { accounts: { id: {
        initialize: value => { options = value; },
        renderButton: parent =>
        {
            const button = document.createElement("button");
            button.id = "fake-google";
            button.textContent = "Continue";
            button.onclick = async () => options.callback({ credential: await window.test_google(options.client_id, options.nonce) });
            parent.append(button);
        }
    } } };`;

// The game's libraries come from these sites. Each file is fetched once and served from memory.
const LIBRARY_HOSTS = ["cdnjs.cloudflare.com", "cdn.jsdelivr.net", "code.jquery.com"];
const FONT_HOSTS = ["fonts.googleapis.com", "fonts.cdnfonts.com"];
const libraries = new Map();
/** Outside scripts and stylesheets that a page asked for and were not fetched. */
const missing_libraries = new Set();

async function download(url)
{
    try
    {
        const response = await fetch(url, { signal: AbortSignal.timeout(15_000) });
        assert.ok(response.ok, `it answered ${response.status}`);
        return { contentType: response.headers.get("content-type"), body: Buffer.from(await response.arrayBuffer()) };
    }
    catch (cause)
    {
        throw new Error(`Could not fetch ${url}: ${cause.cause?.message ?? cause.message}`, { cause });
    }
}

async function fetch_libraries()
{
    const html = (await download(CLIENT)).body.toString();
    const urls = [...html.matchAll(/(?:src|href)="(https:[^"]+)"/g)].map(match => match[1])
        .filter(url => LIBRARY_HOSTS.includes(new URL(url).hostname));
    assert.ok(urls.length, `Found no library to fetch in ${CLIENT}`);
    await Promise.all(urls.map(async url => libraries.set(url, await download(url))));
}

/**
 * A browser context that never waits for an outside site, because a slow one would hold up `goto`.
 * Libraries are the real files. Fonts, the video and other decoration are empty.
 */
export async function new_context(options)
{
    const context = await browser.newContext(options);
    const local = ["127.0.0.1", new URL(CLIENT).hostname];
    const types = { document: "text/html", stylesheet: "text/css" };
    await context.route(url => !local.includes(url.hostname), route =>
    {
        const url = route.request().url();
        const type = route.request().resourceType();
        const library = libraries.get(url);
        if (library) return route.fulfill(library);
        if (type === "script" || (type === "stylesheet" && !FONT_HOSTS.includes(new URL(url).hostname)))
        {
            missing_libraries.add(url);
            return route.abort();
        }
        return route.fulfill({ contentType: types[type] ?? "text/plain", body: "" });
    });
    return context;
}

export let browser;
let keys_server;
// The production client disconnects browsers that announce they are automated.
before(async () =>
{
    keys_server = createServer((_, response) => response.setHeader("Cache-Control", "max-age=3600").end(google_keys)).listen(KEYS_PORT, "127.0.0.1");
    keys_server.on("error", () => {}); // Another test run is already serving the same keys.
    await fetch_libraries();
    browser = await chromium.launch({ args: ["--disable-blink-features=AutomationControlled"] });
});
after(async () =>
{
    // Setup may have stopped early, and anything left open would keep the run from ending.
    await browser?.close();
    keys_server?.close();
    assert.deepEqual([...missing_libraries], [], "Pages asked for outside files that were not fetched");
});

/** Opens the game as a new visitor. `sign` replaces the wallet's signing, and `wallet: null` means no wallet. */
export async function open({ wallet = Wallet.createRandom(), sign = message => wallet.signMessage(message), google_sub = randomBytes(8).toString("hex") } = {})
{
    const context = await new_context();
    const page = await context.newPage();
    page.setDefaultTimeout(15_000);
    const log = { urls: [], bodies: [], errors: [] };
    page.on("request", request => log.urls.push(request.url()));
    page.on("websocket", socket => log.urls.push(socket.url()));
    page.on("pageerror", error => log.errors.push(error.message));
    page.on("response", async response =>
    {
        if (new URL(response.url()).port === "8081") log.bodies.push(await response.text().catch(() => ""));
    });

    await page.addInitScript(() => localStorage.setItem("has_visited", "1"));
    if (wallet)
    {
        await page.exposeFunction("test_wallet", async (method, params) =>
        {
            if (method === "eth_requestAccounts") return [wallet.address];
            const message = Buffer.from(params[0].slice(2), "hex").toString();
            return sign(message);
        });
        await page.addInitScript(() =>
        {
            window.ethereum =
            {
                async request({ method, params })
                {
                    const result = await window.test_wallet(method, params);
                    if (result === "REJECT") throw { code: 4001, message: "User rejected" };
                    return result;
                }
            };
        });
    }

    await page.exposeFunction("test_google", (client_id, nonce) => google_token(google_sub, client_id, nonce));
    await page.route("https://accounts.google.com/gsi/client", route =>
        route.fulfill({ contentType: "text/javascript", body: GOOGLE_SCRIPT }));

    await page.goto(CLIENT);
    await page.locator("#discord-modal-close").click({ timeout: 3_000 }).catch(() => {});
    await page.locator("#enter").waitFor();
    return { page, context, log, wallet, google_sub };
}

export async function register(page)
{
    const name = random_name();
    await page.fill(".swal2-input", name);
    await page.click(".swal2-confirm");
    await page.getByText("You have successfully registered.").waitFor();
    await page.click(".swal2-confirm");
    await page.getByText(`Play as ${name}`).waitFor();
    return name;
}

export async function google_sign_in(page)
{
    await page.click("#google-button");
    await page.click("#fake-google");
    await page.locator("#google-button").waitFor({ state: "hidden" });
}

/** Checks that an action tells guests to sign in. */
export async function expect_locked(page, action)
{
    await action();
    await page.getByText("Sign in to unlock this.").waitFor();
    await page.click(".swal2-confirm");
    await page.locator(".swal2-container").waitFor({ state: "hidden" });
}

export async function open_1v1(page)
{
    await page.locator("[id='1v1']").click();
    await page.locator("#close").click({ timeout: 3_000 }).catch(() => {});
}

/** Clicks Begin Matchmaking. Only one test may search at a time, or its players get matched with others. */
export async function search(page, name)
{
    await page.fill("#name", name);
    await page.click("#enter");
    await page.getByText("Finding opponent...").waitFor();
}

export async function assert_menu_reset(page)
{
    assert.equal(await page.locator("#enter").innerText(), "Begin Matchmaking");
    assert.equal(await page.locator("#enter.disabled").count(), 0, "Play stayed disabled");
    await page.locator("#set").waitFor(); // The team is back.
}

/** Opens an invitation link as a new guest and accepts it. */
export async function accept_link(link)
{
    const guest = await open({ wallet: null });
    await guest.page.goto(link);
    await guest.page.reload();
    await guest.page.getByText("invites you to a free 1v1").waitFor();
    await guest.page.click(".swal2-confirm");
    await guest.page.getByText("Match found!").waitFor();
    return guest;
}

/** A free match between two guests, who have both spawned. Nobody presses Ready, so no round is played. */
export async function start_match()
{
    const winner = await open({ wallet: null });
    await open_1v1(winner.page);
    await winner.page.click("#invite-player");
    await winner.page.click(".swal2-confirm");
    await winner.page.getByText("Waiting for an opponent").waitFor();
    const loser = await accept_link(await winner.page.locator(".swal2-input").inputValue());
    for (const { page } of [winner, loser])
    {
        await page.getByText("Match found!").waitFor({ timeout: 20_000 });
        await page.waitForTimeout(1_000);
        await page.locator("#discord-modal-close").click({ timeout: 3_000 }).catch(() => {});
        await spawn(page, "player");
    }
    return { winner, loser };
}

/**
 * The loser leaves, so the winner wins. The server takes about 70 seconds to decide it, and closes
 * the game 5 seconds later.
 */
export async function forfeit({ winner, loser })
{
    await loser.context.close();
    // Set by the "Arena closed" message, which comes together with the result.
    await winner.page.waitForFunction(() => window.client.tankwager_connection.should_reconnect, null, { timeout: 100_000 });
    return winner;
}

/** Long enough for the finished game to have closed. */
export const CLOSING_TIME = 8_000;

/**
 * Holds back a POST until just after the finished game has closed, which is 5 seconds after `decided`.
 * That is when the client is still dealing with the close.
 */
export const delay_until_closed = (page, url, decided) => page.route(url, async route =>
{
    if (route.request().method() === "POST")
        await new Promise(resolve => setTimeout(resolve, Math.max(0, decided + 5_300 - Date.now())));
    await route.continue();
});

/**
 * From now on, connecting to the current game again takes 2 seconds to fail, as on a slow network.
 * The server refuses a finished game within milliseconds, which hides what a late failure does.
 */
export const slow_reconnect = (page, port) => page.evaluate(port =>
{
    const finished = window.client.tankwager_connection.tankwager_connection.url;
    const Real = window.WebSocket;
    window.WebSocket = class extends Real
    {
        constructor(url) { super(url === finished ? `ws://127.0.0.1:${port}/` : url); }
    };
}, port);

export async function assert_waiting(page)
{
    await page.getByText("Waiting for an opponent").waitFor();
    await page.waitForTimeout(2_000);
    await page.getByText("Waiting for an opponent").waitFor();
    const { url, open: is_open } = await connection(page);
    assert.ok(url.includes("/1v1/invite") && is_open, "the waiting connection was closed");
}

/** Leaves the death screen. */
export async function to_menu(page)
{
    await page.waitForFunction(() => window.client.tankwager_canvas.phase === 2); // RenderPhase.Dead
    await page.keyboard.press("Enter");
    await page.locator(".container.show").waitFor();
}

/** The connection the game is using now. */
export const connection = page => page.evaluate(() =>
{
    const socket = window.client.tankwager_connection.tankwager_connection;
    return { url: socket?.url ?? "", open: socket?.readyState === WebSocket.OPEN };
});

/** The status of an API request or WebSocket handshake made with this browser's cookies. */
export async function status_of(context, method, path)
{
    const cookies = (await context.cookies(CLIENT)).map(({ name, value }) => `${name}=${value}`).join("; ");
    const upgrade = { Connection: "Upgrade", Upgrade: "websocket", "Sec-WebSocket-Version": "13", "Sec-WebSocket-Key": randomBytes(16).toString("base64") };
    return new Promise((resolve, reject) =>
    {
        const request = http_request(SERVER + path,
        {
            method,
            headers: { Origin: CLIENT, Cookie: cookies, "Content-Type": "application/json", ...(method === "GET" ? upgrade : {}) }
        });
        request.on("response", response => { response.resume(); resolve(response.statusCode); });
        request.on("upgrade", (response, socket) => { socket.destroy(); resolve(response.statusCode); });
        request.on("error", reject);
        request.end(path === "/register" ? JSON.stringify({ name: random_name() }) : undefined);
    });
}

export async function create_sandbox(page, is_private = false)
{
    const created = page.waitForResponse(response => response.url().includes("/create_server"));
    await page.click("#new_server");
    assert.doesNotMatch(await page.locator(".swal2-popup").innerText(), /region/i);
    if (is_private) await page.check("#privacy-checkbox", { force: true });
    await page.click(".swal2-confirm");
    const response = await created;
    assert.equal(response.status(), 200);
    const sandbox = await response.json();
    await page.keyboard.press("Escape");
    return sandbox;
}

/** Logs in with the page's wallet. `session` is a visitor from `open`, or a new one. */
export async function log_in({ session: visitor, ...options } = {})
{
    const session = visitor ?? await open(options);
    await session.page.click("#wallet-button");
    const name = await register(session.page);
    return { ...session, name };
}

export async function spawn(page, name)
{
    await page.fill("#name", name);
    await page.click("#enter");
    await page.locator(".container.show").waitFor({ state: "hidden" });
}

export async function player_info(name)
{
    const response = await fetch(`${SERVER}/get_player_info`,
    {
        method: "POST",
        headers: { "Content-Type": "application/json", Origin: CLIENT },
        body: JSON.stringify({ identifier: name, category: "name" })
    });
    assert.equal(response.status, 200);
    return response.json();
}

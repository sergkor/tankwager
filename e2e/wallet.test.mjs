// Browser tests for wallet and Google login. Needs the server on 8081 and the client on 3000.
import assert from "node:assert/strict";
import { after, before, describe, it } from "node:test";
import { createPrivateKey, createPublicKey, generateKeyPairSync, randomBytes, sign as sign_bytes } from "node:crypto";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { createServer, request as http_request } from "node:http";
import { createServer as create_tcp_server } from "node:net";
import { Wallet } from "ethers";
import { chromium } from "playwright";

const CLIENT = process.env.CLIENT_URL ?? "http://localhost:3000";
const SERVER = "http://127.0.0.1:8081";
const random_name = () => "t" + randomBytes(5).toString("hex");

const KEY_FILE = new URL("test-key.pem", import.meta.url);
const KEYS_PORT = 3999;
const IPHONE = "Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.0 Mobile/15E148 Safari/604.1";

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
async function new_context(options)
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

let browser;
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
async function open({ wallet = Wallet.createRandom(), sign = message => wallet.signMessage(message), google_sub = randomBytes(8).toString("hex") } = {})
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

async function register(page)
{
    const name = random_name();
    await page.fill(".swal2-input", name);
    await page.click(".swal2-confirm");
    await page.getByText("You have successfully registered.").waitFor();
    await page.click(".swal2-confirm");
    await page.getByText(`Play as ${name}`).waitFor();
    return name;
}

async function google_sign_in(page)
{
    await page.click("#google-button");
    await page.click("#fake-google");
    await page.locator("#google-button").waitFor({ state: "hidden" });
}

/** Checks that an action tells guests to sign in. */
async function expect_locked(page, action)
{
    await action();
    await page.getByText("Sign in to unlock this.").waitFor();
    await page.click(".swal2-confirm");
    await page.locator(".swal2-container").waitFor({ state: "hidden" });
}

async function open_1v1(page)
{
    await page.locator("[id='1v1']").click();
    await page.locator("#close").click({ timeout: 3_000 }).catch(() => {});
}

/** Clicks Begin Matchmaking. Only one test may search at a time, or its players get matched with others. */
async function search(page, name)
{
    await page.fill("#name", name);
    await page.click("#enter");
    await page.getByText("Finding opponent...").waitFor();
}

async function assert_menu_reset(page)
{
    assert.equal(await page.locator("#enter").innerText(), "Begin Matchmaking");
    assert.equal(await page.locator("#enter.disabled").count(), 0, "Play stayed disabled");
    await page.locator("#set").waitFor(); // The team is back.
}

/** Opens an invitation link as a new guest and accepts it. */
async function accept_link(link)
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
async function start_match()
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
async function forfeit({ winner, loser })
{
    await loser.context.close();
    // Set by the "Arena closed" message, which comes together with the result.
    await winner.page.waitForFunction(() => window.client.tankwager_connection.should_reconnect, null, { timeout: 100_000 });
    return winner;
}

/** Long enough for the finished game to have closed. */
const CLOSING_TIME = 8_000;

/**
 * Holds back a POST until just after the finished game has closed, which is 5 seconds after `decided`.
 * That is when the client is still dealing with the close.
 */
const delay_until_closed = (page, url, decided) => page.route(url, async route =>
{
    if (route.request().method() === "POST")
        await new Promise(resolve => setTimeout(resolve, Math.max(0, decided + 5_300 - Date.now())));
    await route.continue();
});

/**
 * From now on, connecting to the current game again takes 2 seconds to fail, as on a slow network.
 * The server refuses a finished game within milliseconds, which hides what a late failure does.
 */
const slow_reconnect = (page, port) => page.evaluate(port =>
{
    const finished = window.client.tankwager_connection.tankwager_connection.url;
    const Real = window.WebSocket;
    window.WebSocket = class extends Real
    {
        constructor(url) { super(url === finished ? `ws://127.0.0.1:${port}/` : url); }
    };
}, port);

async function assert_waiting(page)
{
    await page.getByText("Waiting for an opponent").waitFor();
    await page.waitForTimeout(2_000);
    await page.getByText("Waiting for an opponent").waitFor();
    const { url, open: is_open } = await connection(page);
    assert.ok(url.includes("/1v1/invite") && is_open, "the waiting connection was closed");
}

/** Leaves the death screen. */
async function to_menu(page)
{
    await page.waitForFunction(() => window.client.tankwager_canvas.phase === 2); // RenderPhase.Dead
    await page.keyboard.press("Enter");
    await page.locator(".container.show").waitFor();
}

/** The connection the game is using now. */
const connection = page => page.evaluate(() =>
{
    const socket = window.client.tankwager_connection.tankwager_connection;
    return { url: socket?.url ?? "", open: socket?.readyState === WebSocket.OPEN };
});

/** The status of an API request or WebSocket handshake made with this browser's cookies. */
async function status_of(context, method, path)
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

async function create_sandbox(page, is_private = false)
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

async function log_in(options)
{
    const session = await open(options);
    await session.page.click("#wallet-button");
    const name = await register(session.page);
    return { ...session, name };
}

async function spawn(page, name)
{
    await page.fill("#name", name);
    await page.click("#enter");
    await page.locator(".container.show").waitFor({ state: "hidden" });
}

async function player_info(name)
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

describe("wallet login", { concurrency: 3 }, () =>
{
    it("lets guests play and create sandboxes, but not ranked games", async () =>
    {
        const { page, context, log } = await open({ wallet: null });
        await page.locator("#server-entry.selected").waitFor();
        assert.deepEqual(await page.locator("#server-entry.selected span").count(), 2, "expected only the mode and players");
        assert.doesNotMatch(await page.locator("body").innerText(), /NYC|New York|Region/i);

        await open_1v1(page);
        await page.fill("#name", "guest");
        await expect_locked(page, () => page.click("#enter"));
        await page.click("#scoring");

        const sandbox = await create_sandbox(page);
        assert.match(sandbox.host, /^guest:[0-9a-f]{32}$/);
        const [cookie] = await context.cookies(CLIENT);
        assert.deepEqual([cookie.name, cookie.httpOnly, cookie.sameSite], ["guest", true, "Strict"]);
        assert.ok(log.bodies.every(body => !body.includes(cookie.value)), "the guest token leaked");
        assert.equal(await status_of(context, "POST", "/create_server?private=false"), 400);
        await page.getByText("Connected to server!").waitFor();
        await spawn(page, "guest");

        // Only the host gets the arena settings.
        await page.click("#settings");
        await page.locator("#settings-config").waitFor();
        await page.click("#settings-close");

        await page.reload();
        await page.locator("#discord-modal-close").click({ timeout: 3_000 }).catch(() => {});
        await page.click("#wallet-button");
        await page.getByText("No wallet found.").waitFor();

        // A link to a game that does not exist says so, and leads back to the arena.
        await page.goto(`${CLIENT}/#nosuchgame?region=nyc`);
        await page.reload();
        await page.getByText("The ID you entered is invalid").waitFor();
        await page.click(".swal2-confirm");
        await page.locator("#server-entry.selected").waitFor();

        assert.deepEqual(log.errors, []);
        assert.deepEqual(log.urls.filter(url => /firebase|identitytoolkit|accounts\.google|googletagmanager|google-analytics|scoring.*token=/.test(url)), []);
    });

    it("logs in, survives a reload, creates a sandbox and logs out", async () =>
    {
        const { page, context, log, wallet, name } = await log_in();
        const [cookie] = await context.cookies(CLIENT);
        assert.deepEqual([cookie.name, cookie.httpOnly, cookie.sameSite], ["session", true, "Strict"]);

        await page.reload();
        await page.getByText(`Play as ${name}`).waitFor();
        await page.locator("#discord-modal-close").click({ timeout: 3_000 }).catch(() => {});

        const sandbox = await create_sandbox(page);
        assert.equal(sandbox.host, (await player_info(name)).id);

        await page.click("#logout-button");
        await page.getByText("Play as guest").waitFor();
        assert.equal((await context.cookies(CLIENT)).length, 0);

        // Only the player's own sign-in message may contain their address.
        const leaks = log.bodies.filter(body =>
            body.toLowerCase().includes(wallet.address.toLowerCase()) && !body.includes("wants you to sign in"));
        assert.deepEqual(leaks, []);
        assert.deepEqual(log.errors, []);
    });

    it("explains declined, unsupported and invalid signatures", async () =>
    {
        const other = Wallet.createRandom();
        const cases =
        [
            [() => "REJECT", "Sign-in cancelled."],
            [() => "0x" + "ab".repeat(200), "Smart contract wallets are not supported yet."],
            [message => other.signMessage(message), "Sign-in expired. Please try again."]
        ];
        await Promise.all(cases.map(async ([sign, text]) =>
        {
            const { page } = await open({ sign });
            await page.click("#wallet-button");
            await page.getByText(text).waitFor();
            assert.ok(await page.locator("#wallet-button").isVisible());
            assert.ok(!await page.locator("#logout-button").isVisible());
        }));
    });

    it("gives Google players a name and ranked games, and links a wallet later", async () =>
    {
        const host = await log_in();
        const sandbox = await create_sandbox(host.page);

        const { page, context, log, google_sub, wallet } = await open();
        await google_sign_in(page);
        await register(page);

        const [arena] = (await (await fetch(`${SERVER}/servers`)).json()).filter(server => !server.host);
        const guest = await new_context();
        const checks =
        [
            ["GET", `/scoring?id=${arena.id}`, 101, 101],
            ["GET", `/scoring?id=${sandbox.id}`, 101, 101],
            ["GET", "/1v1?id=null", 401, 101],
            ["POST", "/register", 401, 200]
        ];
        for (const [method, path, as_guest, as_google] of checks)
        {
            assert.equal(await status_of(guest, method, path), as_guest, `guest ${path}`);
            assert.equal(await status_of(context, method, path), as_google, `Google ${path}`);
        }

        // An invite link leads into the sandbox.
        await page.goto(`${CLIENT}/#${sandbox.id}?region=nyc`);
        await page.reload();
        await page.getByText("Connected to server!").waitFor();
        await page.locator("#discord-modal-close").click({ timeout: 3_000 }).catch(() => {});
        assert.ok(await page.locator("#wallet-button").isVisible());
        await page.click("#wallet-button");
        await page.getByText("Your wallet and Google login are now linked.").waitFor();
        assert.deepEqual(log.errors, []);

        // Google alone now reaches the full account from another browser.
        const other = await open({ wallet: null, google_sub });
        await google_sign_in(other.page);
        await other.page.locator("#wallet-button").waitFor({ state: "hidden" });

        const leaks = [...log.bodies, ...other.log.bodies].filter(body => body.includes(google_sub)
            || (body.toLowerCase().includes(wallet.address.toLowerCase()) && !body.includes("wants you to sign in")));
        assert.deepEqual(leaks, []);
    });

    it("links Google to a wallet account and refuses a second one", async () =>
    {
        const first = await log_in();
        await google_sign_in(first.page);
        await first.page.getByText("Your wallet and Google login are now linked.").waitFor();
        await first.page.getByText(`Play as ${first.name}`).waitFor();

        const second = await log_in({ google_sub: first.google_sub });
        await second.page.click("#google-button");
        await second.page.click("#fake-google");
        await second.page.getByText("This login belongs to another account").waitFor();
    });

    it("hides Google login when it is off and explains when its script is blocked", async () =>
    {
        const { page } = await open();
        await page.unroute("https://accounts.google.com/gsi/client");
        await page.route("https://accounts.google.com/gsi/client", route => route.abort());
        await page.click("#google-button");
        await page.getByText("Could not load Google sign-in.").waitFor();

        await page.route("**/auth/config", route => route.fulfill(
        {
            json: { google_client_id: null },
            headers: { "Access-Control-Allow-Origin": CLIENT, "Access-Control-Allow-Credentials": "true" }
        }));
        await page.reload();
        await page.getByText("Play as guest").waitFor();
        await page.waitForTimeout(500);
        assert.ok(!await page.locator("#google-button").isVisible());
        assert.ok(await page.locator("#wallet-button").isVisible());
    });

    it("plays a 1v1 and changes both ELO ratings", { timeout: 150_000 }, async () =>
    {
        const players = await Promise.all([log_in(), log_in()]);
        const before = await Promise.all(players.map(({ name }) => player_info(name)));

        for (const { page } of players) await open_1v1(page);
        const [first, second] = players;

        // Inviting abandons a search, and cancelling leaves the menu usable.
        await search(first.page, first.name);
        await first.page.click("#invite-player");
        await first.page.click(".swal2-confirm");
        await first.page.getByText("Waiting for an opponent").waitFor();
        const arena = first.page.waitForEvent("websocket", socket => socket.url().includes("/scoring"));
        await first.page.click(".swal2-cancel");
        await arena;
        await assert_menu_reset(first.page);

        // So does the Scoring tab.
        await search(first.page, first.name);
        const reconnected = first.page.waitForEvent("websocket", socket => socket.url().includes("/scoring"));
        await first.page.click("#scoring");
        assert.equal(await first.page.locator("#enter.disabled").count(), 0, "Play stayed disabled");
        await reconnected;
        await first.page.locator("[id='1v1']").click();
        await assert_menu_reset(first.page);

        // A match found behind an open dialog closes it, and then there is no inviting.
        await search(first.page, first.name);
        await first.page.click("#invite-player");
        await first.page.getByText("Let anybody join").waitFor();
        await search(second.page, second.name);
        await first.page.getByText("Let anybody join").waitFor({ state: "hidden", timeout: 20_000 });
        await first.page.getByText("Match found!").waitFor();
        await first.page.click("#invite-player");
        await first.page.getByText("Finish or leave your current 1v1 first.").waitFor();
        await first.page.click(".swal2-confirm");

        await Promise.all(players.map(async ({ page, name }) =>
        {
            await page.getByText("Match found!").waitFor({ timeout: 20_000 });
            await page.waitForTimeout(1_000);
            await spawn(page, name);
        }));

        // Leaving forfeits the match after about a minute.
        await players[1].context.close();
        const changed = async index =>
            JSON.stringify((await player_info(players[index].name)).elo) !== JSON.stringify(before[index].elo);
        for (let i = 0; i < 100 && !(await changed(0) && await changed(1)); i++)
            await new Promise(resolve => setTimeout(resolve, 1_000));
        assert.ok(await changed(0), "the winner's ELO did not change");
        assert.ok(await changed(1), "the loser's ELO did not change");
    });

    it("lets two guests play a free game through a link", { timeout: 60_000 }, async () =>
    {
        const host = await open({ wallet: null });
        await open_1v1(host.page);
        await host.page.fill("#name", "host");
        await host.page.click("#invite-player");
        await host.page.click(".swal2-confirm");
        await host.page.getByText("Waiting for an opponent").waitFor();
        const link = await host.page.locator(".swal2-input").inputValue();
        assert.match(link, /#invite=[0-9a-f]{32}$/);

        // It was not listed, and reloading does not lose it.
        const id = link.split("=")[1];
        assert.ok(!(await (await fetch(`${SERVER}/invites`)).json()).some(invite => invite.id === id));
        await host.page.reload();
        await host.page.getByText("Waiting for an opponent").waitFor();

        const guest = await open({ wallet: null });
        await guest.page.goto(link);
        await guest.page.reload();
        await guest.page.getByText("host invites you to a free 1v1").waitFor();
        await guest.page.click(".swal2-confirm");
        // Closed only now: under the dialog, this click would hit the backdrop and decline.
        await guest.page.locator("#discord-modal-close").click({ timeout: 3_000 }).catch(() => {});

        for (const { page, log } of [host, guest])
        {
            await page.getByText("Match found!").waitFor({ timeout: 20_000 });
            await page.waitForTimeout(1_000);
            await spawn(page, "player");
            assert.ok(await page.locator("#ready-checkbox").isVisible());
            assert.match(page.url(), /ranked=true&rated=false/);
            assert.deepEqual(log.errors, []);
        }

        // A match that was left does not block inviting.
        await host.page.reload();
        await host.page.getByText("Match found!").waitFor();
        await host.page.locator("#discord-modal-close").click({ timeout: 3_000 }).catch(() => {});
        // An opponent's name cannot pass for the result.
        await host.page.evaluate(() => window.client.tankwager_canvas.add_notification(
            { message: "no ELO changes has won the round!", r: 0, g: 255, b: 0 }));
        await host.page.evaluate(() => window.client.tankwager_canvas.add_notification(
            { message: "Arena closed has won the round!", r: 0, g: 255, b: 0 }));
        assert.equal(await host.page.evaluate(() => window.client.tankwager_connection.should_reconnect), false);
        await host.page.click("#invite-player");
        await host.page.getByText("Finish or leave your current 1v1 first.").waitFor();
        await host.page.click(".swal2-confirm");
        await host.page.click("#scoring");
        await host.page.locator("#server-entry.selected").waitFor();
        await host.page.locator("[id='1v1']").click();
        await host.page.click("#invite-player");
        await host.page.getByText("Let anybody join").waitFor();

        const late = await open({ wallet: null });
        await late.page.goto(link);
        await late.page.reload();
        await late.page.getByText("This invitation was already accepted, or it has expired.").waitFor();
        for (const { context } of [host, guest, late]) await context.close();
    });

    it("lists public games and removes cancelled ones", async () =>
    {
        const host = await log_in();
        await open_1v1(host.page);
        await host.page.click("#invite-player");
        await host.page.locator(".swal2-checkbox input").check();
        await host.page.click(".swal2-confirm");
        await host.page.getByText("Waiting for an opponent").waitFor();

        const guest = await open({ wallet: null });
        await open_1v1(guest.page);
        const entry = guest.page.locator(".invite-entry", { hasText: host.name });
        await entry.waitFor();
        assert.match(await entry.innerText(), /1500 ELO/);

        await host.page.click(".swal2-cancel");
        await entry.waitFor({ state: "detached", timeout: 10_000 });
        await host.page.locator("#server-entry.selected").waitFor({ state: "attached" });
        assert.deepEqual([...host.log.errors, ...guest.log.errors], []);
    });

    it("keeps an invitation through lost connections and a late cancel", { timeout: 90_000 }, async () =>
    {
        const host = await open({ wallet: null });
        // Keeps the waiting connection, so the test can drop it or make the next one be refused.
        await host.page.addInitScript(() =>
        {
            const Real = window.WebSocket;
            window.WebSocket = class extends Real
            {
                constructor(url)
                {
                    const waiting = url.includes("/1v1/invite");
                    super(waiting && window.refuse ? url.replace(/id=.*/, "id=0") : url);
                    if (waiting) window.waiting_socket = this;
                }
            };
        });
        await host.page.goto(CLIENT); // The address now names the arena, so a reload would not do.
        await host.page.locator("#discord-modal-close").click({ timeout: 3_000 }).catch(() => {});
        await host.page.locator("#server-entry.selected").waitFor();
        await open_1v1(host.page);
        await host.page.click("#invite-player");
        await host.page.click(".swal2-confirm");
        await host.page.getByText("Waiting for an opponent").waitFor();
        const link = await host.page.locator(".swal2-input").inputValue();
        const drop = () => host.page.evaluate(() => window.waiting_socket.close());

        const reconnects = async () =>
        {
            const again = host.page.waitForEvent("websocket", socket => socket.url().includes("/1v1/invite"));
            await drop();
            await again;
            await host.page.getByText("Waiting for an opponent").waitFor();
        };

        // It reconnects once by itself.
        await reconnects();

        // A connection that drops again straight away is not retried without end.
        await drop();
        await host.page.getByText("The connection to your invitation was lost.").waitFor();
        await host.page.getByRole("button", { name: "Reconnect" }).click();
        await host.page.getByText("Waiting for an opponent").waitFor();

        // One that stayed open for a while is retried again.
        await host.page.waitForTimeout(11_000);
        await reconnects();

        // When the retry fails, the host can reconnect.
        await host.page.waitForTimeout(11_000);
        await host.page.evaluate(() => { window.refuse = true; });
        await drop();
        await host.page.getByText("The connection to your invitation was lost.").waitFor();
        assert.equal(await host.page.evaluate(() => window.location.href), link);
        await host.page.evaluate(() => { window.refuse = false; });
        await host.page.getByRole("button", { name: "Reconnect" }).click();
        await host.page.getByText("Waiting for an opponent").waitFor();

        // A cancel that did not reach the server keeps the invitation.
        await host.page.route("**/invites/*/cancel", route => route.abort());
        await host.page.click(".swal2-cancel");
        await host.page.getByText("Could not cancel the invitation.").waitFor();
        await host.page.click(".swal2-confirm");
        await host.page.getByText("Waiting for an opponent").waitFor();
        await host.page.unroute("**/invites/*/cancel");

        // A link that cannot be loaded is not called expired.
        const guest = await open({ wallet: null });
        const invitation = `**/invites/${link.split("=")[1]}`;
        await guest.page.route(invitation, route => route.abort());
        await guest.page.goto(link);
        await guest.page.reload();
        await guest.page.getByText("Could not open the invitation.").waitFor();
        assert.equal(guest.page.url(), link);
        await guest.page.unroute(invitation);
        await guest.page.getByRole("button", { name: "Try again" }).click();
        await guest.page.getByText("invites you to a free 1v1").waitFor();

        // Accepted while the host's cancel is on its way: both get the match.
        await host.page.route("**/invites/*/cancel", async route =>
        {
            await guest.page.click(".swal2-confirm");
            await guest.page.getByText("Match found!").waitFor();
            await route.continue();
        });
        await host.page.click(".swal2-cancel");
        await host.page.getByText("Match found!").waitFor();
        assert.match(host.page.url(), /ranked=true&rated=false/);

        // A host whose page was suspended returns to the invitation's address, and still gets the match.
        await host.page.goto(link);
        await host.page.reload();
        await host.page.getByText("Match found!").waitFor();
        assert.match(host.page.url(), /ranked=true&rated=false/);
        assert.deepEqual([...host.log.errors, ...guest.log.errors], []);
        for (const { context } of [host, guest]) await context.close();
    });
});

// Alone, because the server lets each address accept only three free games at a time.
describe("after a finished match", () =>
{
    it("keeps what comes next safe from the finished game", { timeout: 300_000 }, async () =>
    {
        // Accepts connections and drops them 2 seconds later.
        const slow = create_tcp_server(socket => setTimeout(() => socket.destroy(), 2_000)).unref();
        await new Promise(resolve => slow.listen(0, "127.0.0.1", resolve));
        const { port } = slow.address();

        const errors = [];
        // Settled, so that one failure does not hide what happened to the other winner.
        const run = async cases =>
        {
            const names = Object.keys(cases);
            const results = await Promise.allSettled(names.map(name => cases[name]()));
            return results.flatMap((result, i) => result.status === "rejected" ? [`${names[i]}: ${result.reason.message}`] : []);
        };

        // Two matches at a time. These winners do not start another game.
        const failer = await start_match();
        const reader = await start_match();
        const failures = await run(
        {
            // The invitation cannot be created.
            "failed create": async () =>
            {
                const { page, log } = await forfeit(failer);
                errors.push(log.errors);
                await to_menu(page);
                await page.route("**/invites", route => route.request().method() === "POST" ? route.abort() : route.continue());
                await page.click("#invite-player");
                await page.click(".swal2-confirm");
                await page.getByText("Could not create the invitation.").waitFor();
                await page.click(".swal2-confirm");
                await page.waitForTimeout(CLOSING_TIME);
                assert.equal(await page.locator(".swal2-popup").count(), 0);
                assert.ok(await page.locator("[id='1v1'].selected").isVisible());
                await assert_menu_reset(page);
                const { url, open: is_open } = await connection(page);
                assert.ok(url.includes("/scoring") && is_open, "there is no arena connection");
            },
            // The game closes while the dialog is still open. Behind it, the winner returns to the
            // 1v1 menu and the ratings as after any match, without an error.
            "open dialog": async () =>
            {
                const { page, log } = await forfeit(reader);
                errors.push(log.errors);
                await to_menu(page);
                await page.click("#invite-player");
                await page.getByText("Let anybody join").waitFor();
                await page.waitForTimeout(CLOSING_TIME);
                assert.equal(await page.getByText("The ID you entered is invalid").count(), 0);
                await page.getByText("Let anybody join").waitFor();
                assert.ok(await page.locator("[id='1v1'].selected").count());
                await assert_menu_reset(page);
                assert.equal(await page.evaluate(() => window.client.tankwager_elements.stats_leaderboard_modal.style.zIndex), "9");
                assert.equal(await page.evaluate(() => window.location.hash), "");
                await page.click(".swal2-confirm");
                await assert_waiting(page);
            }
        });
        for (const { winner } of [failer, reader]) await winner.context.close();

        // These do, while the other one's match may still be running.
        const friend = await open({ wallet: null });
        const friend_name = random_name();
        await open_1v1(friend.page);
        await friend.page.fill("#name", friend_name);
        await friend.page.click("#invite-player");
        await friend.page.locator(".swal2-checkbox input").check();
        await friend.page.click(".swal2-confirm");
        await friend.page.getByText("Waiting for an opponent").waitFor();

        const creator = await start_match();
        const joiner = await start_match();
        failures.push(...await run(
        {
            // The game closes while the invitation is being created.
            "create": async () =>
            {
                const { page, log } = await forfeit(creator);
                const decided = Date.now();
                errors.push(log.errors);
                await to_menu(page);
                await delay_until_closed(page, "**/invites", decided);
                await slow_reconnect(page, port);
                await page.click("#invite-player");
                await page.click(".swal2-confirm");
                await assert_waiting(page);
                await accept_link(await page.locator(".swal2-input").inputValue());
                await page.getByText("Match found!").waitFor();
            },
            // The game closes while an invitation is being accepted.
            "accept": async () =>
            {
                const { page, log } = await forfeit(joiner);
                const decided = Date.now();
                errors.push(log.errors);
                await to_menu(page);
                await delay_until_closed(page, "**/invites/*/accept", decided);
                await slow_reconnect(page, port);
                await page.evaluate(() => window.client.tankwager_elements.invites.refresh()); // Instead of waiting for the timer.
                await page.locator(".invite-entry", { hasText: friend_name }).getByRole("button").click();
                await page.click(".swal2-confirm");
                await page.getByText("Match found!").waitFor({ timeout: 20_000 });
                await friend.page.getByText("Match found!").waitFor();
                await page.waitForTimeout(2_000);
                assert.equal(await page.getByText("The ID you entered is invalid").count(), 0);
                const { url, open: is_open } = await connection(page);
                assert.ok(url.includes("/scoring") && is_open, "the new match was closed");
            }
        }));
        assert.deepEqual(failures, []);
        assert.deepEqual(errors.flat(), []);
        slow.close();
    });
});

describe("spectator mode", { concurrency: 2 }, () =>
{
    for (const mobile of [false, true])
        it(`tells ${mobile ? "mobile" : "desktop"} players in FFA how to leave, and lets them respawn`, async () =>
        {
            const context = await new_context(mobile ? { viewport: { width: 844, height: 390 }, hasTouch: true, isMobile: true, userAgent: IPHONE } : { viewport: { width: 1280, height: 720 } });
            const page = await context.newPage();
            page.setDefaultTimeout(10_000);

            // The game draws its text on canvases, so record what is drawn.
            await page.addInitScript(() =>
            {
                localStorage.setItem("has_visited", "1");
                window.drawn = {};
                const fill_text = CanvasRenderingContext2D.prototype.fillText;
                CanvasRenderingContext2D.prototype.fillText = function (text, ...position)
                {
                    window.drawn[text] = performance.now();
                    return fill_text.call(this, text, ...position);
                };
            });
            const sees = text => page.waitForFunction(text => performance.now() - window.drawn[text] < 300, text);
            const hint = mobile ? "Tap the rope button to exit, then Spawn to play again" : "Press O to exit, then Enter to respawn";

            await page.goto(CLIENT);
            await page.locator("#discord-modal-close").click({ timeout: 3_000 }).catch(() => {});
            await page.locator("#server-entry.selected").waitFor();
            await spawn(page, "guest");

            // Spectator is the first tank in the upgrade menu.
            await sees("Spectator");
            const menu = page.locator("#upgrades_canvas");
            for (let i = 0; i < 10 && !await page.evaluate(() => window.drawn["You are spectating"]); ++i)
            {
                const { x, y, width } = await menu.boundingBox();
                await page.mouse.click(x + width * 0.29, y + width * 0.27, { delay: 100 });
                await page.waitForTimeout(500);
            }

            await sees("You are spectating");
            await sees(hint);
            if (process.env.SCREENSHOTS) await page.screenshot({ path: `${process.env.SCREENSHOTS}/spectator-${mobile ? "mobile" : "desktop"}.png` });

            if (mobile) await page.locator("#suicide").tap();
            else await page.keyboard.press("o", { delay: 100 });
            await sees("You left spectator mode");
            assert.equal(await page.evaluate(() => window.drawn["You were killed by:"]), undefined);
            if (process.env.SCREENSHOTS) await page.screenshot({ path: `${process.env.SCREENSHOTS}/left-${mobile ? "mobile" : "desktop"}.png` });

            await page.keyboard.press("Enter");
            await page.locator(".container.show").waitFor();
            await page.keyboard.press("Enter");
            await page.locator(".container.show").waitFor({ state: "hidden" });
            await sees("Spectator"); // The upgrade menu is back.
            await page.waitForFunction(text => performance.now() - window.drawn[text] > 300, hint);
            await context.close();
        });
});

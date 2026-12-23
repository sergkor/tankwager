// Browser tests for wallet login. Needs the server on 8081 and the client on 3000.
import assert from "node:assert/strict";
import { after, before, describe, it } from "node:test";
import { randomBytes } from "node:crypto";
import { Wallet } from "ethers";
import { chromium } from "playwright";

const CLIENT = process.env.CLIENT_URL ?? "http://localhost:3000";
const SERVER = "http://127.0.0.1:8081";
const random_name = () => "t" + randomBytes(5).toString("hex");

let browser;
// The production client disconnects browsers that announce they are automated.
before(async () => { browser = await chromium.launch({ args: ["--disable-blink-features=AutomationControlled"] }); });
after(() => browser.close());

/** Opens the game as a new visitor. `sign` replaces the wallet's signing, and `wallet: null` means no wallet. */
async function open({ wallet = Wallet.createRandom(), sign = message => wallet.signMessage(message) } = {})
{
    const context = await browser.newContext();
    const page = await context.newPage();
    page.setDefaultTimeout(10_000);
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

    await page.goto(CLIENT);
    await page.locator("#discord-modal-close").click({ timeout: 3_000 }).catch(() => {});
    await page.locator("#enter").waitFor();
    return { page, context, log, wallet };
}

async function log_in(options)
{
    const session = await open(options);
    const name = random_name();
    await session.page.click("#wallet-button");
    await session.page.fill(".swal2-input", name);
    await session.page.click(".swal2-confirm");
    await session.page.getByText("You have successfully registered.").waitFor();
    await session.page.click(".swal2-confirm");
    await session.page.getByText(`Play as ${name}`).waitFor();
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

describe("wallet login", { concurrency: true }, () =>
{
    it("lets guests play but not create sandboxes", async () =>
    {
        const { page, log } = await open({ wallet: null });
        await page.click("#new_server", { force: true });
        assert.equal(await page.locator("#region-selector").count(), 0);
        await spawn(page, "guest");

        await page.reload();
        await page.locator("#discord-modal-close").click({ timeout: 3_000 }).catch(() => {});
        await page.click("#wallet-button");
        await page.getByText("No wallet found.").waitFor();

        assert.deepEqual(log.errors, []);
        assert.deepEqual(log.urls.filter(url => /firebase|identitytoolkit|googletagmanager|google-analytics|scoring.*token=/.test(url)), []);
    });

    it("logs in, survives a reload, creates a sandbox and logs out", async () =>
    {
        const { page, context, log, wallet, name } = await log_in();
        const [cookie] = await context.cookies(CLIENT);
        assert.deepEqual([cookie.name, cookie.httpOnly, cookie.sameSite], ["session", true, "Strict"]);

        await page.reload();
        await page.getByText(`Play as ${name}`).waitFor();
        await page.locator("#discord-modal-close").click({ timeout: 3_000 }).catch(() => {});

        const created = page.waitForResponse(response => response.url().includes("/create_server"));
        await page.click("#new_server");
        await page.click(".swal2-confirm");
        const response = await created;
        assert.equal(response.status(), 200);
        assert.equal((await response.json()).host, (await player_info(name)).id);
        await page.keyboard.press("Escape");

        await page.click("#wallet-button");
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
            assert.equal(await page.locator("#wallet-button").innerText(), "Connect wallet");
        }));
    });

    it("plays a 1v1 and changes both ELO ratings", { timeout: 150_000 }, async () =>
    {
        const players = await Promise.all([log_in(), log_in()]);
        const before = await Promise.all(players.map(({ name }) => player_info(name)));

        for (const { page, name } of players)
        {
            await page.locator("[id='1v1']").click();
            await page.locator("#close").click({ timeout: 3_000 }).catch(() => {});
            await page.fill("#name", name);
            await page.click("#enter");
        }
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
});

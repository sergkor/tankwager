// Browser tests for games for USDC. Needs the client on 3000 and the server on 8081 with these two settings:
//   SETTLER_URL= http://127.0.0.1:8090
//   SETTLER_SECRET= browser-tests-only-0123456789abcdef
// Also works with the production build, because it never looks inside the game. Starts its own chain and signing service. Every key is new and worthless.
import assert from "node:assert/strict";
import { spawn as start } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { createServer } from "node:net";
import { after, before, describe, it } from "node:test";
import { ContractFactory, Interface, JsonRpcProvider, NonceManager, Wallet, parseEther } from "ethers";
import { CLIENT, SERVER, log_in, open, open_1v1, spawn } from "./helpers.mjs";

const SECRET = "browser-tests-only-0123456789abcdef";
const SETTLER_PORT = 8090;
const SETTLER = new URL("../settler/dist/settler/src/main.js", import.meta.url);
const USDC = 1_000_000n;
/** Every new account starts with this rating. */
const START_ELO = 1_500;

function artifact(name)
{
    const path = new URL(`../contracts/out/${name}.sol/${name}.json`, import.meta.url);
    assert.ok(existsSync(path), "Run `forge build` in contracts/ first.");
    return JSON.parse(readFileSync(path, "utf8"));
}

const sleep = duration => new Promise(resolve => setTimeout(resolve, duration));

/** Waits until `check` returns something truthy. */
async function eventually(check, message, timeout = 30_000)
{
    for (const end = Date.now() + timeout; Date.now() < end; await sleep(250))
    {
        const value = await check();
        if (value) return value;
    }
    assert.fail(message);
}

const free_port = () => new Promise((resolve, reject) =>
{
    const server = createServer().on("error", reject).listen(0, "127.0.0.1", () =>
    {
        const { port } = server.address();
        server.close(() => resolve(port));
    });
});

describe("games for USDC", () =>
{
    const programs = [];
    const [deployer, signer, gas, collector] = Array.from({ length: 4 }, () => Wallet.createRandom());
    let provider;
    let owner;
    let usdc;
    let escrow;

    const set_eth = (address, amount) => provider.send("anvil_setBalance", [address, "0x" + parseEther(amount).toString(16)]);
    const held = async wallet => Number(await usdc.balanceOf(wallet.address)) / 1e6;
    const claimable = async wallet => Number(await escrow.balances(wallet.address)) / 1e6;

    async function set_up()
    {
        assert.ok(existsSync(SETTLER), "Run `npm ci && npm run build` in settler/ first.");
        const port = await free_port();
        programs.push(start("anvil", ["--host", "127.0.0.1", "--port", String(port), "--block-time", "1", "--silent"], { stdio: "inherit" }));
        const rpc_url = `http://127.0.0.1:${port}`;
        const rpc = body => fetch(rpc_url, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) });
        await eventually(() => rpc({ jsonrpc: "2.0", id: 1, method: "eth_chainId", params: [] }).then(answer => answer.ok, () => false), "anvil did not start. Is Foundry installed?");

        // Without the cache, so that a balance is never an old one.
        provider = new JsonRpcProvider(rpc_url, undefined, { cacheTimeout: -1, pollingInterval: 200 });
        await set_eth(deployer.address, "10");
        await set_eth(gas.address, "10");
        owner = new NonceManager(deployer.connect(provider));
        const deploy = async (name, ...args) =>
        {
            const { abi, bytecode } = artifact(name);
            const contract = await new ContractFactory(abi, bytecode.object, owner).deploy(...args);
            await contract.waitForDeployment();
            return contract;
        };
        usdc = await deploy("MockUSDC");
        escrow = await deploy("PotEscrow", await usdc.getAddress(), deployer.address, signer.address, collector.address);

        const settler = start(process.execPath, [SETTLER.pathname],
        {
            stdio: "inherit",
            env:
            {
                RPC_URL: rpc_url, ESCROW_ADDRESS: await escrow.getAddress(), SIGNER_PRIVATE_KEY: signer.privateKey,
                GAS_PRIVATE_KEY: gas.privateKey, SHARED_SECRET: SECRET, PORT: String(SETTLER_PORT)
            }
        });
        programs.push(settler);
        const address = (await escrow.getAddress()).toLowerCase();
        await eventually(async () =>
        {
            assert.equal(settler.exitCode, null, "The signing service stopped.");
            const config = await (await fetch(`${SERVER}/pots/config`)).json();
            assert.ok(config.enabled, "The game server has no SETTLER_URL. See the top of this file.");
            return config.escrow?.escrow === address;
        }, "The game server does not reach the signing service. Is SETTLER_SECRET the one from this file?");
    }

    function clean_up()
    {
        provider?.destroy();
        for (const program of programs) program.kill();
    }

    // Programs left running after a failed start would keep the run from ending.
    before(() => set_up().catch(error => { clean_up(); throw error; }));
    after(clean_up);

    /** A wallet which confirms everything at once, unless `rules` say otherwise. */
    async function player(usdc_amount)
    {
        const wallet = Wallet.createRandom();
        const rules = { reject: null, account: wallet.address, chain_id: "0x1", sent: [] };
        await set_eth(wallet.address, "1");
        await (await usdc.mint(wallet.address, BigInt(usdc_amount) * USDC)).wait();
        const account = new NonceManager(wallet.connect(provider));

        async function request(method, params)
        {
            if (method === rules.reject) return { error: { code: 4001, message: "User rejected" } };
            switch (method)
            {
                case "eth_accounts":
                case "eth_requestAccounts": return { result: [rules.account] };
                case "personal_sign": return { result: await wallet.signMessage(Buffer.from(params[0].slice(2), "hex")) };
                case "eth_chainId": return { result: rules.chain_id };
                case "wallet_switchEthereumChain": rules.chain_id = params[0].chainId; return { result: null };
                case "eth_sendTransaction":
                {
                    assert.equal(params[0].from.toLowerCase(), wallet.address.toLowerCase());
                    const { hash } = await account.sendTransaction({ to: params[0].to, data: params[0].data });
                    rules.sent.push(params[0]);
                    return { result: hash };
                }
                default: return { result: await provider.send(method, params ?? []) };
            }
        }

        const session = await open({ wallet: null });
        await session.page.exposeFunction("test_wallet", (method, params) =>
            request(method, params).catch(error => ({ error: { code: -32000, message: error.shortMessage ?? error.message } })));
        await session.page.addInitScript(() =>
        {
            window.ethereum =
            {
                async request({ method, params })
                {
                    const { result, error } = await window.test_wallet(method, params);
                    if (error) throw error;
                    return result;
                }
            };
        });
        await session.page.reload();
        const { name } = await log_in({ session });
        await open_1v1(session.page);
        await session.page.locator("#play-for-usdc").waitFor();
        return { ...session, wallet, rules, name };
    }

    const confirm = page => page.click(".swal2-confirm");
    const enter_amount = async (page, amount) =>
    {
        await page.fill("#pot-amount", String(amount));
        await confirm(page);
    };

    /** Creates a game, and returns its link once the deposit is confirmed. */
    async function host_game({ page }, amount, listed = false)
    {
        await page.click("#play-for-usdc");
        if (listed) await page.check("#pot-listed");
        await enter_amount(page, amount);
        await page.getByText("Your deposit is confirmed.").waitFor({ timeout: 40_000 });
        const link = await page.locator(".swal2-input").inputValue();
        assert.match(link, /#pot=0x[0-9a-f]{64}$/);
        return link;
    }

    async function follow({ page }, link)
    {
        await page.goto(link);
        await page.reload();
        await page.locator("#pot-amount").waitFor();
    }

    async function assert_playing(...players)
    {
        for (const { page, name } of players)
        {
            await page.getByText("Match found!").waitFor({ timeout: 40_000 });
            await page.waitForTimeout(1_000);
            await spawn(page, name);
            assert.match(page.url(), /ranked=true&rated=true&pot=0x[0-9a-f]{64}$/);
        }
    }

    it("uses the functions of the contract", () =>
    {
        const source = readFileSync(new URL("../views/ts/pots/escrow.ts", import.meta.url), "utf8");
        const used = [...source.matchAll(/^    "(\w+\(.*?\))": "([0-9a-f]{8})"/gm)];
        assert.equal(used.length, 11);
        const contracts = ["PotEscrow", "MockUSDC"].map(name => new Interface(artifact(name).abi));
        for (const [, signature, selector] of used)
        {
            const known = contracts.map(contract => contract.getFunction(signature)).find(Boolean);
            assert.equal(known?.selector, "0x" + selector, signature);
        }
    });

    it("shows what is missing before anybody can pay", { timeout: 60_000 }, async () =>
    {
        const guest = await open({ wallet: null });
        await open_1v1(guest.page);
        await guest.page.getByText("Needs a linked wallet").waitFor();
        await guest.page.click("#play-for-usdc");
        await guest.page.getByText("Connect a wallet to play for USDC.").waitFor();
        await guest.context.close();

        const { page, rules, wallet, context, log } = await player(3);
        // Nothing was deposited, so there is nothing to claim.
        await page.click("#claim");
        await page.getByText("Nothing to claim").waitFor();
        await confirm(page);

        await page.click("#play-for-usdc");
        for (const wrong of ["", "0.5", "101", "1.0000001", "-3", "2e1", "abc"])
        {
            await enter_amount(page, wrong);
            await page.getByText("Enter an amount from 1 to 100 USDC.").waitFor();
        }
        await enter_amount(page, 5);
        await page.getByText("Your wallet has 3 USDC, which is not enough.").waitFor();
        await confirm(page);

        rules.account = Wallet.createRandom().address;
        await page.click("#play-for-usdc");
        await enter_amount(page, 2);
        await page.getByText("the address linked to your account").waitFor();
        await confirm(page);
        rules.account = wallet.address;

        rules.reject = "eth_sendTransaction";
        await page.click("#play-for-usdc");
        await enter_amount(page, 2);
        await page.getByText("You cancelled the request in your wallet.").waitFor();
        await confirm(page);
        assert.equal(rules.sent.length, 0);

        await (await escrow.pause()).wait();
        await eventually(async () => (await (await fetch(`${SERVER}/pots/config`)).json()).escrow?.paused, "the pause was not noticed");
        await page.click("#play-for-usdc");
        await page.getByText("Games for USDC are paused right now.").waitFor();
        await (await escrow.unpause()).wait();
        await eventually(async () => !(await (await fetch(`${SERVER}/pots/config`)).json()).escrow?.paused, "the end of the pause was not noticed");
        assert.deepEqual(log.errors, []);
        await context.close();
    });

    it("returns the deposit of a cancelled game", { timeout: 120_000 }, async () =>
    {
        const host = await player(10);
        await host_game(host, 2.5, true);
        assert.equal(await held(host.wallet), 7.5);

        const guest = await open({ wallet: null });
        await open_1v1(guest.page);
        const entry = guest.page.locator(".pot-entry", { hasText: host.name });
        await entry.waitFor();
        assert.match(await entry.innerText(), /1500 ELO\s+2\.5 USDC\s+Join/);

        // A rejected cancellation keeps the game open.
        host.rules.reject = "eth_sendTransaction";
        await host.page.click(".swal2-cancel");
        await host.page.getByText("You cancelled the request in your wallet.").waitFor();
        await host.page.waitForTimeout(1_000);
        await host.page.getByText("You cancelled the request in your wallet.").waitFor();
        await confirm(host.page);
        await host.page.getByText("Waiting for an opponent").waitFor();

        host.rules.reject = null;
        await host.page.click(".swal2-cancel");
        await host.page.getByText("Your deposit is back in your wallet.").waitFor();
        assert.equal(await held(host.wallet), 10);
        await entry.waitFor({ state: "detached", timeout: 30_000 });
        assert.deepEqual([...host.log.errors, ...guest.log.errors], []);
        for (const { context } of [host, guest]) await context.close();
    });

    it("pays two wallets with unequal deposits", { timeout: 300_000 }, async () =>
    {
        const [host, opponent] = [await player(20), await player(20)];
        const link = await host_game(host, 4);
        const id = link.split("=")[1];
        const fees = await held(collector);

        // Reloading returns to the waiting game.
        await host.page.reload();
        await host.page.getByText("Your deposit is confirmed.").waitFor();

        // Declining at the last moment frees the seat.
        await follow(opponent, link);
        await opponent.page.getByText(`${host.name} (${START_ELO} ELO) has deposited 4 USDC.`).waitFor();
        await enter_amount(opponent.page, 10);
        const risk = "You risk 4 USDC. If you win, you gain 3.92 USDC. If you lose, you lose 4 USDC. You can claim the other 6 USDC of your deposit at once.";
        await opponent.page.getByText(risk).waitFor();
        opponent.rules.reject = "eth_sendTransaction";
        await confirm(opponent.page);
        await opponent.page.getByText("You cancelled the request in your wallet.").waitFor();
        await confirm(opponent.page);
        opponent.rules.reject = null;
        const late = await open({ wallet: null });
        const seen = await late.page.evaluate(url => fetch(url).then(response => response.json()), `${SERVER}/pots/${id}`);
        assert.equal(seen.seat_taken, false);
        assert.equal(seen.signature, null);
        assert.equal(seen.game_id, null);
        await late.context.close();

        await follow(opponent, link);
        await enter_amount(opponent.page, 10);
        await opponent.page.getByText(risk).waitFor();
        await confirm(opponent.page);
        await assert_playing(host, opponent);
        assert.deepEqual([await held(host.wallet), await held(opponent.wallet)], [16, 10]);
        assert.deepEqual([await claimable(host.wallet), await claimable(opponent.wallet)], [0, 6]);
        // Only the deposit was approved.
        assert.equal(await usdc.allowance(opponent.wallet.address, await escrow.getAddress()), 0n);

        // The opponent claims the rest during the game and never returns.
        await opponent.page.goto(CLIENT + "/#");
        await opponent.page.reload();
        await opponent.page.locator("#enter").waitFor();
        await open_1v1(opponent.page);
        await opponent.page.getByText("Balance: 6 USDC").waitFor();
        await opponent.page.locator(".pot-entry", { hasText: "Your game" }).getByText("Return").waitFor();
        await opponent.page.click("#claim");
        await opponent.page.getByText("6 USDC is in your wallet.").waitFor();
        assert.equal(await held(opponent.wallet), 16);

        await host.page.getByText("You won 3.92 USDC. You can claim it together with your own 4 USDC.").waitFor({ timeout: 150_000 });
        await confirm(host.page);
        await host.page.getByText("7.92 USDC is in your wallet.").waitFor();
        assert.deepEqual([await held(host.wallet), await claimable(host.wallet)], [23.92, 0]);
        assert.equal(Math.round((await held(collector) - fees) * 1e6), 80_000);
        assert.equal(await claimable(opponent.wallet), 0);
        assert.deepEqual([...host.log.errors, ...opponent.log.errors], []);
        for (const { context } of [host, opponent]) await context.close();
    });

    it("lets the winner send the result when the service cannot", { timeout: 300_000 }, async () =>
    {
        const [host, opponent] = [await player(5), await player(5)];
        const link = await host_game(host, 5);
        await follow(opponent, link);
        await enter_amount(opponent.page, 5);
        await opponent.page.getByText("You risk 5 USDC.").waitFor();
        await confirm(opponent.page);
        await assert_playing(host, opponent);

        await set_eth(gas.address, "0");
        await opponent.context.close();
        await host.page.getByText("The result is signed").waitFor({ timeout: 200_000 });
        await confirm(host.page);
        await host.page.getByText("9.9 USDC is in your wallet.").waitFor({ timeout: 30_000 });
        assert.equal(await held(host.wallet), 9.9);
        await eventually(async () => (await (await fetch(`${SERVER}/pots/${link.split("=")[1]}`)).json()).status === "settled", "the server missed the result", 60_000);
        assert.deepEqual(host.log.errors, []);
        await host.context.close();
    });
});

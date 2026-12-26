// Runs the service against PotEscrow on a throwaway local chain.
import assert from "node:assert/strict";
import { spawn, type ChildProcess } from "node:child_process";
import { readFileSync } from "node:fs";
import type { Server } from "node:http";
import { connect, createServer, type AddressInfo } from "node:net";
import { networkInterfaces } from "node:os";
import { after, before, describe, it } from "node:test";
import {
    createPublicClient, createTestClient, createWalletClient, http, keccak256, maxUint256, parseEther, toHex, zeroAddress,
    type Abi, type Address, type Hex, type PrivateKeyAccount
} from "viem";
import { generatePrivateKey, privateKeyToAccount } from "viem/accounts";
import { foundry } from "viem/chains";
import { signResult } from "../../contracts/ts/signatures.js";
import { read_config } from "./config.js";
import { Escrow } from "./escrow.js";
import { create_api } from "./server.js";

const DEPOSIT = 10_000_000n;
const SECRET = "s".repeat(32);

function artifact(file: string, name: string): { abi: Abi, bytecode: Hex }
{
    const path = new URL(`../../../../contracts/out/${file}/${name}.json`, import.meta.url);
    const { abi, bytecode } = JSON.parse(readFileSync(path, "utf8"));
    return { abi, bytecode: bytecode.object };
}
const USDC = artifact("MockUSDC.sol", "MockUSDC");
const ESCROW = artifact("PotEscrow.sol", "PotEscrow");

function free_port(): Promise<number>
{
    return new Promise((resolve, reject) =>
    {
        const server = createServer().on("error", reject).listen(0, "127.0.0.1", () =>
        {
            const { port } = server.address() as AddressInfo;
            server.close(() => resolve(port));
        });
    });
}

describe("signing service", { timeout: 60_000 }, () =>
{
    // New keys on every run, so no key is ever stored.
    const keys = { signer: generatePrivateKey(), gas: generatePrivateKey(), poor: generatePrivateKey() };
    const [deployer, alice, bob, fees] = Array.from({ length: 4 }, () => privateKeyToAccount(generatePrivateKey()));
    const chains: ChildProcess[] = [];
    const apis: Server[] = [];
    let rpc_url: string;
    let transport: ReturnType<typeof http>;
    let client: ReturnType<typeof make_client>;
    let chain: ReturnType<typeof make_test_client>;
    let usdc: Address;
    let escrow: Address;
    let url: string;

    const make_client = () => createPublicClient({ chain: foundry, transport, pollingInterval: 50, cacheTime: 0 });
    const make_test_client = () => createTestClient({ chain: foundry, mode: "anvil", transport });
    const wallet = (account: PrivateKeyAccount) => createWalletClient({ account, chain: foundry, transport });

    async function start_chain(chain_id: number): Promise<string>
    {
        const port = await free_port();
        const anvil = spawn("anvil", ["--host", "127.0.0.1", "--port", String(port), "--chain-id", String(chain_id), "--silent"], { stdio: "inherit" });
        chains.push(anvil);
        const address = `http://127.0.0.1:${port}`;
        const probe = createPublicClient({ transport: http(address, { retryCount: 0 }) });
        for (let i = 0; i < 100; i++)
        {
            if (await probe.getChainId().catch(() => null) === chain_id) return address;
            await new Promise(resolve => setTimeout(resolve, 100));
        }
        throw new Error("anvil did not start. Is Foundry installed?");
    }

    const config = (changes: Record<string, string> = {}) => read_config(
    {
        RPC_URL: rpc_url, ESCROW_ADDRESS: escrow, SIGNER_PRIVATE_KEY: keys.signer, GAS_PRIVATE_KEY: keys.gas, SHARED_SECRET: SECRET, ...changes
    });

    /** Starts the API and returns its address. */
    async function serve(changes: Record<string, string> = {}, receipt_timeout?: number): Promise<string>
    {
        const api = create_api(await Escrow.connect(config(changes), receipt_timeout), SECRET);
        apis.push(api);
        await new Promise<void>(resolve => api.listen(0, "127.0.0.1", resolve));
        return `http://127.0.0.1:${(api.address() as AddressInfo).port}`;
    }

    /** Keeps new transactions waiting until the action is done. */
    async function without_mining<T>(action: () => Promise<T>): Promise<T>
    {
        await chain.setAutomine(false);
        try { return await action(); }
        finally { await chain.setAutomine(true); }
    }

    async function call(method: string, path: string, body?: unknown, { base = url, secret = SECRET } = {}): Promise<{ status: number, body: any }>
    {
        const response = await fetch(base + path,
        {
            method,
            headers: { Authorization: `Bearer ${secret}`, "Content-Type": "application/json" },
            body: body === undefined ? undefined : typeof body === "string" ? body : JSON.stringify(body)
        });
        return { status: response.status, body: await response.json() };
    }

    async function send(account: PrivateKeyAccount, address: Address, abi: Abi, functionName: string, args: unknown[])
    {
        const { request } = await client.simulateContract({ account, address, abi, functionName, args });
        return client.waitForTransactionReceipt({ hash: await wallet(account).writeContract(request) });
    }

    const read = (address: Address, abi: Abi, functionName: string, args: unknown[] = []) =>
        client.readContract({ address, abi, functionName, args }) as Promise<any>;

    async function take_seat(player: PrivateKeyAccount, id: Hex, seat: 1 | 2, elo: number)
    {
        // In lowercase, as the game server stores it.
        const { status, body } = await call("POST", "/ticket", { id, player: player.address.toLowerCase(), seat, elo });
        assert.equal(status, 200);
        assert.ok(Math.abs(body.expires_at - Date.now() / 1000 - 300) < 10);
        await send(player, escrow, ESCROW.abi, seat === 1 ? "createMatch" : "joinMatch", [id, DEPOSIT, elo, body.expires_at, body.signature]);
    }

    let matches = 0;
    const new_id = () => keccak256(toHex(`match ${++matches}`));

    /** Alice is rated 100 above Bob, so she risks 10 USDC and he risks 1.990407. */
    async function start_match(): Promise<Hex>
    {
        const id = new_id();
        await take_seat(alice, id, 1, 1_100);
        await take_seat(bob, id, 2, 1_000);
        return id;
    }

    before(async () =>
    {
        rpc_url = await start_chain(foundry.id);
        transport = http(rpc_url);
        client = make_client();
        chain = make_test_client();
        for (const { address } of [deployer, alice, bob, privateKeyToAccount(keys.gas)])
            await chain.setBalance({ address, value: parseEther("10") });

        const deploy = async ({ abi, bytecode }: { abi: Abi, bytecode: Hex }, args: unknown[]) =>
        {
            const hash = await wallet(deployer).deployContract({ abi, bytecode, args });
            return (await client.waitForTransactionReceipt({ hash })).contractAddress!;
        };
        usdc = await deploy(USDC, []);
        escrow = await deploy(ESCROW, [usdc, deployer.address, privateKeyToAccount(keys.signer).address, fees.address]);
        for (const player of [alice, bob])
        {
            await send(deployer, usdc, USDC.abi, "mint", [player.address, 100n * DEPOSIT]);
            await send(player, usdc, USDC.abi, "approve", [escrow, maxUint256]);
        }
        url = await serve();
    });

    after(() =>
    {
        for (const api of apis)
        {
            api.close();
            api.closeAllConnections(); // Idle ones would keep the test open.
        }
        for (const anvil of chains) anvil.kill();
    });

    it("reports what the contract accepts", async () =>
    {
        const { status, body } = await call("GET", "/status");
        assert.equal(status, 200);
        assert.deepEqual(body, { chain_id: foundry.id, escrow: escrow.toLowerCase(), usdc: usdc.toLowerCase(), min_deposit: "1000000", max_deposit: "100000000", paused: false });
    });

    it("needs the shared secret on every request", async () =>
    {
        for (const [method, path] of [["GET", "/status"], ["GET", `/match/${new_id()}`], ["POST", "/ticket"], ["POST", "/result"]])
            assert.equal((await call(method, path, method === "POST" ? {} : undefined, { secret: "wrong" })).status, 401);
        assert.equal((await fetch(url + "/status")).status, 401);
    });

    it("refuses invalid requests", async () =>
    {
        const ticket = { id: new_id(), player: alice.address, seat: 1, elo: 1_500 };
        for (const change of [{ id: "0x12" }, { id: 5 }, { player: "alice" }, { seat: 3 }, { seat: "1" }, { elo: 1500.5 }, { elo: -1 }, { elo: 65_536 }, { elo: "1500" }])
            assert.equal((await call("POST", "/ticket", { ...ticket, ...change })).status, 400, JSON.stringify(change));
        assert.equal((await call("POST", "/result", { id: new_id() })).status, 400, "a missing winner is not a draw");
        assert.equal((await call("POST", "/result", { id: new_id(), winner: "bob" })).status, 400);
        assert.equal((await call("POST", "/ticket", "not JSON")).status, 400);
        assert.equal((await call("POST", "/ticket", { ...ticket, extra: "x".repeat(3_000) })).status, 413);
        assert.equal((await call("GET", "/match/0x12")).status, 400);
        assert.equal((await call("GET", "/other")).status, 404);
    });

    it("shows a match only after 3 confirmations", async () =>
    {
        const id = new_id();
        await chain.mine({ blocks: 3 });
        assert.equal((await call("GET", `/match/${id}`)).body.status, "none");

        await take_seat(alice, id, 1, 1_100);
        await chain.mine({ blocks: 1 });
        assert.equal((await call("GET", `/match/${id}`)).body.status, "none");
        await chain.mine({ blocks: 1 });
        const open = (await call("GET", `/match/${id}`)).body;
        assert.deepEqual([open.status, open.host, open.host_elo, open.host_deposit], ["open", alice.address.toLowerCase(), 1_100, "10000000"]);
        assert.deepEqual([open.opponent, open.refundable_at], [null, 0]);

        await take_seat(bob, id, 2, 1_000);
        await chain.mine({ blocks: 2 });
        const active = (await call("GET", `/match/${id}`)).body;
        assert.deepEqual([active.status, active.opponent, active.host_risk, active.opponent_risk], ["active", bob.address.toLowerCase(), "10000000", "1990407"]);
        assert.ok(active.refundable_at > Date.now() / 1000 + 3_000);
    });

    it("settles once, however often it is asked", async () =>
    {
        const id = await start_match();
        const request = { id, winner: bob.address.toLowerCase() };
        const before = await read(escrow, ESCROW.abi, "balances", [bob.address]);
        const answers = await Promise.all([1, 2, 3].map(() => call("POST", "/result", request)));
        const later = await call("POST", "/result", request);
        for (const { status, body } of [...answers, later])
        {
            assert.equal(status, 200);
            assert.equal(body.state, "settled");
            assert.deepEqual(body, answers[0].body);
        }
        assert.equal(await read(escrow, ESCROW.abi, "balances", [bob.address]) - before, 11_790_407n);
    });

    it("finds a settlement from long ago", async () =>
    {
        const id = await start_match();
        const { body } = await call("POST", "/result", { id, winner: alice.address });
        await chain.mine({ blocks: 2_500 });
        assert.deepEqual((await call("POST", "/result", { id, winner: alice.address })).body, body);
    });

    it("settles draws", async () =>
    {
        const id = await start_match();
        assert.equal((await call("POST", "/result", { id, winner: null })).body.state, "settled");
        assert.equal((await call("POST", "/result", { id, winner: null })).body.state, "settled");
        assert.equal((await call("POST", "/result", { id, winner: alice.address })).status, 409);
    });

    it("settles several matches at the same time", async () =>
    {
        const ids = [await start_match(), await start_match(), await start_match()];
        const answers = await Promise.all(ids.map(id => call("POST", "/result", { id, winner: alice.address })));
        assert.deepEqual(answers.map(({ body }) => body.state), ["settled", "settled", "settled"]);
        assert.equal(new Set(answers.map(({ body }) => body.transaction)).size, 3);
    });

    it("refuses results that conflict with the chain", async () =>
    {
        const settled = await start_match();
        const answers = await Promise.all([alice, bob].map(({ address }) => call("POST", "/result", { id: settled, winner: address })));
        assert.deepEqual(answers.map(({ status }) => status), [200, 409], "two winners at the same time");
        const conflict = await call("POST", "/result", { id: settled, winner: bob.address });
        assert.equal(conflict.status, 409);
        assert.equal(conflict.body.signature, undefined);

        assert.equal((await call("POST", "/result", { id: await start_match(), winner: fees.address })).status, 409, "an outsider");
        assert.equal((await call("POST", "/result", { id: new_id(), winner: null })).status, 409, "an unknown match");
        const open = new_id();
        await take_seat(alice, open, 1, 1_100);
        assert.equal((await call("POST", "/result", { id: open, winner: alice.address })).status, 409, "nobody joined");
        await send(alice, escrow, ESCROW.abi, "cancelMatch", [open]);
        assert.equal((await call("POST", "/result", { id: open, winner: alice.address })).status, 409, "a cancelled match");
    });

    it("gives players a usable signature when it cannot pay", async () =>
    {
        const base = await serve({ GAS_PRIVATE_KEY: keys.poor });
        const id = await start_match();
        const request = { id, winner: alice.address };
        const { status, body } = await call("POST", "/result", request, { base });
        assert.deepEqual([status, body.state, body.transaction], [200, "signed", null]);

        // The winner submits it, and the next try finds that transaction.
        const receipt = await send(alice, escrow, ESCROW.abi, "settle", [id, alice.address, body.signature]);
        const retry = await call("POST", "/result", request, { base });
        assert.deepEqual(retry.body, { state: "settled", signature: body.signature, transaction: receipt.transactionHash });

        const next = await start_match();
        await chain.setBalance({ address: privateKeyToAccount(keys.poor).address, value: parseEther("1") });
        assert.equal((await call("POST", "/result", { id: next, winner: null }, { base })).body.state, "settled");
    });

    it("returns the player's transaction if theirs was first", async () =>
    {
        const id = await start_match();
        const signature = await signResult(privateKeyToAccount(keys.signer), escrow, foundry.id, { id, winner: bob.address });
        const gas = privateKeyToAccount(keys.gas).address;
        const sent = () => client.getTransactionCount({ address: gas, blockTag: "pending" });
        const sent_before = await sent();

        const fee = parseEther("0.000001"); // Pays more, so the chain takes it first.
        const [first, answer] = await without_mining(async () =>
        {
            const answer = call("POST", "/result", { id, winner: bob.address });
            for (let i = 0; i < 100 && await sent() === sent_before; i++) await new Promise(resolve => setTimeout(resolve, 20));
            const first = await wallet(bob).writeContract(
            {
                address: escrow, abi: ESCROW.abi, functionName: "settle", args: [id, bob.address, signature],
                gas: 300_000n, maxFeePerGas: fee, maxPriorityFeePerGas: fee
            });
            await chain.mine({ blocks: 1 });
            return [first, await answer];
        });
        assert.deepEqual(answer.body, { state: "settled", signature, transaction: first });
    });

    it("reports a transaction that is still waiting, and settles it on a later try", async () =>
    {
        const base = await serve({}, 500);
        const id = await start_match();
        const request = { id, winner: bob.address };
        const waiting = await without_mining(() => call("POST", "/result", request, { base }));
        assert.deepEqual([waiting.status, waiting.body.state], [200, "submitted"]);
        await chain.mine({ blocks: 1 });
        const settled = await call("POST", "/result", request, { base });
        assert.deepEqual(settled.body, { ...waiting.body, state: "settled" });
    });

    it("refuses to start with settings that cannot work", async () =>
    {
        await assert.rejects(Escrow.connect(config({ SIGNER_PRIVATE_KEY: generatePrivateKey() })), /expects signatures from/);
        await assert.rejects(Escrow.connect(config({ ESCROW_ADDRESS: usdc })), /not a PotEscrow/);
        const mainnet = await start_chain(8_453);
        await assert.rejects(Escrow.connect(config({ RPC_URL: mainnet })), /chain 8453, not Base Sepolia/);
    });

    it("runs as a process that only this machine can reach, and never prints a key", async () =>
    {
        const port = String(await free_port());
        const run = (changes: Record<string, string>) =>
        {
            const env = { PATH: process.env.PATH, RPC_URL: rpc_url, ESCROW_ADDRESS: escrow, SIGNER_PRIVATE_KEY: keys.signer, GAS_PRIVATE_KEY: keys.gas, SHARED_SECRET: SECRET, PORT: port, ...changes };
            const child = spawn(process.execPath, [new URL("main.js", import.meta.url).pathname], { env });
            chains.push(child);
            const seen = { output: "" };
            for (const stream of [child.stdout, child.stderr]) stream.on("data", data => { seen.output += data; });
            return { child, seen };
        };
        const { child, seen } = run({});
        for (let i = 0; i < 100 && !seen.output.includes("Signing for"); i++) await new Promise(resolve => setTimeout(resolve, 100));
        assert.equal((await call("GET", "/status", undefined, { base: `http://127.0.0.1:${port}` })).status, 200);
        const outside = Object.values(networkInterfaces()).flat().find(entry => entry!.family === "IPv4" && !entry!.internal);
        if (outside)
        {
            const socket = connect(Number(port), outside.address);
            const reached = await new Promise(resolve =>
            {
                socket.on("connect", () => resolve(true)).on("error", () => resolve(false));
                socket.setTimeout(1_000, () => resolve(false)); // A firewall may answer nothing.
            });
            socket.destroy();
            assert.equal(reached, false);
        }

        const failed = run({ SIGNER_PRIVATE_KEY: keys.poor });
        assert.equal(await new Promise(resolve => failed.child.on("exit", resolve)), 1);
        assert.match(failed.seen.output, /Could not start: The contract expects/);
        for (const key of [...Object.values(keys), SECRET])
            assert.ok(!(seen.output + failed.seen.output).includes(key.replace("0x", "")));
        child.kill();
    });

    it("answers 503 while the chain is unavailable, but still signs tickets", async () =>
    {
        const id = await start_match();
        chains[0].kill();
        await new Promise(resolve => chains[0].on("exit", resolve));
        assert.equal((await call("GET", "/status")).status, 503);
        assert.equal((await call("GET", `/match/${id}`)).status, 503);
        const result = await call("POST", "/result", { id, winner: null });
        assert.deepEqual([result.status, result.body.signature], [503, undefined]);
        assert.equal((await call("POST", "/ticket", { id, player: zeroAddress, seat: 1, elo: 0 })).status, 200);
    });
});

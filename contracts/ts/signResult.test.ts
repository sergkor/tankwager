// Proves that MatchEscrow accepts signatures from signResult.ts, on a throwaway local chain.
import assert from "node:assert/strict";
import { spawn, type ChildProcess } from "node:child_process";
import { readFileSync } from "node:fs";
import { createServer, type AddressInfo } from "node:net";
import { after, before, describe, it } from "node:test";
import {
    createPublicClient, createTestClient, createWalletClient, hashTypedData, http, keccak256, maxUint256, parseEther,
    parseEventLogs, toHex, type Abi, type Address, type Hex, type PrivateKeyAccount,
} from "viem";
import { generatePrivateKey, privateKeyToAccount } from "viem/accounts";
import { foundry } from "viem/chains";
import { resultTypedData, signResult } from "./signResult.js";

const STAKE = 10_000_000n;

function artifact(file: string, name: string): { abi: Abi, bytecode: Hex }
{
    const { abi, bytecode } = JSON.parse(readFileSync(new URL(`../out/${file}/${name}.json`, import.meta.url), "utf8"));
    return { abi, bytecode: bytecode.object };
}
const USDC = artifact("MockUSDC.sol", "MockUSDC");
const ESCROW = artifact("MatchEscrow.sol", "MatchEscrow");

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

describe("signResult", () =>
{
    // New keys on every run, so no key is ever stored.
    const [deployer, signer, alice, bob, fees] = Array.from({ length: 5 }, () => privateKeyToAccount(generatePrivateKey()));
    let anvil: ChildProcess;
    let transport: ReturnType<typeof http>;
    let client: ReturnType<typeof make_client>;
    let usdc: Address;
    let escrow: Address;
    let chain_id: number;

    const make_client = () => createPublicClient({ chain: foundry, transport, pollingInterval: 50 });
    const wallet = (account: PrivateKeyAccount) => createWalletClient({ account, chain: foundry, transport });

    async function deploy({ abi, bytecode }: { abi: Abi, bytecode: Hex }, args: unknown[]): Promise<Address>
    {
        const hash = await wallet(deployer).deployContract({ abi, bytecode, args });
        const receipt = await client.waitForTransactionReceipt({ hash });
        assert.equal(receipt.status, "success");
        return receipt.contractAddress!;
    }

    async function send(account: PrivateKeyAccount, address: Address, abi: Abi, functionName: string, args: unknown[])
    {
        const { request } = await client.simulateContract({ account, address, abi, functionName, args });
        return client.waitForTransactionReceipt({ hash: await wallet(account).writeContract(request) });
    }

    const balance = (address: Address) =>
        client.readContract({ address: usdc, abi: USDC.abi, functionName: "balanceOf", args: [address] }) as Promise<bigint>;

    async function start_match(name: string): Promise<Hex>
    {
        const id = keccak256(toHex(name));
        await send(alice, escrow, ESCROW.abi, "createMatch", [id, STAKE]);
        await send(bob, escrow, ESCROW.abi, "joinMatch", [id]);
        return id;
    }

    before(async () =>
    {
        const port = await free_port();
        anvil = spawn("anvil", ["--host", "127.0.0.1", "--port", String(port), "--silent"], { stdio: "ignore" });
        const failed = new Promise<never>((_, reject) => anvil.once("error", reject));
        transport = http(`http://127.0.0.1:${port}`, { retryCount: 0 });
        client = make_client();

        const ready = async () =>
        {
            for (let i = 0; i < 100; i++)
            {
                try { return await client.getChainId(); }
                catch { await new Promise(resolve => setTimeout(resolve, 100)); }
            }
            throw new Error("anvil did not start");
        };
        chain_id = await Promise.race([ready(), failed]);

        const test = createTestClient({ chain: foundry, mode: "anvil", transport });
        for (const { address } of [deployer, alice, bob]) await test.setBalance({ address, value: parseEther("10") });

        usdc = await deploy(USDC, []);
        escrow = await deploy(ESCROW, [usdc, deployer.address, signer.address, fees.address]);
        for (const player of [alice, bob])
        {
            await send(deployer, usdc, USDC.abi, "mint", [player.address, 10n * STAKE]);
            await send(player, usdc, USDC.abi, "approve", [escrow, maxUint256]);
        }
    });

    after(() => { anvil?.kill(); });

    it("hashes the same typed data as the contract", async () =>
    {
        const id = keccak256(toHex("hash"));
        for (const winner of [alice.address, null])
        {
            const data = resultTypedData(escrow, chain_id, { id, winner });
            const on_chain = await client.readContract({
                address: escrow, abi: ESCROW.abi, functionName: "hashResult", args: [id, data.message.winner],
            });
            assert.equal(hashTypedData(data), on_chain);
        }
    });

    it("settles a win", async () =>
    {
        const id = await start_match("win");
        const before = await balance(bob.address);
        const signature = await signResult(signer, escrow, chain_id, { id, winner: bob.address });
        const receipt = await send(alice, escrow, ESCROW.abi, "settle", [id, bob.address, signature]);

        assert.equal(await balance(bob.address) - before, 19_600_000n);
        assert.equal(await balance(fees.address), 400_000n);
        const events = parseEventLogs({ abi: ESCROW.abi, logs: receipt.logs }) as unknown as { eventName: string }[];
        assert.ok(events.some(event => event.eventName === "MatchSettled"));
    });

    it("settles a draw", async () =>
    {
        const before = await balance(alice.address);
        const id = await start_match("draw");
        const signature = await signResult(signer, escrow, chain_id, { id, winner: null });
        await send(bob, escrow, ESCROW.abi, "settle", [id, resultTypedData(escrow, chain_id, { id, winner: null }).message.winner, signature]);
        assert.equal(await balance(alice.address), before);
    });

    it("is rejected for another chain, contract or signer", async () =>
    {
        const id = await start_match("rejected");
        const result = { id, winner: bob.address };
        const signatures = [
            await signResult(signer, escrow, 8453, result),
            await signResult(signer, usdc, chain_id, result),
            await signResult(alice, escrow, chain_id, result),
        ];
        for (const signature of signatures)
            await assert.rejects(send(alice, escrow, ESCROW.abi, "settle", [id, bob.address, signature]), /InvalidSignature/);
    });
});

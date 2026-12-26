// Proves that PotEscrow accepts signatures from signatures.ts, and recalculates its odds, on a throwaway local chain.
import assert from "node:assert/strict";
import { spawn, type ChildProcess } from "node:child_process";
import { readFileSync } from "node:fs";
import { createServer, type AddressInfo } from "node:net";
import { after, before, describe, it } from "node:test";
import {
    createPublicClient, createTestClient, createWalletClient, hashTypedData, http, keccak256, maxUint256, parseEther,
    parseEventLogs, toHex, zeroAddress, type Abi, type Address, type Hex, type PrivateKeyAccount,
} from "viem";
import { generatePrivateKey, privateKeyToAccount } from "viem/accounts";
import { foundry } from "viem/chains";
import { HOST_SEAT, OPPONENT_SEAT, resultTypedData, signResult, signTicket, ticketTypedData, type Ticket } from "./signatures.js";

const DEPOSIT = 10_000_000n;

function artifact(file: string, name: string): { abi: Abi, bytecode: Hex }
{
    const { abi, bytecode } = JSON.parse(readFileSync(new URL(`../out/${file}/${name}.json`, import.meta.url), "utf8"));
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

describe("signatures", () =>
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

    const claimable = (address: Address) =>
        client.readContract({ address: escrow, abi: ESCROW.abi, functionName: "balances", args: [address] }) as Promise<bigint>;

    /** The arguments of `createMatch` and `joinMatch`, with a ticket that is valid for 5 minutes of chain time. */
    async function seat_args(player: Address, id: Hex, seat: Ticket["seat"], elo: number, deposit = DEPOSIT)
    {
        const expiresAt = Number((await client.getBlock()).timestamp) + 300;
        const signature = await signTicket(signer, escrow, chain_id, { id, player, seat, elo, expiresAt });
        return [id, deposit, elo, expiresAt, signature];
    }

    /** Alice is rated 100 above Bob, as in the example in the README. */
    async function start_match(name: string): Promise<Hex>
    {
        const id = keccak256(toHex(name));
        await send(alice, escrow, ESCROW.abi, "createMatch", await seat_args(alice.address, id, HOST_SEAT, 1_100));
        await send(bob, escrow, ESCROW.abi, "joinMatch", await seat_args(bob.address, id, OPPONENT_SEAT, 1_000));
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
            await send(deployer, usdc, USDC.abi, "mint", [player.address, 10n * DEPOSIT]);
            await send(player, usdc, USDC.abi, "approve", [escrow, maxUint256]);
        }
    });

    after(() => { anvil?.kill(); });

    it("hashes the same typed data as the contract", async () =>
    {
        const id = keccak256(toHex("hash"));
        const hash_of = (functionName: string, args: unknown[]) =>
            client.readContract({ address: escrow, abi: ESCROW.abi, functionName, args });

        for (const winner of [alice.address, null])
        {
            const data = resultTypedData(escrow, chain_id, { id, winner });
            assert.equal(hashTypedData(data), await hash_of("hashResult", [id, data.message.winner]));
        }
        const ticket: Ticket = { id, player: alice.address, seat: HOST_SEAT, elo: 1_234, expiresAt: 1_800_000_000 };
        assert.equal(hashTypedData(ticketTypedData(escrow, chain_id, ticket)),
            await hash_of("hashTicket", [id, alice.address, HOST_SEAT, 1_234, 1_800_000_000]));
    });

    it("pays a win into the balances, and both players claim", async () =>
    {
        const before = { alice: await balance(alice.address), bob: await balance(bob.address) };
        const id = await start_match("win");
        assert.equal(await claimable(bob.address), 8_009_593n);
        const signature = await signResult(signer, escrow, chain_id, { id, winner: alice.address });
        const receipt = await send(bob, escrow, ESCROW.abi, "settle", [id, alice.address, signature]);
        const events = parseEventLogs({ abi: ESCROW.abi, logs: receipt.logs }) as unknown as { eventName: string }[];
        assert.ok(events.some(event => event.eventName === "MatchSettled"));

        await send(alice, escrow, ESCROW.abi, "claim", []);
        await send(bob, escrow, ESCROW.abi, "claim", []);
        assert.equal(await balance(alice.address) - before.alice, 1_950_599n);
        assert.equal(await balance(bob.address) - before.bob, -1_990_407n);
        assert.equal(await balance(fees.address), 39_808n);
        assert.equal(await balance(escrow), 0n);
    });

    it("settles a draw", async () =>
    {
        const before = await balance(alice.address);
        const id = await start_match("draw");
        const signature = await signResult(signer, escrow, chain_id, { id, winner: null });
        await send(bob, escrow, ESCROW.abi, "settle", [id, zeroAddress, signature]);
        await send(alice, escrow, ESCROW.abi, "claim", []);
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

    it("uses the odds of a first-to-6 match, capped at 90%", async () =>
    {
        /** Chance in basis points to win 6 rounds before the opponent does, `gap` rating points above them. */
        const match_chance = (gap: number) =>
        {
            const round = 1 / (1 + 10 ** (-gap / 400));
            let chance = 0;
            let combinations = 1; // Ways to arrange the rounds lost before the last win: C(5 + lost, lost).
            for (let lost = 0; lost < 6; lost++)
            {
                chance += combinations * round ** 6 * (1 - round) ** lost;
                combinations = combinations * (6 + lost) / (lost + 1);
            }
            return chance * 10_000;
        };

        const gaps = Array.from({ length: 201 }, (_, gap) => gap);
        const chances = await Promise.all(gaps.map(gap =>
            client.readContract({ address: escrow, abi: ESCROW.abi, functionName: "winChance", args: [1_000 + gap, 1_000] })));
        for (const gap of gaps)
        {
            const expected = Math.min(9_000, match_chance(gap));
            const chance = Number(chances[gap]);
            if (gap % 10 === 0) assert.equal(chance, Math.round(expected), `gap ${gap}`);
            else assert.ok(Math.abs(chance - expected) < 5, `gap ${gap}: ${chance} is not close to ${expected}`);
        }
    });
});

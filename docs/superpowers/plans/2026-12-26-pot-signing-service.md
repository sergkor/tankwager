# Signing Service Implementation Plan (part 3a)

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build `settler/`, the service that holds the keys, signs tickets and results for `PotEscrow`, and submits the results.

**Architecture:** `config.ts` reads the settings, `escrow.ts` does all signing and chain access, and `server.ts` is a thin HTTP layer over it. The service stores nothing: it reads the chain before every result, so a repeated request is safe. It reuses the signing helpers in `contracts/ts/signatures.ts`.

**Tech Stack:** Node.js 18 or newer, TypeScript 5.9, viem 2.58.15, `node:http` and `node:test`; Foundry's `anvil` for the tests.

**Spec:** `docs/superpowers/specs/2026-12-25-optional-wallet-usdc-pots-design.md`, section "Signing service: `settler/`". This is the first third of part 3 of its build order.

**State of the code below:** all of it was compiled and tested in a scratch copy before this plan was written. If something fails, first suspect a copying mistake or a different tool version.

## Global Constraints

- Listens on `127.0.0.1` only. Every request needs `Authorization: Bearer <SHARED_SECRET>`.
- Two different keys: one signs, the other pays gas. Keys and the secret come only from the environment and never appear in logs, answers or errors.
- Refuses every chain except Base Sepolia (84532) and local test chains (31337).
- Tickets last 5 minutes. Match states are as of 3 confirmations, where a transaction's own block is the first.
- `/result` reads the chain before it signs or submits anything.
- Only runtime dependency: `viem` 2.58.15, the version `contracts/` uses.
- Addresses in answers are lowercase, because the game server stores wallets that way. Amounts are strings.
- No task needs a real key or a public network. Never read or commit `settler/.env`.
- TypeScript style: snake_case members, braces on their own line.
- Work on `gh-pages`, commit locally, do not push. Commit trailers name the model that wrote the commit.

## How part 3 is divided

Part 3 covers three separate subsystems, so each gets its own plan:

| Plan | Contents | Depends on |
|---|---|---|
| **3a (this one)** | Signing service | `PotEscrow` |
| **3b** | Game server: pot invitations, `POT_MATCHES`, game rules for pots, result retries | The API in this plan |
| **3c** | Client screens, browser tests with two wallets, deployment guide | 3b |

Players see nothing new until 3c. With pots not configured, 3b must leave the live game unchanged.

The final review of part 1 found places where today's code conflicts with the pot rules. These decisions settle them for 3b and 3c:

| Conflict | Decision |
|---|---|
| Invitations live in memory only, but a pot invitation holds money until the host cancels | Pot invitations live in `POT_MATCHES`. Memory holds only who is waiting. Free invitations stay as they are |
| An accepted invitation is taken at once, but a pot seat waits for a deposit | A pot invitation has a "held" state, with the player and an end time, stored in `POT_MATCHES`. No chain or database call runs under the game lock |
| An empty 1v1 is deleted after 30 seconds, and a player alone wins after about 70 | Pot games get their own rules: a draw if somebody never connects within 3 minutes, 60 seconds to return after the start, a draw if both are gone for 60 seconds, and 20 minutes at most |
| A game that ends must report exactly one result | The result is written to `POT_MATCHES` once, before the game closes and before `/result` is called |
| The client learns from the address (`rated=false`) whether a game is ranked | For pots, the server tells the client the kind of game. The address is never trusted |

## Decisions beyond the spec

| Decision | Reason |
|---|---|
| `GET /status` returns the chain, addresses, deposit limits and whether the contract is paused | The game server needs it to enable pots and to tell the client what to use |
| `/result` answers `signed` or `submitted` when the transaction is not final | The game server can store the signature for the winner, and knows to ask again |
| The service stops at startup if the key does not match the contract's signer | Otherwise every ticket would fail only once a player pays |

## File Structure

| File | Task | Responsibility |
|---|---|---|
| `settler/package.json`, `tsconfig.json`, `.gitignore`, `.env.example` | 1 | Package and settings template |
| `settler/src/config.ts`, `config.test.ts` | 1 | Reading and checking settings |
| `settler/src/escrow.ts` | 2 | Signing, reading matches, submitting results |
| `settler/src/server.ts`, `main.ts` | 2 | HTTP API and startup |
| `settler/src/settler.test.ts` | 2 | Everything against the real contract on a local chain |
| `settler/README.md`, `contracts/README.md`, `README.md` | 3 | Guide and links |

Commands run in `settler/` unless they start with `cd`.

---

### Task 1: Package and settings

**Files:**
- Create: `settler/package.json`, `settler/tsconfig.json`, `settler/.gitignore`, `settler/.env.example`, `settler/src/config.ts`, `settler/package-lock.json` (by npm)
- Test: `settler/src/config.test.ts`

**Interfaces:**
- Consumes: nothing.
- Produces: `read_config(env: Record<string, string | undefined>): Config`, where `Config` has `rpc_url`, `escrow`, `signer`, `gas`, `secret` and `port`.

- [ ] **Step 1: Create `settler/package.json`:**

````json
{
  "name": "tankwager-settler",
  "private": true,
  "type": "module",
  "engines": {
    "node": ">=18"
  },
  "scripts": {
    "build": "tsc",
    "start": "node dist/settler/src/main.js",
    "test": "forge build --root ../contracts && tsc && node --test dist/settler/src/config.test.js dist/settler/src/settler.test.js"
  },
  "dependencies": {
    "viem": "2.58.15"
  },
  "devDependencies": {
    "@types/node": "^20.9.0",
    "typescript": "~5.9.0"
  }
}
````

- [ ] **Step 2: Create `settler/tsconfig.json`.** `rootDir` includes `contracts/`, whose signing helpers are compiled into `dist/`. `paths` makes them use this package's viem, because `contracts/node_modules` does not exist on a server.

````json
{
  "compilerOptions": {
    "target": "ES2022",
    "module": "NodeNext",
    "moduleResolution": "NodeNext",
    "strict": true,
    "skipLibCheck": true,
    "types": ["node"],
    "rootDir": "..",
    "outDir": "dist",
    "paths": {
      "viem": ["./node_modules/viem/_types/index.d.ts"]
    }
  },
  "include": ["src"]
}
````

- [ ] **Step 3: Create `settler/.gitignore`.** The last line is needed because the repository ignores lock files.

````text
node_modules/
dist/
.env
!package-lock.json
````

- [ ] **Step 4: Create `settler/.env.example`:**

````sh
# Copy to .env, which is git-ignored. Never commit real keys.
# An RPC address for Base Sepolia that allows eth_getLogs over 200 blocks.
RPC_URL=https://sepolia.base.org
# The PotEscrow address from the deployment.
ESCROW_ADDRESS=0xYourPotEscrowAddress
# Key of the wallet given as SIGNER_ADDRESS in the deployment. It needs no funds.
SIGNER_PRIVATE_KEY=0xYourSignerPrivateKey
# Key of another wallet that pays for submitting results. It needs a little ETH on Base Sepolia.
GAS_PRIVATE_KEY=0xYourGasPrivateKey
# At least 32 characters, for example from: openssl rand -hex 32. The game server needs the same value.
SHARED_SECRET=
PORT=8090
````

- [ ] **Step 5: Install the packages**

Run: `npm install --no-audit --no-fund`
Expected: about 17 packages are added, and `package-lock.json` exists.

- [ ] **Step 6: Write the failing test.** Create `settler/src/config.test.ts`:

````typescript
import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { generatePrivateKey, privateKeyToAccount } from "viem/accounts";
import { read_config } from "./config.js";

describe("settings", () =>
{
    const [signer, gas] = [generatePrivateKey(), generatePrivateKey()];
    const valid = {
        RPC_URL: "http://127.0.0.1:8545",
        ESCROW_ADDRESS: privateKeyToAccount(gas).address,
        SIGNER_PRIVATE_KEY: signer,
        GAS_PRIVATE_KEY: gas,
        SHARED_SECRET: "s".repeat(32)
    };

    it("reads valid settings", () =>
    {
        const config = read_config({ ...valid, SHARED_SECRET: ` ${valid.SHARED_SECRET} ` });
        assert.equal(config.signer.address, privateKeyToAccount(signer).address);
        assert.deepEqual([config.secret, config.port], [valid.SHARED_SECRET, 8090]);
        assert.equal(read_config({ ...valid, PORT: "9000" }).port, 9000);
    });

    it("names the setting that is wrong", () =>
    {
        for (const name of Object.keys(valid))
            for (const missing of [undefined, "", " "]) assert.throws(() => read_config({ ...valid, [name]: missing }), new RegExp(name));
        for (const [name, value] of [["ESCROW_ADDRESS", "0x1"], ["SHARED_SECRET", "short"], ["PORT", "x"], ["PORT", "70000"], ["GAS_PRIVATE_KEY", signer]])
            assert.throws(() => read_config({ ...valid, [name]: value }), new RegExp(name));
    });

    it("never shows a mistyped key", () =>
    {
        for (const key of [signer.slice(0, -1), signer.slice(2), signer + "0"])
            assert.throws(() => read_config({ ...valid, SIGNER_PRIVATE_KEY: key }),
                (error: Error) => /SIGNER_PRIVATE_KEY is not a private key/.test(error.message) && !error.message.includes(key));
    });
});
````

- [ ] **Step 7: Run it and see it fail**

Run: `npx tsc`
Expected: `Cannot find module './config.js'`.

- [ ] **Step 8: Create `settler/src/config.ts`:**

````typescript
import { isAddress, isHex, type Address, type Hex } from "viem";
import { privateKeyToAccount, type PrivateKeyAccount } from "viem/accounts";

export interface Config
{
    rpc_url: string;
    escrow: Address;
    /** Signs tickets and results. */
    signer: PrivateKeyAccount;
    /** Pays for submitting results. */
    gas: PrivateKeyAccount;
    secret: string;
    port: number;
}

/** Reads the settings from the environment. Errors name a setting, but never show its value. */
export function read_config(env: Record<string, string | undefined>): Config
{
    const setting = (name: string): string =>
    {
        const value = env[name]?.trim();
        if (!value) throw new Error(`Set ${name}.`);
        return value;
    };
    const account = (name: string): PrivateKeyAccount =>
    {
        const key = setting(name);
        try
        {
            if (isHex(key)) return privateKeyToAccount(key as Hex);
        }
        catch {} // The library's error could contain the key.
        throw new Error(`${name} is not a private key. It is 0x and 64 hex digits.`);
    };

    const escrow = setting("ESCROW_ADDRESS");
    if (!isAddress(escrow)) throw new Error("ESCROW_ADDRESS is not an address.");
    const signer = account("SIGNER_PRIVATE_KEY");
    const gas = account("GAS_PRIVATE_KEY");
    if (signer.address === gas.address) throw new Error("SIGNER_PRIVATE_KEY and GAS_PRIVATE_KEY must be different.");
    const secret = setting("SHARED_SECRET");
    if (secret.length < 32) throw new Error("SHARED_SECRET needs at least 32 characters.");
    const port = Number(env.PORT?.trim() || 8090);
    if (!Number.isInteger(port) || port < 1 || port > 65_535) throw new Error("PORT is not a port number.");
    return { rpc_url: setting("RPC_URL"), escrow, signer, gas, secret, port };
}
````

- [ ] **Step 9: Run the test**

Run: `npx tsc && node --test dist/settler/src/config.test.js`
Expected: 3 tests pass.

- [ ] **Step 10: Commit**

````bash
cd /Users/skorniychuk/dev/tankwager
git add settler
git commit -m "feat: read the settings of the signing service" -m "Co-Authored-By: <the model that wrote the commit> <noreply@anthropic.com>"
````

---

### Task 2: Tickets, match states and results

**Files:**
- Create: `settler/src/escrow.ts`, `settler/src/server.ts`, `settler/src/main.ts`
- Test: `settler/src/settler.test.ts`

**Interfaces:**
- Consumes: `read_config` from task 1; `signTicket`, `signResult`, `HOST_SEAT` and `OPPONENT_SEAT` from `contracts/ts/signatures.ts`; the compiled contracts in `contracts/out/`.
- Produces, for the game server in 3b:
  - `GET /status` returns `{chain_id, escrow, usdc, min_deposit, max_deposit, paused}`
  - `POST /ticket` with `{id, player, seat, elo}` returns `{expires_at, signature}`
  - `GET /match/<id>` returns `{status, host, host_elo, host_deposit, host_risk, opponent, opponent_elo, opponent_deposit, opponent_risk, refundable_at}`, where `status` is `none`, `open`, `active`, `settled` or `cancelled`
  - `POST /result` with `{id, winner}` returns `{state, signature, transaction}`, where `state` is `signed`, `submitted` or `settled`
  - Errors: `400`, `401`, `404`, `409`, `413` and `503` with `{error}`

- [ ] **Step 1: Write the failing tests.** Create `settler/src/settler.test.ts`:

````typescript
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
````

- [ ] **Step 2: Run them and see them fail**

Run: `npx tsc`
Expected: `Cannot find module './escrow.js'` and `'./server.js'`.

- [ ] **Step 3: Create `settler/src/escrow.ts`:**

````typescript
import {
    createPublicClient, createWalletClient, http, isAddressEqual, parseAbi, zeroAddress,
    type Address, type Hex, type PublicClient
} from "viem";
import { signResult, signTicket, type Ticket } from "../../contracts/ts/signatures.js";
import type { Config } from "./config.js";

/** The parts of contracts/src/PotEscrow.sol that the service uses. */
const ABI = parseAbi([
    "struct Match { address host; uint16 hostElo; uint16 opponentElo; uint40 refundableAt; uint8 status; address opponent; uint64 hostDeposit; uint64 opponentDeposit; uint64 hostRisk; uint64 opponentRisk; }",
    "function getMatch(bytes32 id) view returns (Match)",
    "function settle(bytes32 id, address winner, bytes signature)",
    "function signer() view returns (address)",
    "function usdc() view returns (address)",
    "function minDeposit() view returns (uint256)",
    "function maxDeposit() view returns (uint256)",
    "function paused() view returns (bool)",
    "event MatchSettled(bytes32 indexed id, address indexed winner, uint256 prize, uint256 fee)"
]);

/** Base Sepolia, and local test chains. Real money needs an audit first, so other chains are refused. */
const ALLOWED_CHAINS = [84_532, 31_337];
const TICKET_LIFETIME = 5 * 60;
/** A block counts as its own first confirmation. */
const CONFIRMATIONS = 3n;
/** Blocks per search for a settlement. The public Base Sepolia RPC allows no more. */
const LOG_RANGE = 200n;
/** The longest refund deadline the contract allows, in seconds. */
const MAX_TIMEOUT = 24n * 60n * 60n;

const STATUSES = ["none", "open", "active", "settled", "cancelled"] as const;
export type Status = typeof STATUSES[number];

/** Amounts are strings in units of 0.000001 USDC. Addresses are in lowercase, as the game server stores them. */
export interface MatchState
{
    status: Status;
    host: Address | null;
    host_elo: number;
    host_deposit: string;
    host_risk: string;
    opponent: Address | null;
    opponent_elo: number;
    opponent_deposit: string;
    opponent_risk: string;
    /** Unix time in seconds, or 0 while nobody has joined. */
    refundable_at: number;
}

export interface EscrowStatus
{
    chain_id: number;
    escrow: Address;
    usdc: Address;
    min_deposit: string;
    max_deposit: string;
    paused: boolean;
}

export interface Settlement
{
    /** "signed": not submitted. "submitted": sent, but not in a block yet. "settled": final. */
    state: "signed" | "submitted" | "settled";
    signature: Hex;
    transaction: Hex | null;
}

/** The chain's state does not allow the request, and repeating it will not help. */
export class Conflict extends Error {}

const same_winner = (a: Address | null, b: Address | null) => isAddressEqual(a ?? zeroAddress, b ?? zeroAddress);

const lowercase = (address: Address) => address.toLowerCase() as Address;

export class Escrow
{
    /** Results being submitted, so that a repeated request does not send a second transaction. */
    private readonly settling = new Map<string, { winner: Address | null, result: Promise<Settlement> }>();
    /** The last transaction being sent. Sending one at a time gives each its own nonce. */
    private sending: Promise<unknown> = Promise.resolve();

    private constructor(
        private readonly config: Config,
        private readonly chain_id: number,
        private readonly client: PublicClient,
        private readonly receipt_timeout: number
    ) {}

    /** Connects, and refuses settings that cannot work. */
    public static async connect(config: Config, receipt_timeout: number = 30_000): Promise<Escrow>
    {
        const client = createPublicClient({ transport: http(config.rpc_url), pollingInterval: 1_000 });
        const chain_id = await client.getChainId();
        if (!ALLOWED_CHAINS.includes(chain_id)) throw new Error(`RPC_URL leads to chain ${chain_id}, not Base Sepolia (84532).`);

        const signer = await client.readContract({ address: config.escrow, abi: ABI, functionName: "signer" })
            .catch(() => { throw new Error("ESCROW_ADDRESS is not a PotEscrow on this chain."); });
        if (!isAddressEqual(signer, config.signer.address))
            throw new Error(`The contract expects signatures from ${signer}, but SIGNER_PRIVATE_KEY belongs to ${config.signer.address}.`);

        const escrow = new Escrow(config, chain_id, client, receipt_timeout);
        const latest = await client.getBlockNumber();
        await escrow.settlements(latest > LOG_RANGE ? latest - LOG_RANGE + 1n : 0n, latest)
            .catch(() => { throw new Error(`RPC_URL does not allow eth_getLogs over ${LOG_RANGE} blocks.`); });
        return escrow;
    }

    /** What the contract accepts now. Fails if the chain cannot be reached. */
    public async status(): Promise<EscrowStatus>
    {
        const read = <Name extends "usdc" | "minDeposit" | "maxDeposit" | "paused">(functionName: Name) =>
            this.client.readContract({ address: this.config.escrow, abi: ABI, functionName });
        const [usdc, min, max, paused] = await Promise.all([read("usdc"), read("minDeposit"), read("maxDeposit"), read("paused")]);
        return {
            chain_id: this.chain_id,
            escrow: lowercase(this.config.escrow),
            usdc: lowercase(usdc as Address),
            min_deposit: String(min),
            max_deposit: String(max),
            paused: paused as boolean
        };
    }

    public async ticket(ticket: Omit<Ticket, "expiresAt">): Promise<{ expires_at: number, signature: Hex }>
    {
        const expires_at = Math.floor(Date.now() / 1000) + TICKET_LIFETIME;
        const signature = await signTicket(this.config.signer, this.config.escrow, this.chain_id, { ...ticket, expiresAt: expires_at });
        return { expires_at, signature };
    }

    /** A match as of 3 confirmations. */
    public async confirmed_match(id: Hex): Promise<MatchState>
    {
        const latest = await this.client.getBlockNumber({ cacheTime: 0 });
        return this.read_match(id, latest >= CONFIRMATIONS ? latest - CONFIRMATIONS + 1n : 0n);
    }

    /**
     * Signs a result and submits it. Safe to repeat: a settled match is not submitted again.
     * The caller must never ask for two different winners, because an earlier signature stays valid.
     */
    public settle(id: Hex, winner: Address | null): Promise<Settlement>
    {
        const key = id.toLowerCase();
        const running = this.settling.get(key);
        if (running)
        {
            if (same_winner(running.winner, winner)) return running.result;
            return Promise.reject(new Conflict("Another result for this match is being submitted."));
        }
        const result = this.settle_once(id, winner).finally(() => this.settling.delete(key));
        this.settling.set(key, { winner, result });
        return result;
    }

    private async settle_once(id: Hex, winner: Address | null): Promise<Settlement>
    {
        const match = await this.read_match(id);
        if (match.status === "settled") return this.settled(id, winner, match);
        if (match.status !== "active") throw new Conflict(`The match is ${match.status}, not active.`);
        if (winner && ![match.host, match.opponent].some(player => same_winner(player, winner)))
            throw new Conflict("The winner is not a player of this match.");

        const signature = await this.sign(id, winner);
        let transaction: Hex | null = null;
        try
        {
            transaction = await this.submit(id, winner, signature);
            const receipt = await this.client.waitForTransactionReceipt({ hash: transaction, timeout: this.receipt_timeout });
            if (receipt.status === "success") return { state: "settled", signature, transaction };
        }
        catch (error)
        {
            // Only the short message: the full one repeats the whole request.
            const reason = (error as { shortMessage?: string }).shortMessage ?? (error as Error).message;
            console.error(`Could not ${transaction ? "confirm" : "submit"} the result of ${id}: ${reason}`);
        }

        // Somebody else may have submitted the same signature first.
        const now = await this.read_match(id).catch(() => null);
        if (now?.status === "settled") return this.settled(id, winner, now);
        if (now?.status === "cancelled") throw new Conflict("The match is cancelled, not active.");
        return { state: transaction ? "submitted" : "signed", signature, transaction };
    }

    private sign(id: Hex, winner: Address | null): Promise<Hex>
    {
        return signResult(this.config.signer, this.config.escrow, this.chain_id, { id, winner });
    }

    private submit(id: Hex, winner: Address | null, signature: Hex): Promise<Hex>
    {
        const send = async () =>
        {
            const call = { address: this.config.escrow, abi: ABI, functionName: "settle", args: [id, winner ?? zeroAddress, signature] } as const;
            const { request } = await this.client.simulateContract({ ...call, account: this.config.gas });
            const nonce = await this.client.getTransactionCount({ address: this.config.gas.address, blockTag: "pending" });
            const wallet = createWalletClient({ account: this.config.gas, transport: http(this.config.rpc_url) });
            return wallet.writeContract({ ...request, chain: null, nonce });
        };
        const sent = this.sending.then(send);
        this.sending = sent.catch(() => {});
        return sent;
    }

    /** Finds the transaction that settled a match, and checks that it had the same result. */
    private async settled(id: Hex, winner: Address | null, match: MatchState): Promise<Settlement>
    {
        const oldest = BigInt(match.refundable_at) - MAX_TIMEOUT; // Before this, nobody had joined.
        let to = await this.client.getBlockNumber({ cacheTime: 0 });
        for (;;)
        {
            const from = to >= LOG_RANGE ? to - LOG_RANGE + 1n : 0n;
            const [event] = await this.settlements(from, to, id);
            if (event)
            {
                if (!same_winner(event.args.winner!, winner)) throw new Conflict("The match was settled with another result.");
                return { state: "settled", signature: await this.sign(id, winner), transaction: event.transactionHash };
            }
            if (from === 0n || (await this.client.getBlock({ blockNumber: from })).timestamp < oldest)
                throw new Error(`Could not find the settlement of ${id}.`);
            to = from - 1n;
        }
    }

    private settlements(fromBlock: bigint, toBlock: bigint, id?: Hex)
    {
        return this.client.getContractEvents({
            address: this.config.escrow, abi: ABI, eventName: "MatchSettled", args: { id }, fromBlock, toBlock, strict: false
        });
    }

    /** Reads a match as of a block, or as of the latest one. */
    private async read_match(id: Hex, blockNumber?: bigint): Promise<MatchState>
    {
        const match = await this.client.readContract({ address: this.config.escrow, abi: ABI, functionName: "getMatch", args: [id], blockNumber });
        const player = (address: Address) => same_winner(address, null) ? null : lowercase(address);
        return {
            status: STATUSES[match.status],
            host: player(match.host),
            host_elo: match.hostElo,
            host_deposit: String(match.hostDeposit),
            host_risk: String(match.hostRisk),
            opponent: player(match.opponent),
            opponent_elo: match.opponentElo,
            opponent_deposit: String(match.opponentDeposit),
            opponent_risk: String(match.opponentRisk),
            refundable_at: match.refundableAt
        };
    }
}
````

- [ ] **Step 4: Create `settler/src/server.ts`:**

````typescript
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
````

- [ ] **Step 5: Create `settler/src/main.ts`:**

````typescript
import { read_config } from "./config.js";
import { Escrow } from "./escrow.js";
import { create_api } from "./server.js";

try
{
    const config = read_config(process.env);
    const escrow = await Escrow.connect(config);
    const api = create_api(escrow, config.secret);
    api.on("error", error =>
    {
        console.error(`Could not listen on port ${config.port}: ${error.message}`);
        process.exit(1);
    });
    // Loopback only: the game server runs on the same machine.
    api.listen(config.port, "127.0.0.1", () =>
        console.log(`Signing for ${config.escrow} on port ${config.port}. Results are paid by ${config.gas.address}.`));
}
catch (error)
{
    // The full error of a failed request would include the RPC address, which can contain an API key.
    console.error(`Could not start: ${(error as { shortMessage?: string }).shortMessage ?? (error as Error).message}`);
    process.exit(1);
}
````

- [ ] **Step 6: Run all tests**

Run: `npm test`
Expected: 18 tests pass in about 20 seconds. Lines such as `Could not submit the result of 0x...` belong to tests of failures.

- [ ] **Step 7: Check that nothing is left running**

Run: `pgrep -fl anvil || echo none`
Expected: `none`, unless you run an `anvil` of your own.

- [ ] **Step 8: Commit**

````bash
cd /Users/skorniychuk/dev/tankwager
git add settler
git commit -m "feat: sign pot tickets and submit results" -m "Co-Authored-By: <the model that wrote the commit> <noreply@anthropic.com>"
````

---

### Task 3: Guide

**Files:**
- Create: `settler/README.md`
- Modify: `contracts/README.md`, `README.md`

**Interfaces:**
- Consumes: the scripts and settings from tasks 1 and 2.
- Produces: the guide that the deployment guide in 3c links to.

- [ ] **Step 1: Create `settler/README.md`:**

````markdown
# Tankwager signing service

A small HTTP service that signs tickets and results for the [PotEscrow contract](../contracts/README.md) and submits
the results. It keeps the keys out of the game server. It listens on this machine only, stores nothing, and refuses every
chain except Base Sepolia and local test chains.

**The game does not use it yet.**

## Setup

You need Node.js 18 or newer, and a deployed `PotEscrow`. From this directory:

```sh
npm ci
npm run build
cp .env.example .env
```

Fill in `.env`. Its comments explain each setting. It holds two keys:

| Key | Purpose | Funds |
| --- | --- | --- |
| `SIGNER_PRIVATE_KEY` | Signs tickets and results. Must belong to the contract's `signer`. | None |
| `GAS_PRIVATE_KEY` | Pays for submitting results. | A little ETH on Base Sepolia |

Then start it:

```sh
(set -a && . ./.env && npm start)
```

It prints `Signing for 0x...`. If a setting cannot work, it stops and says which one.

## API

Every request needs the header `Authorization: Bearer <SHARED_SECRET>`. Addresses in answers are lowercase, and amounts
are strings in units of 0.000001 USDC.

| Request | Body | Answer |
| --- | --- | --- |
| `GET /status` | | `chain_id`, `escrow`, `usdc`, `min_deposit`, `max_deposit`, `paused` |
| `POST /ticket` | `id`, `player`, `seat` (1 host, 2 opponent), `elo` | `expires_at` (in 5 minutes), `signature` |
| `GET /match/<id>` | | The match as of 3 confirmations: `status`, and for both players the address, ELO, deposit and risk; `refundable_at` |
| `POST /result` | `id`, `winner` (`null` for a draw) | `state`, `signature`, `transaction` |

The `state` of a result:

| State | Meaning | What to do |
| --- | --- | --- |
| `settled` | Final | Nothing |
| `submitted` | Sent, but not in a block yet | Ask again later |
| `signed` | Could not be sent, for example because the gas wallet is empty | Ask again later. Players can submit the signature themselves |

| Error | Meaning |
| --- | --- |
| `400`, `413` | The request is invalid |
| `401` | Wrong secret |
| `409` | The chain's state does not allow this result. Asking again will not help |
| `503` | The chain is unavailable. Ask again later |

Repeating a result is safe. **Never ask for two different winners of one match.** The service refuses the second one
only once the first is being submitted or is on the chain, so the caller must save its result before asking.

## Tests

```sh
npm test
```

They need [Foundry](https://getfoundry.sh) and the contract's packages (`npm ci` in `../contracts`). They start their own
local chain with new random keys, and stop it afterwards.
````

- [ ] **Step 2: Link it from `contracts/README.md`.** Replace the line `The server has not been connected to this contract yet.` with:

````markdown
The [signing service](../settler/README.md) does the signing and submitting. The game server does not use it yet.
````

- [ ] **Step 3: Link it from `README.md`.** In the root `README.md`, directly before the line `## Mechanics/Features`, insert:

````markdown
## Signing service

See [settler/README.md](settler/README.md) for the service that signs match tickets and results for the contract. The game does not use it yet.

````

- [ ] **Step 4: Start the service from its guide,** on a private local chain with new random keys:

````bash
anvil --host 127.0.0.1 --port 18655 --silent & ANVIL=$!
sleep 2
RPC=http://127.0.0.1:18655
DEPLOYER=0x$(openssl rand -hex 32); SIGNER=0x$(openssl rand -hex 32); GAS=0x$(openssl rand -hex 32)
SECRET=$(openssl rand -hex 32)
cast rpc anvil_setBalance "$(cast wallet address "$DEPLOYER")" 0x8ac7230489e80000 --rpc-url $RPC
deploy() { (cd ../contracts && forge create "$1" --rpc-url $RPC --private-key "$DEPLOYER" --broadcast "${@:2}" | sed -n 's/^Deployed to: //p'); }
USDC=$(deploy test/mocks/MockUSDC.sol:MockUSDC)
ESCROW=$(deploy src/PotEscrow.sol:PotEscrow --constructor-args "$USDC" "$(cast wallet address "$DEPLOYER")" \
  "$(cast wallet address "$SIGNER")" 0x3333333333333333333333333333333333333333)
RPC_URL=$RPC ESCROW_ADDRESS=$ESCROW SIGNER_PRIVATE_KEY=$SIGNER GAS_PRIVATE_KEY=$GAS SHARED_SECRET=$SECRET PORT=18656 \
  node dist/settler/src/main.js & SERVICE=$!
sleep 2
curl -s -m 5 -H "Authorization: Bearer $SECRET" http://127.0.0.1:18656/status; echo
curl -s -m 5 http://127.0.0.1:18656/status; echo
kill $SERVICE $ANVIL
````

Expected: `Signing for 0x...`, then the contract's settings as JSON, then `{"error":"Wrong secret."}`.

- [ ] **Step 5: Commit**

````bash
cd /Users/skorniychuk/dev/tankwager
git add settler/README.md contracts/README.md README.md
git commit -m "docs: describe the signing service" -m "Co-Authored-By: <the model that wrote the commit> <noreply@anthropic.com>"
````

---

## After this plan

Nothing has to be deployed yet. The service first runs on the VPS in 3c, after `PotEscrow` is on Base Sepolia. Pushing these commits does not change the live site, because the release workflow ignores `settler/`, `contracts/` and `docs/`.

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

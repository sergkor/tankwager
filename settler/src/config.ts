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

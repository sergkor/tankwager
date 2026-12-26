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

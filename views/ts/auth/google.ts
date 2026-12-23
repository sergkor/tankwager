import session, { post } from "./session";

const SCRIPT_URL: string = "https://accounts.google.com/gsi/client";

let script: Promise<void> | null = null;

/** Loads Google's script the first time it is needed. */
function load_script(): Promise<void>
{
    if (!script)
    {
        script = new Promise((resolve, reject) =>
        {
            const element = document.createElement("script");
            element.src = SCRIPT_URL;
            element.onload = () => resolve();
            element.onerror = () =>
            {
                script = null;
                element.remove();
                reject(new Error("Could not load Google sign-in. You can still connect a wallet."));
            };
            document.head.appendChild(element);
        });
    }
    return script;
}

/** Shows Google's button and logs in with it. Throws an error whose message can be shown to the player. */
export default async function connect_google(): Promise<void>
{
    const [response] = await Promise.all([post("/auth/google/nonce", {}), load_script()]);
    if (!response.ok) throw new Error("Could not start the login. Please try again.");
    const { nonce } = await response.json();

    const token = await new Promise<string | null>(resolve =>
    {
        /** @ts-ignore */
        window.Swal.fire({
            title: "Sign in with Google",
            html: "<div id='google-dialog' style='display: flex; justify-content: center;'></div>",
            showConfirmButton: false,
            showCloseButton: true,
            didOpen: () =>
            {
                /** @ts-ignore */
                const google = window.google.accounts.id;
                google.initialize({
                    client_id: session.google_client_id,
                    nonce,
                    callback: (result: any) =>
                    {
                        resolve(result.credential);
                        /** @ts-ignore */
                        window.Swal.close();
                    }
                });
                google.renderButton(document.getElementById("google-dialog"), { type: "standard", size: "large" });
            }
        }).then(() => resolve(null));
    });
    if (token) await session.finish("/auth/google", { token });
}

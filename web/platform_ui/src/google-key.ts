import { object, type Values } from "./connection-schema";

export function googleKey(
  text: string,
  serviceAccount: boolean,
  stored?: ReturnType<typeof object>,
): Values | "mismatch" | undefined {
  try {
    const { type, client_email, private_key_id, private_key, token_uri } = object(JSON.parse(text));
    if (
      type !== "service_account" ||
      typeof client_email !== "string" ||
      typeof private_key_id !== "string" ||
      typeof private_key !== "string" ||
      typeof token_uri !== "string" ||
      !client_email ||
      !private_key_id ||
      !private_key
    )
      return;
    const url = new URL(token_uri);
    if (url.protocol !== "https:" || !url.hostname) return;
    const key = { "credential.private_key": private_key };
    if (serviceAccount)
      return { ...key, "credential.client_email": client_email, "credential.private_key_id": private_key_id };
    if (stored) {
      if (stored.issuer !== client_email || stored.token_url !== token_uri || stored.key_id !== private_key_id)
        return "mismatch";
      return key;
    }
    return {
      ...key,
      "auth.issuer": client_email,
      "auth.token_url": token_uri,
      "auth.token_authority": url.hostname + ":" + (url.port || "443"),
      "auth.key_id": private_key_id,
      "auth.algorithm": "RS256",
    };
  } catch {
    return;
  }
}

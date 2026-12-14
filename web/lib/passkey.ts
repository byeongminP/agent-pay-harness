export class PasskeyError extends Error {
  constructor(readonly code: "unavailable" | "dismissed" | "failed" | "host") {
    super(code);
    this.name = "PasskeyError";
  }
}

function isIpHost(host: string): boolean {
  return host.includes(":") || /^\d{1,3}(\.\d{1,3}){3}$/.test(host);
}

function bytesToB64url(buf: ArrayBuffer): string {
  const bytes = new Uint8Array(buf);
  let bin = "";
  for (const byte of bytes) bin += String.fromCharCode(byte);
  return btoa(bin).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/g, "");
}

function b64urlToBuffer(value: string): ArrayBuffer {
  const pad = "=".repeat((4 - (value.length % 4)) % 4);
  const b64 = value.replace(/-/g, "+").replace(/_/g, "/") + pad;
  const bin = atob(b64);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i += 1) out[i] = bin.charCodeAt(i);
  return out.buffer;
}

export type AssertionPayload = {
  credentialId: string;
  authenticatorData: string;
  clientDataJSON: string;
  signature: string;
};

/**
 * Browser passkey prompt. The challenge is the raw mandate hash
 * (base64url, no padding), not the hex digest.
 */
export async function requestAssertion(challengeB64url: string): Promise<AssertionPayload> {
  if (typeof window === "undefined" || !window.PublicKeyCredential || !navigator.credentials?.get) {
    throw new PasskeyError("unavailable");
  }
  if (isIpHost(window.location.hostname)) throw new PasskeyError("host");
  let cred: Credential | null;
  try {
    cred = await navigator.credentials.get({
      publicKey: {
        challenge: b64urlToBuffer(challengeB64url),
        timeout: 60_000,
        userVerification: "required",
        rpId: window.location.hostname,
      },
    });
  } catch (err) {
    if (err instanceof DOMException && (err.name === "NotAllowedError" || err.name === "AbortError")) {
      throw new PasskeyError("dismissed");
    }
    throw new PasskeyError("failed");
  }
  if (!cred || cred.type !== "public-key") throw new PasskeyError("dismissed");
  const credential = cred as PublicKeyCredential;
  const response = credential.response as AuthenticatorAssertionResponse;
  return {
    credentialId: credential.id,
    authenticatorData: bytesToB64url(response.authenticatorData),
    clientDataJSON: bytesToB64url(response.clientDataJSON),
    signature: bytesToB64url(response.signature),
  };
}

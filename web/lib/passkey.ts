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

type CeremonyOptions = {
  publicKey?: Record<string, unknown>;
  challenge?: string;
  rp?: PublicKeyCredentialRpEntity;
  user?: { id: string; name: string; displayName: string };
  pubKeyCredParams?: PublicKeyCredentialParameters[];
  timeout?: number;
  authenticatorSelection?: AuthenticatorSelectionCriteria;
  attestation?: AttestationConveyancePreference;
  excludeCredentials?: PublicKeyCredentialDescriptor[];
};

function asBuffer(value: unknown): ArrayBuffer {
  if (value instanceof ArrayBuffer) return value;
  if (typeof value === "string") return b64urlToBuffer(value);
  throw new PasskeyError("failed");
}

/** True when intent returned WebAuthn creation options rather than the stub marker. */
export function isWebAuthnCeremony(value: unknown): boolean {
  if (!value || typeof value !== "object") return false;
  const record = value as CeremonyOptions;
  const options = (record.publicKey as CeremonyOptions | undefined) ?? record;
  return typeof options.challenge === "string" && Array.isArray(options.pubKeyCredParams);
}

export async function createPasskey(ceremony: unknown): Promise<Record<string, unknown>> {
  if (!isWebAuthnCeremony(ceremony) || !navigator.credentials?.create) {
    throw new PasskeyError("unavailable");
  }
  const record = ceremony as CeremonyOptions;
  const options = (record.publicKey as CeremonyOptions | undefined) ?? record;
  let cred: Credential | null;
  try {
    cred = await navigator.credentials.create({
      publicKey: {
        challenge: asBuffer(options.challenge),
        rp: options.rp ?? { name: "Agent Pay Harness" },
        user: {
          id: asBuffer(options.user?.id),
          name: options.user?.name ?? "demo",
          displayName: options.user?.displayName ?? "Demo",
        },
        pubKeyCredParams: options.pubKeyCredParams ?? [{ type: "public-key", alg: -7 }],
        timeout: options.timeout ?? 60_000,
        authenticatorSelection: options.authenticatorSelection,
        attestation: options.attestation ?? "none",
        excludeCredentials: options.excludeCredentials,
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
  const response = credential.response as AuthenticatorAttestationResponse;
  return {
    id: credential.id,
    rawId: bytesToB64url(credential.rawId),
    type: credential.type,
    response: {
      clientDataJSON: bytesToB64url(response.clientDataJSON),
      attestationObject: bytesToB64url(response.attestationObject),
    },
  };
}

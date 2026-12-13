export type UiLine = { name: string; amount_cents: number };

export type UiPayload = {
  title?: string;
  merchant?: string;
  lines?: UiLine[];
  total_cents?: number;
  charged_cents?: number;
  reason?: string;
  mandate_id?: string;
  signed_cart_id?: string;
  webauthn_challenge_b64url?: string;
  prompt?: string;
};

/** SSE payload. `seq` is the Last-Event-ID. */
export type PurchaseEvent = {
  purchaseId: string;
  seq: number;
  eventType: string;
  idemKey: string;
  payload: { ui?: UiPayload };
  at: string;
  state: string;
};

export type Arm = "A" | "B";

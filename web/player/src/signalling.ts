// Signalling JSON of docs/web-client-plan.md section 3.2, validated with
// Zod Mini (`zod/mini`, the tree-shakeable functional API). The Rust agent's
// serde enums (crates/rp-web/src/http.rs) are the other side of this
// contract: `offer` and `candidate` go browser to agent, `answer` and
// `error` come back. Unknown fields are ignored by both sides.

import * as z from 'zod/mini';

/** browser -> agent: the SDP offer. */
export const OfferSchema = z.object({
  type: z.literal('offer'),
  sdp: z.string().check(z.minLength(1)),
});

/** browser -> agent: one ICE candidate. The agent only reads `candidate`. */
export const CandidateSchema = z.object({
  type: z.literal('candidate'),
  candidate: z.string().check(z.minLength(1)),
  sdpMid: z.optional(z.string()),
  sdpMLineIndex: z.optional(z.int()),
});

/** agent -> browser: the SDP answer. */
export const AnswerSchema = z.object({
  type: z.literal('answer'),
  sdp: z.string().check(z.minLength(1)),
});

/** agent -> browser: a refusal or a bad-message reply. */
export const ErrorSchema = z.object({
  type: z.literal('error'),
  message: z.string(),
});

export const ClientMessageSchema = z.discriminatedUnion('type', [OfferSchema, CandidateSchema]);
export const ServerMessageSchema = z.discriminatedUnion('type', [AnswerSchema, ErrorSchema]);

export type ClientMessage = z.infer<typeof ClientMessageSchema>;
export type OfferMessage = z.infer<typeof OfferSchema>;
export type CandidateMessage = z.infer<typeof CandidateSchema>;
export type ServerMessage = z.infer<typeof ServerMessageSchema>;

/** Parse one agent text frame. Null when it is not a known message. */
export function parseServerMessage(text: string): ServerMessage | null {
  let json: unknown;
  try {
    json = JSON.parse(text);
  } catch {
    return null;
  }
  const r = z.safeParse(ServerMessageSchema, json);
  return r.success ? r.data : null;
}

/** Serialize one browser message for the WebSocket. */
export function stringifyClientMessage(msg: ClientMessage): string {
  return JSON.stringify(z.parse(ClientMessageSchema, msg));
}

// ---- page query params (`?k=<token>&worker=1`) ----

/** The link rp-web prints carries a 32 lowercase hex token in `k`. */
export const PlayerParamsSchema = z.object({
  k: z.optional(z.string().check(z.regex(/^[0-9a-f]{32}$/))),
  worker: z.optional(z.literal('1')),
});

export type PlayerParams = z.infer<typeof PlayerParamsSchema>;

/**
 * Read the page params leniently: a missing or malformed token is not an
 * error here, main.ts shows the hint text for it. Anything that does not
 * match the schema comes back as `{}`.
 */
export function parsePlayerParams(search: string): PlayerParams {
  const r = z.safeParse(PlayerParamsSchema, Object.fromEntries(new URLSearchParams(search)));
  return r.success ? r.data : {};
}

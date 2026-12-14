/**
 * Idempotency keys for logical mutations.
 *
 * A key is minted per logical request and bound to a fingerprint of its
 * parameters. It is reused only while the previous outcome is unknown
 * (timeout, disconnect, in-progress, internal, protocol) or committed without
 * a readable result, and the parameters are unchanged: a repeat then replays
 * the stored outcome instead of applying the change again. Any other outcome,
 * or a changed form, mints a new key. Task ids derive from the key, so reuse
 * cannot create a duplicate task.
 */
import type { DaemonError } from "./errors";

export class IdempotencyTracker {
  private readonly entries = new Map<string, { fingerprint: string; key: string }>();

  constructor(private readonly mint: () => string = () => crypto.randomUUID()) {}

  keyFor(scope: string, fingerprint: string): string {
    const existing = this.entries.get(scope);
    if (existing && existing.fingerprint === fingerprint) return existing.key;
    const key = this.mint();
    this.entries.set(scope, { fingerprint, key });
    return key;
  }

  /** Call with the outcome; the key survives only an indeterminate or committed failure. */
  settle(scope: string, error: DaemonError | null): void {
    if (error === null || !(error.indeterminate || error.committed)) this.entries.delete(scope);
  }

  /** Clears the scope only while it still holds `key`, so an older call's success cannot clear a newer key. */
  settleKey(scope: string, key: string): void {
    if (this.isCurrent(scope, key)) this.entries.delete(scope);
  }

  isCurrent(scope: string, key: string): boolean {
    return this.entries.get(scope)?.key === key;
  }

  /** Whether a retry of this scope would reuse an earlier key. */
  pending(scope: string): boolean {
    return this.entries.has(scope);
  }
}

/**
 * An RFC 9562 version 7 UUID. The daemon accepts only this form as a cloud `request_uuid`.
 */
export function uuidV7(): string {
  const bytes = crypto.getRandomValues(new Uint8Array(16));
  let millis = Date.now();
  for (let i = 5; i >= 0; i--) {
    bytes[i] = millis % 256;
    millis = Math.floor(millis / 256);
  }
  bytes[6] = (bytes[6] & 0x0f) | 0x70;
  bytes[8] = (bytes[8] & 0x3f) | 0x80;
  const hex = Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
}

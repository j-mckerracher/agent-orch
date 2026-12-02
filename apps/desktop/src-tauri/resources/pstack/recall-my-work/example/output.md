From prior sessions: The auth refactor moved token parsing to a boundary layer in `middleware/parseToken.ts`. The pattern was:

1. Parse + validate at entry (parseToken returns AuthToken type)
2. Use branded type throughout app (prevents casual string use)
3. No parsing in business logic (separation of concerns)

Token validation includes expiry check and signature verification. Errors from boundary fail fast. See: `/Users/.../auth-refactor-notes.md`

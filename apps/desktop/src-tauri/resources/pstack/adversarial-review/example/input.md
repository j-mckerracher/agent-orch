Review this change before we merge it. Intent: move the gateway's access-token check from the legacy `legacy-jwt` helper to the `token-verify` library. Downstream services must see the same claims as before.

Reviewer seats come from the `adversarial-review reviewers` line in `.pstack/models.md`. This example uses placeholders, not real model IDs. A family is known only from the capability source or from observed evidence, never from a model name, so the family labels below are illustrative:
- Reviewer A: `<MODEL-A-PLACEHOLDER>`, family F1
- Reviewer B: `<MODEL-B-PLACEHOLDER>`, family unknown
- Reviewer C: `<MODEL-C-PLACEHOLDER>`, family F1

The host contract defines only `candidate` and `judge` seat kinds. This example does not show reviewer seats in host seat-record format.

Code under review, `src/auth/verify.ts` after the change (illustrative):

```ts
import { verify } from "token-verify";

export async function verifyAccessToken(token: string, audience: string) {
  const claims = await verify(token, { audience, clockTolerance: 300 });
  if (!claims.sub) throw new AuthError("missing subject");
  return { userId: claims.sub, scopes: claims.scope?.split(" ") ?? [] };
}
```

The legacy helper passed the issuer and no clock tolerance. The new call passes no issuer and a 300 second tolerance.

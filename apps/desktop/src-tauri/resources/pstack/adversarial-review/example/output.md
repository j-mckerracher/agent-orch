*Illustrative output. No reviewer ran. Model placeholders, families, finding counts, and every finding below show the contract shape only.*

### Intent
> Move the gateway's access-token check from the legacy `legacy-jwt` helper to the `token-verify` library. Downstream services must see the same claims as before.

### Reviewers
- Reviewer A: `<MODEL-A-PLACEHOLDER>`, family F1 (illustrative), outcome `completed`, 3 findings
- Reviewer B: `<MODEL-B-PLACEHOLDER>`, family unknown, outcome `completed`, 2 findings
- Reviewer C: `<MODEL-C-PLACEHOLDER>`, family F1 (illustrative), outcome `completed`, 2 findings

Diversity (illustrative): Reviewers A and C share family F1, so that pair is reduced diversity. Reviewer B's identity is unknown, so it makes no diversity claim, and the panel makes no cross-family claim.

### Act On
- **Issuer is not checked in `verifyAccessToken`.** The legacy helper checked the issuer and the new `verify` call does not. A token with the same audience from another issuer is accepted when its key is in a shared key set. Raised by Reviewers A, B, and C. This blocks merge. Fix: pass the issuer option and add a test that rejects a token from another issuer.

### Consider
- **Clock tolerance of 300 seconds.** A token that expired less than five minutes ago still passes the check. Raised by Reviewer A. Tradeoff: the tolerance absorbs clock skew between hosts. A smaller value narrows the replay window but may reject valid tokens from skewed hosts. Decide the value before merge.
- **Library errors pass through unmapped.** `verify` errors are rethrown as they are. Raised by Reviewer B. Tradeoff: the gateway error handler is not in this change, so whether library messages reach clients is unknown. Mapping them to `AuthError` is a small change if they do.

### Noted
None.

### Dismissed
- **Scope split on one space (Reviewer A).** Two adjacent spaces would produce an empty scope string. Dismissed as hypothetical: the change does not alter the scope format, and nothing in it produces double spaces.
- **Positional `audience` parameter (Reviewer C).** Reviewer prefers an options object. Dismissed as a preference: no second option exists or is planned in this change.

### Agreement Map
- **Issuer (Act On).** All three reviewers raised it independently, so it is the highest signal.
- **Clock tolerance (Consider).** Only Reviewer A raised it. Reviewers B and C did not mention it. Silence is not agreement, so this stays a single-reviewer item.
- **Error pass-through (Consider).** Only Reviewer B raised it, so it stays a single-reviewer item.
- **Dismissed items.** Each was raised by one reviewer and rejected on the evidence above. No reviewer contradicted another reviewer's finding.
- **What this shows.** The one finding that survives lead judgment is a concrete execution path. The single-reviewer items depend on context the reviewers did not have.

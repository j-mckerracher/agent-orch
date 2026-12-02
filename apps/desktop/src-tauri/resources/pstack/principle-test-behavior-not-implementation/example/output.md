Focus on user-observable outcomes:

```javascript
// Check the user's transaction result
expect(cart.total).toBe(80); // discount applied
expect(receipt.items[0].price).toBe(80); // shown correctly

// Check invariants that matter
expect(receipt.subtotal - receipt.total).toBe(20); // discount amount
expect(receipt.discountApplied).toBe(true); // state tracking
```

These tests pass if the feature works, even if the internal math formula changes.

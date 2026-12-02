I have a cart feature that applies discounts. The test currently checks the internal calculation formula. How should I refactor the test to check behavior instead?

Current test:
```javascript
expect(applyDiscount(100, 0.2)).toBe(80);
expect(discount_formula(amount, rate)).toBe(amount * (1 - rate));
```

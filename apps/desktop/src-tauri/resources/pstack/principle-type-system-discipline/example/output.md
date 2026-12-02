Brand the type at boundaries:

```typescript
type UserId = string & { readonly __brand: "UserId" };

// Validate once at parse
function parseUserId(input: unknown): UserId {
  const id = String(input).trim();
  if (!id.match(/^\d+$/)) throw new Error("Invalid UserId");
  return id as UserId;
}

// Inside, use the branded type consistently
async function fetchUser(id: UserId) {
  // Compiler prevents accidental string substitution
  const user = await db.users.findById(id);
  return user;
}
```

This prevents mixing userId with email or accountId at compile time.

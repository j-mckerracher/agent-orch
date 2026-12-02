Type narrowing is how TypeScript figures out that a variable is a more specific type in a certain place.

**Example:** You have a value that could be a string OR a number. But inside an `if` block, TypeScript knows it's definitely a string:

```typescript
function process(value: string | number) {
  if (typeof value === "string") {
    // TypeScript knows value is string here
    console.log(value.toUpperCase()); // ✓ works
  }
}
```

Without narrowing, TypeScript would say "I don't know if this has `toUpperCase`" because it could be a number. With narrowing, it's type-safe.

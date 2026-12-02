**Step 1: Identify atomic units**
- Table A migration (verify with row count)
- Update API Schema (verify backward compatibility)
- Deploy service X and verify traffic

**Step 2: Sequence them**
- No unit depends on one it precedes
- Each unit is independently verifiable
- If step 2 fails, step 1 still succeeded

**Step 3: Run and verify each**
- Reduces blast radius
- Easier to rollback individual pieces

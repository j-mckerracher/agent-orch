Validate at system boundaries, not scattered throughout:

**At the boundary (CLI, config, API):**
- Parse raw input into typed domain objects
- Return errors on invalid data
- Handle defensively

**Inside the system:**
- Trust typed data without re-validation
- Business logic in pure functions
- No framework dependencies

This keeps your core logic testable and reduces redundant checks.

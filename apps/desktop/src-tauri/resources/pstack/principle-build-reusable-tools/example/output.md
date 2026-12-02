Build the tool, not the work by hand. Create a migration script that:

- Reads records from the old schema
- Transforms them to the new schema
- Validates the output
- Is repeatable and verifiable by a reviewer

The script becomes your artifact. A reviewer can rerun it to verify correctness.

// Reads the saved home setting straight from the daemon's SQLite store, so the check does not go through the UI.
import { DatabaseSync } from "node:sqlite";

const db = new DatabaseSync(process.argv[2], { readOnly: true });
const row = db.prepare("SELECT id, home_directory, updated_at FROM orchestrator_settings WHERE id = 1").get();
console.log(JSON.stringify({ ...row }));
db.close();

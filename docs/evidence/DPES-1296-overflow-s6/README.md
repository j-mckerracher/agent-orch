# DPES-1296 S6 operator screenshots

Captured on 2026-12-07 from the branch build of the desktop app, against a daemon built from this branch. Two placed rows were seeded with SQL: `placement` set to `cloud`, a base commit, a placement reason, and the standing consent in the contract. No task was placed by the daemon's own decision, and no cloud run started. A Playwright harness stood in for the Tauri host bridge.

| File | What it shows |
| --- | --- |
| `1-queue.png` | The queue: a placed queued task with its Cloud badge, reason line and cloud agent line. |
| `2-settings-overflow.png` | Settings, machine limits: the overflow switch, the wait field (90 seconds), the cloud agent line and the data boundary sentence. |
| `3-project-card.png` | The project card: "Allow overflow to cloud" checked and enabled, because the project allows cloud execution. |
| `4-task-detail.png` | The placed task's page: "Waiting to start", with the reason and agent lines in the notice. |

`assertions.json` holds the 28 checks. 25 pass and 3 fail.

- Q4 fails: the queue row for the local dependency task shows no wait line in this capture. The check expected one.
- S8 fails against an earlier wording of the data boundary. The screenshot shows the final copy.
- T4 fails: the task page has no Cloud badge in its header. The reason line appears in the queue-status notice. A header badge and a placement timeline are outside this slice's scope.

Not exercised: the Tauri host bridge (a Playwright shim stood in), the daemon's own placement decision and dwell (rows were seeded), cloud dispatch and the running state, the wait field's save path, the Activity panel's "Waiting for the cloud" group, and Windows.

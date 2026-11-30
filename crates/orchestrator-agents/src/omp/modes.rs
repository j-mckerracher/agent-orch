//! OMP composer mode table (`modes.rs` integration).
//!
//! Offers one `omp` table with:
//! - `permission` group (`restricted`, `extended`, `auto`, `full`)
//! - `work` group (`default`, `plan`)
//!
//! Profile format is `omp:<level>:v1` (or `omp:<level>+plan:v1`).

use orchestrator_core::permission::PermissionLevel;

use crate::modes::{ModeGroup, ModeOption};

/// Build the `omp` mode groups (`permission` and `work`).
pub fn omp_groups() -> Vec<ModeGroup> {
    vec![
        ModeGroup {
            id: "permission",
            label: "Permission",
            options: vec![
                ModeOption::permission(
                    PermissionLevel::Restricted,
                    "restricted",
                    "Restricted",
                    "Read-only tools only. Prompts and shell commands fail closed. Restricts tools; not an OS sandbox.",
                ),
                ModeOption::permission(
                    PermissionLevel::Extended,
                    "extended",
                    "Extended",
                    "File writes allowed; shell commands fail closed. Restricts tools; not an OS sandbox.",
                ),
                ModeOption::permission_default(
                    PermissionLevel::Auto,
                    "auto",
                    "Auto",
                    "Writes and bash allowed in the worktree; browser, computer, and eval denied. Restricts tools; not an OS sandbox.",
                ),
                ModeOption::permission_confirm(
                    PermissionLevel::Full,
                    "full",
                    "Full",
                    "Unrestricted tool execution (--approval-mode yolo). Restricts nothing; not an OS sandbox.",
                ),
            ],
        },
        ModeGroup {
            id: "work",
            label: "Work",
            options: vec![
                ModeOption::plain_default(
                    "default",
                    "Default",
                    "Execute tasks and replies directly.",
                ),
                ModeOption::plain_with_flags(
                    "plan",
                    "Plan",
                    "Propose a plan for approval before editing.",
                    &["--plan"],
                ),
            ],
        },
    ]
}

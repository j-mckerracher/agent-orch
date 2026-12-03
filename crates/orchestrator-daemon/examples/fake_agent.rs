//! The fake agent that the daemon's tests spawn. The behavior lives in `orchestrator-fake-agent`.

fn main() {
    orchestrator_fake_agent::run();
}

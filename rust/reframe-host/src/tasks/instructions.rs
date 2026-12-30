//! What the thread tools tell every thread about scheduled tasks and waits.

/// The short guide the server gives the threads with its tools (MCP `instructions`).
pub const INSTRUCTIONS: &str = "Reframe runs scheduled tasks for its threads, like Codex automations. When the user asks \
    for something to happen later or repeatedly, save it with schedule_task instead of waiting or looping: Reframe types \
    the prompt into this thread at each run (resuming the thread if it has ended) and keeps the schedule while the thread \
    is closed. Write the prompt so it stands on its own, does the same thing each time, stays quiet when nothing \
    changed, and says when to tell the user. A message starting with \"[Reframe scheduled task: ...]\" is such a run: do \
    it, then go back to what you were doing. To wake on a change (a new release, issue, commit or file) instead of on \
    every run, give the task a watch_source or watch: Reframe runs the check and keeps its state, so never write a \
    monitoring loop, poller or Monitor for it. update_task turns an existing task into a watch, or back, in place. \
    Pause or delete tasks that are no longer needed (list_tasks, update_task, delete_task). To wait until a GitHub run, the \
    checks of a pull request or a job of LLM Coordinator's gates has ended, call monitor and end your turn: this thread gets \
    the result then. Never guess when such work ends, and never watch it in the background.";

use agentbench_core::Automation;

pub const PROPOSAL: &str = "proposal:";
pub const STILL_OPEN: &str = "still open:";

pub fn required(tool: &str) -> Option<Automation> {
    Some(match tool {
        "file_issue" | "update_issue" | "comment_on_issue" | "github_post" | "remember" | "compact_memory" | "rename_session" | "set_model" => {
            Automation::Assist
        }
        "start_session" | "start_children" | "merge_child" | "send_message" | "stop_session" | "close_session"
        | "create_worktree" | "drop_branch" => Automation::Delegate,
        "merge_branch" | "main_checkout" => Automation::Ship,
        _ => return None,
    })
}

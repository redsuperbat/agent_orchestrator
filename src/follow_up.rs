//! Follow-ups: work for a thread's agent that turns up outside its conversation, such as a pull
//! request whose checks failed.
//!
//! A source, like `pr`, looks at something every now and then and reports all that it needs right
//! now as items. The database remembers each item by its key, so each is followed up once, and
//! takes what a source reports the first time as what was there already. ao then has the agent
//! take care of what is new, or leaves that to the user.

/// Something a source found that the thread's agent can take care of.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    /// Says which time it happened, such as a failure on one commit: the same key isn't followed
    /// up again.
    pub key: String,
    /// A few words for the list, such as `checks failed`.
    pub label: String,
    /// What the agent is asked to do about it, in a sentence or two that stand on their own.
    pub task: String,
}

/// The prompt that has the agent take care of these tasks. One line without quotes, as some
/// programs that stand in for Claude pass it on in JSON.
pub fn prompt(tasks: &[String]) -> String {
    tasks.join(" ")
}

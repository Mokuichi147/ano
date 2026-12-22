//! Names of the tools that manage the user's sessions in `ano web` and the
//! app: starting another task, watching it, and answering it.

/// Tool that lists the user's sessions with what each is doing.
pub const SESSION_LIST_NAME: &str = "session_list";
/// Tool that starts a task in a session of its own.
pub const SESSION_START_NAME: &str = "session_start";
/// Tool that reads what a session did last, waiting for its turn if asked.
pub const SESSION_READ_NAME: &str = "session_read";
/// Tool that sends a message to a session.
pub const SESSION_SEND_NAME: &str = "session_send";
/// Tool that stops the running turn of a session.
pub const SESSION_STOP_NAME: &str = "session_stop";

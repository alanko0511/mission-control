//! Exit codes: the single source for `main` and every help text.

/// How `mc` ended. Each failure class has its own code so scripts and
/// agents can react without parsing messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Ok = 0,
    Other = 1,
    Usage = 2,
    Config = 3,
    Network = 4,
    Auth = 5,
    NotFound = 6,
    Invalid = 7,
    Server = 8,
    Checksum = 9,
}

impl Exit {
    pub const ALL: [Exit; 10] = [
        Exit::Ok,
        Exit::Other,
        Exit::Usage,
        Exit::Config,
        Exit::Network,
        Exit::Auth,
        Exit::NotFound,
        Exit::Invalid,
        Exit::Server,
        Exit::Checksum,
    ];

    pub fn code(self) -> i32 {
        self as i32
    }

    /// One line for the exit code table.
    pub fn meaning(self) -> &'static str {
        match self {
            Exit::Ok => "success; the result is on stdout",
            Exit::Other => "unexpected error (e.g. a local I/O failure)",
            Exit::Usage => "usage error: bad arguments or bad local input (before any request)",
            Exit::Config => "config error: no endpoint or token, unreadable token/config file",
            Exit::Network => "network error: the server could not be reached",
            Exit::Auth => "auth error: token missing or invalid (401) or lacks the scope (403)",
            Exit::NotFound => "not found: no such document (404) or its file is missing (410)",
            Exit::Invalid => "invalid request: rejected by the server (400, 405, 413, 415, 422)",
            Exit::Server => "server error (5xx)",
            Exit::Checksum => "download failed its SHA-256 check; the partial file is deleted",
        }
    }
}

/// The full exit code table for the top-level help.
pub fn table() -> String {
    let mut out = String::from("Exit codes:\n");
    for exit in Exit::ALL {
        out.push_str(&format!("  {:>2}  {}\n", exit.code(), exit.meaning()));
    }
    out
}
/// A short list of the codes one command can return (0 and 1 are implied).
pub fn summary(codes: &[Exit]) -> String {
    let list: Vec<String> = codes
        .iter()
        .map(|exit| format!("{} {}", exit.code(), short(*exit)))
        .collect();
    format!(
        "Exit codes: 0 ok, {}; 1 unexpected error (full table: mc --help).",
        list.join(", ")
    )
}

fn short(exit: Exit) -> &'static str {
    match exit {
        Exit::Ok => "ok",
        Exit::Other => "unexpected error",
        Exit::Usage => "usage error",
        Exit::Config => "config error",
        Exit::Network => "network error",
        Exit::Auth => "auth error (401/403)",
        Exit::NotFound => "not found",
        Exit::Invalid => "invalid request",
        Exit::Server => "server error",
        Exit::Checksum => "SHA-256 mismatch",
    }
}

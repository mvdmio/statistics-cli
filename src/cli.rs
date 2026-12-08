use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

/// Command-line tool for the Statistics REST API. Every command prints JSON.
///
/// Exit codes: 0 success, 1 error, 2 usage mistake.
#[derive(Parser)]
#[command(name = "statistics", version)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub enum Command {
    /// Sign in through Auth in the browser, or with a device code, and store the sign-in.
    Login(LoginArgs),

    /// End the stored sign-in at Auth and forget it. STATISTICS_TOKEN is not touched.
    Logout,

    /// Show the host, the credential in use, the User, and the Account commands act in.
    Status,

    /// List the User's Accounts, or move the credential to another one.
    #[command(subcommand)]
    Accounts(AccountsCommand),

    /// Make one raw call to the REST API with the current credential.
    Api(ApiArgs),

    /// Write every record of a Project that arrived since the last run to NDJSON files in a folder.
    Export {
        /// The Project id, from `statistics projects list`.
        project_id: u64,

        /// The folder for the files and the state file `statistics-export.json`; created when missing.
        #[arg(long, value_name = "DIR")]
        out: PathBuf,
    },

    /// Print the Agent skill file: when and how to use this CLI, as Markdown.
    Skill,
}

#[derive(Args)]
pub struct LoginArgs {
    /// Sign in with a code on another device instead of a browser on this one.
    #[arg(long)]
    pub device: bool,
}

#[derive(Subcommand)]
pub enum AccountsCommand {
    /// List every Account the User belongs to, the current one marked.
    List,

    /// Move the credential into another Account, for every later command.
    Switch {
        /// The Account id, from `statistics accounts list`.
        id: u64,
    },
}

#[derive(Args)]
pub struct ApiArgs {
    /// HTTP method, such as GET, POST, PUT, PATCH, or DELETE.
    pub method: String,

    /// Path relative to the host, such as /api/v1/projects. A query string rides in the path.
    pub path: String,

    /// JSON request body, given inline or read from a file with @path.
    #[arg(long, value_name = "JSON|@FILE")]
    pub body: Option<String>,
}

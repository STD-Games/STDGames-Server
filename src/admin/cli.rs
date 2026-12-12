//! `stdgames-server admin add|remove|list`: manages the panel's accounts.

use std::io::{self, BufRead, Write};
use std::path::Path;

use clap::Subcommand;
use thiserror::Error;

use crate::admin::auth::{Users, UsersError};

/// What `stdgames-server admin` does.
#[derive(Debug, Clone, Subcommand)]
pub enum AdminCommand {
    /// Creates an account; asks for its password twice on the terminal.
    Add {
        /// Account name: 1 to 32 letters, digits, `.`, `_` or `-`.
        #[arg(long)]
        name: String,
        /// Read the password from the first line of stdin instead (scripts).
        #[arg(long)]
        password_stdin: bool,
    },
    /// Removes an account; its open sessions end at their next request.
    Remove {
        /// Account name.
        #[arg(long)]
        name: String,
    },
    /// Lists the account names.
    List,
}

/// An error of the `admin` subcommand.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum CliError {
    /// Reading the password or writing the output failed.
    #[error("terminal I/O failed")]
    Io(#[from] io::Error),
    /// The two passwords typed differ.
    #[error("the passwords don't match")]
    Mismatch,
    /// The accounts file refused the change.
    #[error(transparent)]
    Users(#[from] UsersError),
}

/// Runs `command` on the accounts of `admin_dir`, printing to `out`.
///
/// # Errors
///
/// When the password can't be read, doesn't match, or the change fails.
pub async fn run(
    command: AdminCommand,
    admin_dir: &Path,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let users = Users::new(admin_dir);
    match command {
        AdminCommand::Add {
            name,
            password_stdin,
        } => {
            // Checked before asking for a password.
            crate::admin::auth::check_name(&name)?;
            // Blocking reads are fine here: the CLI runs nothing else.
            let password = if password_stdin {
                let mut line = String::new();
                io::stdin().lock().read_line(&mut line)?;
                line.trim_end_matches(['\r', '\n']).to_owned()
            } else {
                let first = rpassword::prompt_password(format!("Password for {name}: "))?;
                let again = rpassword::prompt_password("Again: ")?;
                if first != again {
                    return Err(CliError::Mismatch);
                }
                first
            };
            users.add(&name, &password).await?;
            writeln!(out, "added admin {name}")?;
        }
        AdminCommand::Remove { name } => {
            users.remove(&name).await?;
            writeln!(out, "removed admin {name}")?;
        }
        AdminCommand::List => {
            for name in users.names().await? {
                writeln!(out, "{name}")?;
            }
        }
    }
    Ok(())
}

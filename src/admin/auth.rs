//! Admin accounts: `users.toml` in the admin dir, Argon2id hashes, and the
//! `axum-login` backend that checks them.

use std::collections::BTreeMap;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use axum_login::{AuthUser, AuthnBackend, UserId};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::task::{JoinError, spawn_blocking};

/// File name of the accounts file in the admin dir.
pub const USERS_FILE: &str = "users.toml";
/// Shortest password `admin add` accepts.
pub const MIN_PASSWORD_LEN: usize = 12;

/// An error reading or changing the accounts.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum UsersError {
    /// The file can't be read or written.
    #[error("accessing {}", path.display())]
    Io {
        /// The file or dir.
        path: PathBuf,
        /// Why.
        #[source]
        source: io::Error,
    },
    /// The file isn't valid TOML of the expected shape.
    #[error("parsing {}", path.display())]
    Parse {
        /// The file.
        path: PathBuf,
        /// Why.
        #[source]
        source: toml::de::Error,
    },
    /// The accounts can't be written as TOML.
    #[error("writing the accounts as TOML")]
    Serialize(#[from] toml::ser::Error),
    /// The name isn't 1 to 32 chars from `[A-Za-z0-9._-]`.
    #[error("invalid admin name `{0}`: use 1 to 32 letters, digits, `.`, `_` or `-`")]
    BadName(String),
    /// The password is too short.
    #[error("the password must be at least {MIN_PASSWORD_LEN} characters")]
    ShortPassword,
    /// `add` of an existing name.
    #[error("admin `{0}` already exists")]
    Exists(String),
    /// `remove` of an unknown name.
    #[error("no admin `{0}`")]
    Unknown(String),
    /// The blocking task failed.
    #[error("accounts task failed")]
    Join(#[from] JoinError),
}

/// One account as stored.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Stored {
    /// PHC string of the Argon2id hash.
    hash: String,
}

/// The whole file.
#[derive(Debug, Default, Serialize, Deserialize)]
struct UsersFile {
    #[serde(default)]
    users: BTreeMap<String, Stored>,
}

/// A logged-in admin.
#[derive(Clone)]
pub struct Admin {
    name: String,
    hash: String,
}

impl std::fmt::Debug for Admin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Admin")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

impl Admin {
    /// The account name.
    pub fn name(&self) -> &str {
        &self.name
    }
}

impl AuthUser for Admin {
    type Id = String;

    fn id(&self) -> String {
        self.name.clone()
    }

    // A new password (or a removed account) ends the account's sessions.
    fn session_auth_hash(&self) -> &[u8] {
        self.hash.as_bytes()
    }
}

/// A name and password from the login form.
#[derive(Clone, Deserialize)]
pub struct Credentials {
    /// Account name.
    pub name: String,
    /// Password.
    pub password: String,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// The accounts file of an admin dir. Read on every use, so `admin add`
/// and `admin remove` apply to a running server.
#[derive(Debug, Clone)]
pub struct Users {
    file: PathBuf,
}

impl Users {
    /// The accounts of `admin_dir`.
    pub fn new(admin_dir: &Path) -> Self {
        Self {
            file: admin_dir.join(USERS_FILE),
        }
    }

    /// Account names, sorted.
    ///
    /// # Errors
    ///
    /// When the file exists but can't be read or parsed.
    pub async fn names(&self) -> Result<Vec<String>, UsersError> {
        Ok(self.load().await?.users.into_keys().collect())
    }

    /// Whether at least one account exists.
    ///
    /// # Errors
    ///
    /// See [`Users::names`].
    pub async fn any(&self) -> Result<bool, UsersError> {
        Ok(!self.load().await?.users.is_empty())
    }

    /// Adds an account.
    ///
    /// # Errors
    ///
    /// For a bad name, a short password, an existing name, or I/O errors.
    pub async fn add(&self, name: &str, password: &str) -> Result<(), UsersError> {
        check_name(name)?;
        if password.chars().count() < MIN_PASSWORD_LEN {
            return Err(UsersError::ShortPassword);
        }
        let password = password.to_owned();
        let hash = spawn_blocking(move || password_auth::generate_hash(password)).await?;
        let mut file = self.load().await?;
        if file.users.contains_key(name) {
            return Err(UsersError::Exists(name.to_owned()));
        }
        file.users.insert(name.to_owned(), Stored { hash });
        self.save(&file).await
    }

    /// Removes an account; its sessions end on their next request.
    ///
    /// # Errors
    ///
    /// For an unknown name, or I/O errors.
    pub async fn remove(&self, name: &str) -> Result<(), UsersError> {
        let mut file = self.load().await?;
        if file.users.remove(name).is_none() {
            return Err(UsersError::Unknown(name.to_owned()));
        }
        self.save(&file).await
    }

    async fn load(&self) -> Result<UsersFile, UsersError> {
        let text = match tokio::fs::read_to_string(&self.file).await {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(UsersFile::default()),
            Err(source) => {
                return Err(UsersError::Io {
                    path: self.file.clone(),
                    source,
                });
            }
        };
        toml::from_str(&text).map_err(|source| UsersError::Parse {
            path: self.file.clone(),
            source,
        })
    }

    /// Writes the file through a temp file and a rename, readable by its
    /// owner only.
    async fn save(&self, users: &UsersFile) -> Result<(), UsersError> {
        let text = format!(
            "# Admin accounts of the stdgames-server panel. Edit with `stdgames-server admin`.\n{}",
            toml::to_string(users)?
        );
        let file = self.file.clone();
        spawn_blocking(move || write_private(&file, text.as_bytes())).await?
    }

    async fn get(&self, name: &str) -> Result<Option<Admin>, UsersError> {
        Ok(self.load().await?.users.remove(name).map(|s| Admin {
            name: name.to_owned(),
            hash: s.hash,
        }))
    }
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<(), UsersError> {
    let io_error = |path: &Path| {
        let path = path.to_owned();
        move |source| UsersError::Io { path, source }
    };
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir).map_err(io_error(dir))?;
    let tmp = path.with_extension("toml.tmp");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let written = (|| {
        let mut file = options.open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    written.map_err(io_error(path))
}

/// Checks an account name: 1 to 32 chars from `[A-Za-z0-9._-]`.
///
/// # Errors
///
/// [`UsersError::BadName`] otherwise.
pub fn check_name(name: &str) -> Result<(), UsersError> {
    let ok = (1..=32).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
    if ok {
        Ok(())
    } else {
        Err(UsersError::BadName(name.to_owned()))
    }
}

/// A hash no password matches, checked for unknown names so that they take
/// as long as wrong passwords.
fn dummy_hash() -> &'static str {
    static HASH: OnceLock<String> = OnceLock::new();
    HASH.get_or_init(|| password_auth::generate_hash("stdgames-server: no such admin"))
}

impl AuthnBackend for Users {
    type User = Admin;
    type Credentials = Credentials;
    type Error = UsersError;

    async fn authenticate(&self, creds: Credentials) -> Result<Option<Admin>, UsersError> {
        let admin = self.get(&creds.name).await?;
        let hash = admin.as_ref().map(|a| a.hash.clone());
        let matches = spawn_blocking(move || {
            let hash: &str = match &hash {
                Some(hash) => hash,
                None => dummy_hash(),
            };
            password_auth::verify_password(creds.password, hash).is_ok()
        })
        .await?;
        Ok(admin.filter(|_| matches))
    }

    async fn get_user(&self, name: &UserId<Self>) -> Result<Option<Admin>, UsersError> {
        self.get(name).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert!(check_name("alice.b-c_1").is_ok());
        for bad in ["", "a b", "é", &"a".repeat(33), "a/b"] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn add_authenticate_remove() {
        let dir = tempfile::tempdir().unwrap();
        let users = Users::new(dir.path());
        assert!(!users.any().await.unwrap());
        assert!(matches!(
            users.add("alice", "short").await,
            Err(UsersError::ShortPassword)
        ));
        users.add("alice", "correct horse battery").await.unwrap();
        assert!(matches!(
            users.add("alice", "correct horse battery").await,
            Err(UsersError::Exists(_))
        ));
        assert_eq!(users.names().await.unwrap(), ["alice"]);

        let creds = |name: &str, password: &str| Credentials {
            name: name.to_owned(),
            password: password.to_owned(),
        };
        let ok = users
            .authenticate(creds("alice", "correct horse battery"))
            .await
            .unwrap();
        assert_eq!(ok.map(|a| a.name), Some("alice".to_owned()));
        assert!(
            users
                .authenticate(creds("alice", "wrong"))
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            users
                .authenticate(creds("bob", "x"))
                .await
                .unwrap()
                .is_none()
        );

        users.remove("alice").await.unwrap();
        assert!(matches!(
            users.remove("alice").await,
            Err(UsersError::Unknown(_))
        ));
        assert!(!users.any().await.unwrap());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_file_is_private() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let users = Users::new(dir.path());
        users.add("alice", "correct horse battery").await.unwrap();
        let mode = std::fs::metadata(dir.path().join(USERS_FILE))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

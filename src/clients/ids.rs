//! Checked identifiers: which client a game comes from and its id there.

use std::fmt;
use std::str::FromStr;

use crate::clients::ClientError;

/// The metadata source a game id belongs to.
///
/// Parsed case-insensitively from `steam` or `igdb`; its name is also the
/// game's cache dir under the resources dir.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ClientKind {
    /// IGDB game id.
    Igdb,
    /// Steam app id.
    Steam,
}

impl ClientKind {
    /// Lowercase name: the dir under the resources dir and the `/cdn/` path part.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Igdb => "igdb",
            Self::Steam => "steam",
        }
    }
}

impl fmt::Display for ClientKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ClientKind {
    type Err = ClientError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "igdb" => Ok(Self::Igdb),
            "steam" => Ok(Self::Steam),
            _ => Err(ClientError::UnknownClient(s.to_owned())),
        }
    }
}

/// A game: its client and its numeric id there.
///
/// Both parts are checked types, so the cache path built from them
/// (`<resources>/<client>/<id>/`) can't leave the resources dir.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GameId {
    /// Where the id comes from.
    pub client: ClientKind,
    /// Steam app id or IGDB game id.
    pub id: u32,
}

impl fmt::Display for GameId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.client, self.id)
    }
}

/// A Steam language name such as `french`, `english` or `schinese`.
///
/// Parsed lowercase, 1 to 32 ASCII letters: it ends up in a cache file name
/// (`data.<lang>.json`), so nothing else gets through.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Lang(String);

/// The language this server always fetches as a fallback.
pub(crate) const ENGLISH: &str = "english";

impl Lang {
    /// The language name, lowercase.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Lang {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A language that isn't 1 to 32 ASCII letters.
#[derive(Debug, thiserror::Error)]
#[error("invalid language `{0}`: expected a Steam language name such as `french`")]
pub struct InvalidLang(String);

impl FromStr for Lang {
    type Err = InvalidLang;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if (1..=32).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphabetic()) {
            Ok(Self(s.to_ascii_lowercase()))
        } else {
            Err(InvalidLang(s.to_owned()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_client_case_insensitively() {
        assert_eq!("Steam".parse::<ClientKind>().unwrap(), ClientKind::Steam);
        assert_eq!("IGDB".parse::<ClientKind>().unwrap(), ClientKind::Igdb);
    }

    #[test]
    fn rejects_unknown_client() {
        assert!(matches!(
            "../steam".parse::<ClientKind>(),
            Err(ClientError::UnknownClient(_))
        ));
    }

    #[test]
    fn displays_game_as_path() {
        let game = GameId {
            client: ClientKind::Steam,
            id: 413_150,
        };
        assert_eq!(game.to_string(), "steam/413150");
    }

    #[test]
    fn parses_lang_lowercase() {
        assert_eq!("French".parse::<Lang>().unwrap().as_str(), "french");
    }

    #[test]
    fn rejects_lang_that_could_escape_a_file_name() {
        for bad in ["", "../x", "fr/en", "fr.json", "fr-FR", &"a".repeat(33)] {
            assert!(bad.parse::<Lang>().is_err(), "{bad:?} was accepted");
        }
    }
}

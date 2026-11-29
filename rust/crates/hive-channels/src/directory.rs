//! Queen lookup seams: the catalog and name resolution queen mail needs.
//!
//! Parity: `queen_mail.py::QueenMail.correspondents` / `name_of`, which call
//! `queen_profiles.list_queens` / `load_queen_profile`. Wiring to the real
//! catalog uses `hive-queen` ([`HiveQueenDirectory`]); tests use a fake.

use hive_home::Home;
use hive_queen::profile_store::{DefaultQueens, list_queens, load_queen_profile};

use crate::config::Contact;

/// The queen catalog as queen mail reads it.
pub trait QueenDirectory: Send + Sync {
    /// Every queen in the catalog, in catalog order.
    fn list(&self) -> Vec<Contact>;

    /// `queen_id`'s name, falling back to the id when unknown.
    fn name_of(&self, queen_id: &str) -> String;
}

/// The real catalog, backed by `hive-queen`.
pub struct HiveQueenDirectory {
    home: Home,
    defaults: DefaultQueens,
}

impl HiveQueenDirectory {
    /// Wrap a Hive home and its default queen profiles.
    pub fn new(home: Home, defaults: DefaultQueens) -> Self {
        Self { home, defaults }
    }

    /// The wrapped home.
    pub fn home(&self) -> &Home {
        &self.home
    }
}

impl QueenDirectory for HiveQueenDirectory {
    fn list(&self) -> Vec<Contact> {
        list_queens(&self.home, &self.defaults)
            .unwrap_or_default()
            .into_iter()
            .map(|entry| Contact {
                id: entry.id,
                name: entry.name,
                title: entry.title,
            })
            .collect()
    }

    fn name_of(&self, queen_id: &str) -> String {
        match load_queen_profile(&self.home, &self.defaults, queen_id) {
            Ok(profile) if !profile.name.is_empty() => profile.name,
            _ => queen_id.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hive_queen::profile_store::DefaultQueens;

    #[test]
    fn empty_catalog_falls_back_to_ids() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path());
        let directory = HiveQueenDirectory::new(home, DefaultQueens::empty());
        assert!(directory.list().is_empty());
        // The built-in default queens are not materialized without profiles,
        // so an unknown id keeps itself as the name.
        assert_eq!(directory.name_of("queen_不存在"), "queen_不存在");
    }
}

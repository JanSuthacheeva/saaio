//! `Versions`: the agent versions read so far, by program; one that could not be read is asked again

use std::cell::RefCell;
use std::collections::HashMap;

use semver::Version;

use crate::system::{self, Probe};

#[derive(Debug, Default)]
pub(super) struct Versions(RefCell<HashMap<String, Version>>);

impl Versions {
    /// The versions the server's start probe could read.
    pub(super) fn seeded(tools: &[(&str, Probe)]) -> Self {
        Self(RefCell::new(
            tools
                .iter()
                .filter_map(|(tool, probe)| Some((tool.to_string(), system::semver(probe)?)))
                .collect(),
        ))
    }

    /// `program`'s version, from `probe` unless it was read before.
    pub(super) fn of(
        &self,
        program: &str,
        probe: impl FnOnce() -> Option<Version>,
    ) -> Option<Version> {
        if let Some(known) = self.0.borrow().get(program) {
            return Some(known.clone());
        }
        let version = probe()?;
        self.0
            .borrow_mut()
            .insert(program.to_string(), version.clone());
        Some(version)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    #[test]
    fn asks_again_for_a_version_it_could_not_read() {
        let versions = Versions::default();
        assert_eq!(versions.of("claude", || None), None);
        let read = versions.of("claude", || Some(Version::new(2, 1, 340)));
        assert_eq!(read, Some(Version::new(2, 1, 340)));
    }

    #[test]
    fn keeps_a_version_it_read() {
        let versions = Versions::default();
        versions.of("claude", || Some(Version::new(2, 1, 340)));
        let asked = Cell::new(false);
        let again = versions.of("claude", || {
            asked.set(true);
            None
        });
        assert_eq!(again, Some(Version::new(2, 1, 340)));
        assert!(!asked.get());
    }

    #[test]
    fn seeds_only_the_versions_the_start_probe_read() {
        let versions = Versions::seeded(&[
            ("claude", Probe::Failed("timed out".into())),
            ("codex", Probe::Version("0.80.0".into())),
        ]);
        let asked = Cell::new(false);
        versions.of("claude", || {
            asked.set(true);
            None
        });
        assert!(asked.get(), "an unread start probe is asked again");
        assert_eq!(versions.of("codex", || None), Some(Version::new(0, 80, 0)));
    }
}

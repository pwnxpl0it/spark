use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Name of the per-project lock written next to a generated project.
pub const LOCKFILE_NAME: &str = ".spark.lock";

/// Records how a project was generated so it can be re-rendered later without
/// re-supplying the template and its values — the basis for `spark --diff`
/// (and, in future, an update command).
///
/// Written at the project root on generation and read from the current
/// directory on reuse. Scalar fields are declared before `answers` so the
/// serialized TOML keeps every key above the `[answers]` table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lockfile {
    /// The template as named on the command line, resolved the same way on reuse.
    pub template: String,
    /// The spark version that wrote this lock.
    #[serde(default)]
    pub spark_version: String,
    /// The values supplied for this generation (the `--from` answers).
    #[serde(default)]
    pub answers: BTreeMap<String, String>,
}

impl Lockfile {
    /// Builds a lock for `template` with the given answers, stamping the current
    /// spark version.
    pub fn new(template: impl Into<String>, answers: BTreeMap<String, String>) -> Self {
        Self {
            template: template.into(),
            spark_version: env!("CARGO_PKG_VERSION").to_string(),
            answers,
        }
    }

    /// The lock's path inside `dir`.
    pub fn path_in(dir: &Path) -> PathBuf {
        dir.join(LOCKFILE_NAME)
    }

    /// Writes the lock as TOML into `dir`.
    pub fn save(&self, dir: &Path) -> crate::Result<()> {
        let toml = toml::to_string_pretty(self)?;
        std::fs::write(Self::path_in(dir), toml)?;
        Ok(())
    }

    /// Reads the lock from `dir`, or `None` when there is none.
    pub fn load(dir: &Path) -> crate::Result<Option<Self>> {
        match std::fs::read_to_string(Self::path_in(dir)) {
            Ok(contents) => Ok(Some(toml::from_str(&contents)?)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(crate::Error::Io(e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_through_disk() {
        let dir = tempfile::tempdir().unwrap();
        let mut answers = BTreeMap::new();
        answers.insert("PROJECTNAME".to_string(), "billing".to_string());
        answers.insert("AUTHOR".to_string(), "Mohamed Tarek".to_string());

        let lock = Lockfile::new("service", answers.clone());
        lock.save(dir.path()).unwrap();
        assert!(Lockfile::path_in(dir.path()).exists());

        let loaded = Lockfile::load(dir.path()).unwrap().unwrap();
        assert_eq!(loaded.template, "service");
        assert_eq!(loaded.answers, answers);
        assert_eq!(loaded.spark_version, env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn load_absent_is_none() {
        let dir = tempfile::tempdir().unwrap();
        assert!(Lockfile::load(dir.path()).unwrap().is_none());
    }
}

//! Where benchd keeps its files. `%ProgramData%\CurveBench\` on Windows, `/var/lib/curve-bench/` on Linux.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct DataDir {
    pub root: PathBuf,
}

impl DataDir {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        DataDir { root: root.into() }
    }

    /// The default location for this OS. Windows honours `%ProgramData%` and falls back to `C:\ProgramData`.
    pub fn default_for_os() -> Self {
        #[cfg(windows)]
        {
            let base = std::env::var_os("ProgramData").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
            DataDir::new(base.join("CurveBench"))
        }
        #[cfg(not(windows))]
        {
            DataDir::new("/var/lib/curve-bench")
        }
    }

    pub fn owner_sid(&self) -> PathBuf { self.root.join("owner.sid") }
    pub fn stats(&self) -> PathBuf { self.root.join("stats.json") }
    pub fn recipes_dir(&self) -> PathBuf { self.root.join("recipes") }
    pub fn recipe_approvals(&self) -> PathBuf { self.root.join("recipe-approvals.json") }
    pub fn log_file(&self) -> PathBuf { self.root.join("benchd.log") }
    /// The ledger database (`%ProgramData%\CurveBench\ledger.db` by default; same file `cb_ledger::default_path()` names).
    pub fn ledger_db(&self) -> PathBuf { self.root.join("ledger.db") }

    /// Create the folder tree. The Windows ACL (SYSTEM + Administrators only) is applied by `acl::secure_dir` at install and at service start.
    pub fn ensure(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.root)?;
        std::fs::create_dir_all(self.recipes_dir())
    }

    pub fn root(&self) -> &Path { &self.root }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout() {
        let d = DataDir::new("X");
        assert_eq!(d.stats(), Path::new("X").join("stats.json"));
        assert_eq!(d.owner_sid(), Path::new("X").join("owner.sid"));
        assert_eq!(d.recipes_dir(), Path::new("X").join("recipes"));
    }

    #[cfg(windows)]
    #[test]
    fn default_is_programdata_curvebench() {
        let d = DataDir::default_for_os();
        assert!(d.root.ends_with("CurveBench"));
    }
}

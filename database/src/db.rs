use rocksdb::{DBWithThreadMode, MultiThreaded};
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};

pub use conn_builder::ConnBuilder;
use kaspa_utils::fd_budget::FDGuard;
pub use rocksdb_preset::RocksDbPreset;

mod conn_builder;
mod rocksdb_preset;

/// The DB type used for Kaspad stores
pub struct DB {
    inner: DBWithThreadMode<MultiThreaded>,
    _fd_guard: FDGuard,
}

impl DB {
    pub fn new(inner: DBWithThreadMode<MultiThreaded>, fd_guard: FDGuard) -> Self {
        Self { inner, _fd_guard: fd_guard }
    }
}

impl DerefMut for DB {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.inner
    }
}

impl Deref for DB {
    type Target = DBWithThreadMode<MultiThreaded>;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

/// Deletes an existing DB if it exists
pub fn delete_db(db_dir: PathBuf) {
    if !db_dir.exists() {
        return;
    }
    let options = rocksdb::Options::default();
    let path = db_dir.to_str().unwrap();
    <DBWithThreadMode<MultiThreaded>>::destroy(&options, path).expect("DB is expected to be deletable");
}

/// Returns the WAL directory of the DB at `db_path` when a custom WAL directory `wal_dir` is set
/// (see [`ConnBuilder::with_wal_dir`]): each DB gets a subdirectory of `wal_dir` named after its own directory.
fn wal_subdir(wal_dir: &Path, db_path: &Path) -> PathBuf {
    wal_dir.join(db_path.file_name().unwrap_or_else(|| panic!("Invalid database path: {}", db_path.display())))
}

/// Deletes the WAL subdirectory of the DB at `db_path`, if a custom WAL directory is set.
///
/// Call this whenever the DB directory itself is deleted: RocksDB refuses to create a new DB
/// at the same path while its WAL subdirectory still holds log files of the deleted one.
pub fn delete_wal_subdir(wal_dir: Option<&Path>, db_path: &Path) -> std::io::Result<()> {
    let Some(wal_dir) = wal_dir else {
        return Ok(());
    };
    match std::fs::remove_dir_all(wal_subdir(wal_dir, db_path)) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::get_kaspa_tempdir;
    use std::{fs, sync::Arc};

    fn build_db(db_path: &Path, wal_dir: &Path) -> Arc<DB> {
        ConnBuilder::default()
            .with_db_path(db_path.to_owned())
            .with_files_limit(10)
            .with_wal_dir(Some(wal_dir.to_owned()))
            .build()
            .unwrap()
    }

    #[test]
    fn test_recreate_db_with_custom_wal_dir() {
        let tempdir = get_kaspa_tempdir();
        let (db_path, wal_dir) = (tempdir.path().join("db"), tempdir.path().join("wal"));

        let db = build_db(&db_path, &wal_dir);
        db.put(b"key", b"value").unwrap();
        drop(db);
        // A closed DB keeps its last log file in its WAL subdirectory
        let wal_subdir = wal_subdir(&wal_dir, &db_path);
        assert!(fs::read_dir(&wal_subdir).unwrap().any(|entry| entry.unwrap().path().extension().is_some_and(|ext| ext == "log")));

        // Deleting only the DB directory makes RocksDB refuse to create a new DB at the same path
        fs::remove_dir_all(&db_path).unwrap();
        assert!(std::panic::catch_unwind(|| build_db(&db_path, &wal_dir)).is_err());

        // Deleting the WAL subdirectory too lets a fresh DB be created
        delete_wal_subdir(Some(&wal_dir), &db_path).unwrap();
        assert!(!wal_subdir.exists());
        let db = build_db(&db_path, &wal_dir);
        assert!(db.get(b"key").unwrap().is_none());
    }

    #[test]
    fn test_delete_missing_wal_subdir() {
        let tempdir = get_kaspa_tempdir();
        let db_path = tempdir.path().join("db");
        delete_wal_subdir(None, &db_path).unwrap();
        delete_wal_subdir(Some(&tempdir.path().join("wal")), &db_path).unwrap();
    }
}

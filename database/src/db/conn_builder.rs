use super::rocksdb_preset::RocksDbPreset;
use crate::db::DB;
use kaspa_utils::fd_budget::FDGuard;
use rocksdb::{BlockBasedOptions, ColumnFamilyDescriptor, DBWithThreadMode, DEFAULT_COLUMN_FAMILY_NAME, MultiThreaded, Options};
use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

type RocksDb = DBWithThreadMode<MultiThreaded>;
type ConfigureFamily = fn(&mut Options, &mut BlockBasedOptions);

#[derive(Debug, thiserror::Error)]
pub enum DbOpenError {
    #[error(transparent)]
    FileLimit(#[from] kaspa_utils::fd_budget::Error),
    #[error(transparent)]
    RocksDb(#[from] rocksdb::Error),
}

#[derive(Debug, Default)]
struct ColumnFamilies {
    // Discovered families without an explicit callback inherit the preset.
    named: BTreeMap<String, Option<ConfigureFamily>>,
    discover: bool,
    create_missing: bool,
}

#[derive(Debug)]
pub struct Unspecified;

#[derive(Debug)]
pub struct ConnBuilder<Path, const STATS_ENABLED: bool, StatsPeriod, FDLimit> {
    db_path: Path,
    create_if_missing: bool,
    parallelism: usize,
    files_limit: FDLimit,
    mem_budget: usize,
    stats_period: StatsPeriod,
    preset: RocksDbPreset,
    wal_dir: Option<PathBuf>,
    cache_budget: Option<usize>,
    column_families: ColumnFamilies,
}

impl Default for ConnBuilder<Unspecified, false, Unspecified, Unspecified> {
    fn default() -> Self {
        ConnBuilder {
            db_path: Unspecified,
            create_if_missing: true,
            parallelism: 1,
            mem_budget: 64 * 1024 * 1024,
            stats_period: Unspecified,
            files_limit: Unspecified,
            preset: RocksDbPreset::Default,
            wal_dir: None,
            cache_budget: None,
            column_families: ColumnFamilies::default(),
        }
    }
}

impl<Path, const STATS_ENABLED: bool, StatsPeriod, FDLimit> ConnBuilder<Path, STATS_ENABLED, StatsPeriod, FDLimit> {
    pub fn with_db_path(self, db_path: PathBuf) -> ConnBuilder<PathBuf, STATS_ENABLED, StatsPeriod, FDLimit> {
        ConnBuilder {
            db_path,
            files_limit: self.files_limit,
            create_if_missing: self.create_if_missing,
            parallelism: self.parallelism,
            mem_budget: self.mem_budget,
            stats_period: self.stats_period,
            preset: self.preset,
            wal_dir: self.wal_dir,
            cache_budget: self.cache_budget,
            column_families: self.column_families,
        }
    }
    pub fn with_create_if_missing(self, create_if_missing: bool) -> ConnBuilder<Path, STATS_ENABLED, StatsPeriod, FDLimit> {
        ConnBuilder { create_if_missing, ..self }
    }
    pub fn with_parallelism(self, parallelism: impl Into<usize>) -> ConnBuilder<Path, STATS_ENABLED, StatsPeriod, FDLimit> {
        ConnBuilder { parallelism: parallelism.into(), ..self }
    }
    pub fn with_mem_budget(self, mem_budget: impl Into<usize>) -> ConnBuilder<Path, STATS_ENABLED, StatsPeriod, FDLimit> {
        ConnBuilder { mem_budget: mem_budget.into(), ..self }
    }
    pub fn with_files_limit(self, files_limit: impl Into<i32>) -> ConnBuilder<Path, STATS_ENABLED, StatsPeriod, i32> {
        ConnBuilder {
            db_path: self.db_path,
            files_limit: files_limit.into(),
            create_if_missing: self.create_if_missing,
            parallelism: self.parallelism,
            mem_budget: self.mem_budget,
            stats_period: self.stats_period,
            preset: self.preset,
            wal_dir: self.wal_dir,
            cache_budget: self.cache_budget,
            column_families: self.column_families,
        }
    }
    pub fn with_preset(self, preset: RocksDbPreset) -> ConnBuilder<Path, STATS_ENABLED, StatsPeriod, FDLimit> {
        ConnBuilder { preset, ..self }
    }
    pub fn with_wal_dir(self, wal_dir: Option<PathBuf>) -> ConnBuilder<Path, STATS_ENABLED, StatsPeriod, FDLimit> {
        ConnBuilder { wal_dir, ..self }
    }
    pub fn with_cache_budget(self, cache_budget: Option<usize>) -> ConnBuilder<Path, STATS_ENABLED, StatsPeriod, FDLimit> {
        ConnBuilder { cache_budget, ..self }
    }

    /// Require a named family on writable opens. Its options start from the DB preset.
    /// Register it on each open since RocksDB discovery provides only the family names.
    pub fn with_column_family(mut self, name: &str, configure: fn(&mut Options, &mut BlockBasedOptions)) -> Self {
        assert_ne!(name, DEFAULT_COLUMN_FAMILY_NAME);
        self.column_families.named.insert(name.to_owned(), Some(configure));
        self
    }

    /// Discover all families when opening an existing database for writing.
    /// Explicitly registered options take precedence. Discovery errors propagate.
    pub fn with_column_family_discovery(mut self) -> Self {
        self.column_families.discover = true;
        self
    }

    /// Allow creation of registered families during initialization or an explicit upgrade.
    /// Independent of whether RocksDB may create the database itself.
    pub fn with_create_missing_column_families(mut self, create: bool) -> Self {
        self.column_families.create_missing = create;
        self
    }
}

impl<Path, FDLimit> ConnBuilder<Path, false, Unspecified, FDLimit> {
    pub fn enable_stats(self) -> ConnBuilder<Path, true, Unspecified, FDLimit> {
        ConnBuilder {
            db_path: self.db_path,
            create_if_missing: self.create_if_missing,
            parallelism: self.parallelism,
            files_limit: self.files_limit,
            mem_budget: self.mem_budget,
            stats_period: self.stats_period,
            preset: self.preset,
            wal_dir: self.wal_dir,
            cache_budget: self.cache_budget,
            column_families: self.column_families,
        }
    }
}

impl<Path, StatsPeriod, FDLimit> ConnBuilder<Path, true, StatsPeriod, FDLimit> {
    pub fn disable_stats(self) -> ConnBuilder<Path, false, Unspecified, FDLimit> {
        ConnBuilder {
            db_path: self.db_path,
            create_if_missing: self.create_if_missing,
            parallelism: self.parallelism,
            files_limit: self.files_limit,
            mem_budget: self.mem_budget,
            stats_period: Unspecified,
            preset: self.preset,
            wal_dir: self.wal_dir,
            cache_budget: self.cache_budget,
            column_families: self.column_families,
        }
    }
    pub fn with_stats_period(self, stats_period: impl Into<u32>) -> ConnBuilder<Path, true, u32, FDLimit> {
        ConnBuilder {
            db_path: self.db_path,
            create_if_missing: self.create_if_missing,
            parallelism: self.parallelism,
            files_limit: self.files_limit,
            mem_budget: self.mem_budget,
            stats_period: stats_period.into(),
            preset: self.preset,
            wal_dir: self.wal_dir,
            cache_budget: self.cache_budget,
            column_families: self.column_families,
        }
    }
}

macro_rules! default_opts {
    ($self: expr) => {{
        let mut opts = rocksdb::Options::default();

        // Configure WAL directory if specified (for RAM cache / tmpfs)
        // Auto-generate unique subdirectory from database path to avoid conflicts
        if let Some(ref wal_base) = $self.wal_dir {
            let db_name = $self
                .db_path
                .file_name()
                .and_then(|n| n.to_str())
                .expect(&format!("Invalid database path: {}", $self.db_path.display()));
            let wal_subdir = wal_base.join(db_name);

            // Create subdirectory if needed (each DB gets its own WAL space)
            std::fs::create_dir_all(&wal_subdir).expect(&format!(
                "Failed to create WAL subdirectory {}: {}",
                wal_subdir.display(),
                "error"
            ));

            opts.set_wal_dir(&wal_subdir);
        }

        let guard = kaspa_utils::fd_budget::acquire_guard($self.files_limit)?;
        opts.set_max_open_files($self.files_limit);
        opts.create_if_missing($self.create_if_missing);
        (opts, guard)
    }};
}

impl<const STATS_ENABLED: bool, StatsPeriod> ConnBuilder<PathBuf, STATS_ENABLED, StatsPeriod, i32> {
    fn open(self, mut opts: Options, guard: FDGuard) -> Result<Arc<DB>, DbOpenError> {
        let path = self.db_path.to_str().unwrap();
        let mut families = self.column_families.named;
        if self.column_families.discover {
            opts.create_if_missing(false);
            for name in RocksDb::list_cf(&opts, path)? {
                if name != DEFAULT_COLUMN_FAMILY_NAME {
                    families.entry(name).or_default();
                }
            }
        }

        if families.is_empty() {
            self.preset.apply_to_options(&mut opts, self.parallelism, self.mem_budget, self.cache_budget);
            return Ok(Arc::new(DB::new(RocksDb::open(&opts, path)?, guard)));
        }

        // Otherwise the binding inserts the default family with stock options.
        families.insert(DEFAULT_COLUMN_FAMILY_NAME.to_owned(), None);
        opts.create_missing_column_families(self.column_families.create_missing);
        self.preset.apply_base_options(&mut opts, self.parallelism, self.mem_budget);
        let cache = self.preset.block_cache(self.cache_budget);
        let descriptors = families.into_iter().map(|(name, configure)| {
            let mut family = opts.clone();
            let mut table = self.preset.block_options(&cache);
            if let Some(configure) = configure {
                configure(&mut family, &mut table);
            }
            family.set_block_based_table_factory(&table);
            ColumnFamilyDescriptor::new(name, family)
        });
        Ok(Arc::new(DB::new(RocksDb::open_cf_descriptors(&opts, path, descriptors)?, guard)))
    }
}

impl ConnBuilder<PathBuf, false, Unspecified, i32> {
    pub fn build(self) -> Result<Arc<DB>, DbOpenError> {
        let (opts, guard) = default_opts!(self);
        self.open(opts, guard)
    }

    pub fn build_readonly(self) -> Result<Arc<DB>, Box<dyn std::error::Error>> {
        if !self.db_path.exists() {
            return Err(Box::new(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("database path does not exist: {}", self.db_path.display()),
            )));
        }

        let (mut opts, guard) = default_opts!(self);
        self.preset.apply_to_options(&mut opts, self.parallelism, self.mem_budget, self.cache_budget);
        opts.create_if_missing(false);
        let db = Arc::new(DB::new(RocksDb::open_for_read_only(&opts, &self.db_path, false)?, guard));
        Ok(db)
    }
}

impl ConnBuilder<PathBuf, true, Unspecified, i32> {
    pub fn build(self) -> Result<Arc<DB>, DbOpenError> {
        let (mut opts, guard) = default_opts!(self);
        opts.enable_statistics();
        self.open(opts, guard)
    }
}

impl ConnBuilder<PathBuf, true, u32, i32> {
    pub fn build(self) -> Result<Arc<DB>, DbOpenError> {
        let (mut opts, guard) = default_opts!(self);
        opts.enable_statistics();
        opts.set_report_bg_io_stats(true);
        opts.set_stats_dump_period_sec(self.stats_period);
        self.open(opts, guard)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::get_kaspa_tempdir;

    fn configure_markers(_: &mut Options, table: &mut BlockBasedOptions) {
        table.set_bloom_filter(10.0, false);
    }

    #[test]
    fn reopen_column_families() {
        let dir = get_kaspa_tempdir();
        let builder = || ConnBuilder::default().with_db_path(dir.path().to_owned()).with_files_limit(10);
        let registered = || builder().with_column_family("markers", configure_markers);
        let discover = || builder().with_column_family_discovery();
        {
            let db = registered().with_create_missing_column_families(true).build().unwrap();
            let markers = db.cf_handle("markers").unwrap();
            db.put(b"k", b"default").unwrap();
            db.put_cf(&markers, b"k", b"marker").unwrap();
        }

        // A read-only probe needs only the default family.
        let db = builder().build_readonly().unwrap();
        assert_eq!(db.get(b"k").unwrap().unwrap(), b"default");
        drop(db);

        // Ordinary writable opens require the caller to name all families or opt into discovery.
        assert!(matches!(builder().build(), Err(DbOpenError::RocksDb(_))));
        let check = |db: Arc<DB>| {
            let markers = db.cf_handle("markers").unwrap();
            assert_eq!(db.get(b"k").unwrap().unwrap(), b"default");
            assert_eq!(db.get_cf(&markers, b"k").unwrap().unwrap(), b"marker");
        };
        check(registered().with_create_if_missing(false).build().unwrap());
        check(discover().build().unwrap());
        check(discover().enable_stats().build().unwrap());
        check(discover().enable_stats().with_stats_period(60u32).build().unwrap());
    }

    #[test]
    fn discovery_requires_an_existing_database() {
        let dir = get_kaspa_tempdir();
        let builder = || ConnBuilder::default().with_db_path(dir.path().to_owned()).with_files_limit(10);
        assert!(matches!(builder().with_column_family_discovery().build(), Err(DbOpenError::RocksDb(_))));
        assert!(builder().with_create_if_missing(false).build().is_err());

        builder().build().unwrap().put(b"k", b"v").unwrap();
        let db = builder().with_column_family_discovery().build().unwrap();
        assert_eq!(db.get(b"k").unwrap().unwrap(), b"v");
    }

    #[test]
    fn shared_cache_matches_rocksdb_default_capacity() {
        // With one column family, RocksDB chooses the default cache size. Sharing one cache
        // across families requires an explicit size. Compare it with the linked RocksDB's
        // default so a dependency upgrade can't silently change the memory budget.
        let dir = get_kaspa_tempdir();
        let db = RocksDb::open_default(dir.path()).unwrap();
        let implicit = db.property_int_value(rocksdb::properties::BLOCK_CACHE_CAPACITY).unwrap().unwrap();
        drop(db);

        let db = ConnBuilder::default()
            .with_db_path(dir.path().to_owned())
            .with_files_limit(10)
            .with_column_family("markers", configure_markers)
            .with_create_missing_column_families(true)
            .build()
            .unwrap();
        for name in [DEFAULT_COLUMN_FAMILY_NAME, "markers"] {
            let cf = db.cf_handle(name).unwrap();
            let capacity = db.property_int_value_cf(&cf, rocksdb::properties::BLOCK_CACHE_CAPACITY).unwrap();
            assert_eq!(
                capacity,
                Some(implicit),
                "Shared cache capacity for '{name}' differs from RocksDB's default. \
                 If the default changed, update the Self::Default arm in RocksDbPreset::block_cache."
            );
        }
    }

    #[test]
    fn both_families_use_the_configured_cache_budget() {
        const BUDGET: usize = 8 * 1024 * 1024;
        for preset in [RocksDbPreset::Default, RocksDbPreset::LowIo, RocksDbPreset::Hdd] {
            let dir = get_kaspa_tempdir();
            let db = ConnBuilder::default()
                .with_db_path(dir.path().to_owned())
                .with_files_limit(10)
                .with_preset(preset)
                .with_cache_budget(Some(BUDGET))
                .with_column_family("markers", configure_markers)
                .with_create_missing_column_families(true)
                .build()
                .unwrap();
            for name in [DEFAULT_COLUMN_FAMILY_NAME, "markers"] {
                let cf = db.cf_handle(name).unwrap();
                let capacity = db.property_int_value_cf(&cf, rocksdb::properties::BLOCK_CACHE_CAPACITY).unwrap();
                assert_eq!(capacity, Some(BUDGET as u64), "{preset} {name}");
            }
        }
    }

    #[test]
    fn adding_a_family_requires_an_explicit_upgrade() {
        let dir = get_kaspa_tempdir();
        let builder = || ConnBuilder::default().with_db_path(dir.path().to_owned()).with_files_limit(10);
        builder().build().unwrap().put(b"k", b"legacy").unwrap();

        let registered = || builder().with_create_if_missing(false).with_column_family("markers", configure_markers);
        assert!(matches!(registered().build(), Err(DbOpenError::RocksDb(_))));
        assert!(builder().build().unwrap().cf_handle("markers").is_none());

        let db = registered().with_create_missing_column_families(true).build().unwrap();
        assert_eq!(db.get(b"k").unwrap().unwrap(), b"legacy");
        assert!(db.cf_handle("markers").is_some());
        drop(db);
        assert!(registered().build().unwrap().cf_handle("markers").is_some());
    }
}

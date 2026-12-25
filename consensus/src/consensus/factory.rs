#[cfg(feature = "devnet-prealloc")]
use super::utxo_set_override::{set_genesis_utxo_commitment_from_config, set_initial_utxo_set};
use super::{Consensus, ctl::Ctl};
use crate::{model::stores::U64Key, pipeline::ProcessingCounters};
use itertools::Itertools;
use kaspa_consensus_core::{api::ConsensusApi, config::Config, mining_rules::MiningRules};
use kaspa_consensus_notify::root::ConsensusNotificationRoot;
use kaspa_consensusmanager::{ConsensusFactory, ConsensusInstance, DynConsensusCtl, SessionLock};
use kaspa_core::{debug, time::unix_now, warn};
use kaspa_database::{
    prelude::{
        BatchDbWriter, CachePolicy, CachedDbAccess, CachedDbItem, DB, DirectDbWriter, RocksDbPreset, StoreError, StoreResult,
        StoreResultExt, delete_wal_subdir,
    },
    registry::DatabaseStorePrefixes,
};

use kaspa_txscript::caches::TxScriptCacheCounters;
use kaspa_utils::mem_size::MemSizeEstimator;
use parking_lot::RwLock;
use rocksdb::WriteBatch;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    error::Error,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Serialize, Deserialize, Clone)]
pub struct ConsensusEntry {
    key: u64,
    directory_name: String,
    creation_timestamp: u64,
}

impl MemSizeEstimator for ConsensusEntry {}

impl ConsensusEntry {
    pub fn new(key: u64, directory_name: String, creation_timestamp: u64) -> Self {
        Self { key, directory_name, creation_timestamp }
    }

    pub fn from_key(key: u64) -> Self {
        Self { key, directory_name: format!("consensus-{:0>3}", key), creation_timestamp: unix_now() }
    }
}

pub enum ConsensusEntryType {
    Existing(ConsensusEntry),
    New(ConsensusEntry),
}

#[derive(Serialize, Deserialize, Clone)]
pub struct MultiConsensusMetadata {
    current_consensus_key: Option<u64>,
    staging_consensus_key: Option<u64>,
    /// Max key used for a consensus entry
    max_key_used: u64,
    /// Memorizes whether this node was recently an archive node
    is_archival_node: bool,
    /// General serialized properties to be used cross DB versions
    props: HashMap<Vec<u8>, Vec<u8>>,
    /// The DB scheme version
    version: u32,
}

pub const LATEST_DB_VERSION: u32 = 7;
impl Default for MultiConsensusMetadata {
    fn default() -> Self {
        Self {
            current_consensus_key: Default::default(),
            staging_consensus_key: Default::default(),
            max_key_used: Default::default(),
            is_archival_node: Default::default(),
            props: Default::default(),
            version: LATEST_DB_VERSION,
        }
    }
}

#[derive(Clone)]
pub struct MultiConsensusManagementStore {
    db: Arc<DB>,
    entries: CachedDbAccess<U64Key, ConsensusEntry>,
    metadata: CachedDbItem<MultiConsensusMetadata>,
}

impl MultiConsensusManagementStore {
    pub fn new(db: Arc<DB>) -> Self {
        let mut store = Self::new_readonly(db);
        store.init();
        store
    }

    pub fn new_readonly(db: Arc<DB>) -> Self {
        Self {
            db: db.clone(),
            entries: CachedDbAccess::new(db.clone(), CachePolicy::Count(16), DatabaseStorePrefixes::ConsensusEntries.into()),
            metadata: CachedDbItem::new(db, DatabaseStorePrefixes::MultiConsensusMetadata.into()),
        }
    }

    fn init(&mut self) {
        if self.metadata.read().optional().unwrap().is_none() {
            let mut batch = WriteBatch::default();
            let metadata = MultiConsensusMetadata::default();
            self.metadata.write(BatchDbWriter::new(&mut batch), &metadata).unwrap();
            self.db.write(batch).unwrap();
        }
    }

    /// The directory name of the active consensus, if one exists. None otherwise
    pub fn active_consensus_dir_name(&self) -> StoreResult<Option<String>> {
        let metadata = self.metadata.read()?;
        match metadata.current_consensus_key {
            Some(key) => Ok(Some(self.entries.read(key.into())?.directory_name)),
            None => Ok(None),
        }
    }

    /// The entry type signifies whether the returned entry is an existing/new consensus
    pub fn active_consensus_entry(&mut self) -> StoreResult<ConsensusEntryType> {
        let mut metadata = self.metadata.read()?;
        match metadata.current_consensus_key {
            Some(key) => Ok(ConsensusEntryType::Existing(self.entries.read(key.into())?)),
            None => {
                metadata.max_key_used += 1; // Capture the slot
                let key = metadata.max_key_used;
                self.metadata.write(DirectDbWriter::new(&self.db), &metadata)?;
                Ok(ConsensusEntryType::New(ConsensusEntry::from_key(key)))
            }
        }
    }

    // This function assumes metadata is already set
    pub fn staging_consensus_entry(&mut self) -> Option<ConsensusEntry> {
        let metadata = self.metadata.read().unwrap();
        match metadata.staging_consensus_key {
            Some(key) => Some(self.entries.read(key.into()).unwrap()),
            None => None,
        }
    }

    pub fn save_new_active_consensus(&mut self, entry: ConsensusEntry) -> StoreResult<()> {
        let key = entry.key;
        if self.entries.has(key.into())? {
            return Err(StoreError::KeyAlreadyExists(format!("{key}")));
        }
        let mut batch = WriteBatch::default();
        self.entries.write(BatchDbWriter::new(&mut batch), key.into(), entry)?;
        self.metadata.update(BatchDbWriter::new(&mut batch), |mut data| {
            data.current_consensus_key = Some(key);
            data
        })?;
        self.db.write(batch)?;
        Ok(())
    }

    pub fn new_staging_consensus_entry(&mut self) -> StoreResult<ConsensusEntry> {
        let mut metadata = self.metadata.read()?;

        metadata.max_key_used += 1;
        let new_key = metadata.max_key_used;
        metadata.staging_consensus_key = Some(new_key);
        let new_entry = ConsensusEntry::from_key(new_key);

        let mut batch = WriteBatch::default();
        self.metadata.write(BatchDbWriter::new(&mut batch), &metadata)?;
        self.entries.write(BatchDbWriter::new(&mut batch), new_key.into(), new_entry.clone())?;
        self.db.write(batch)?;

        Ok(new_entry)
    }

    pub fn commit_staging_consensus(&mut self) -> StoreResult<()> {
        self.metadata.update(DirectDbWriter::new(&self.db), |mut data| {
            assert!(data.staging_consensus_key.is_some());
            data.current_consensus_key = data.staging_consensus_key.take();
            data
        })?;
        Ok(())
    }

    pub fn cancel_staging_consensus(&mut self) -> StoreResult<()> {
        self.metadata.update(DirectDbWriter::new(&self.db), |mut data| {
            data.staging_consensus_key = None;
            data
        })?;
        Ok(())
    }

    fn iterator(&self) -> impl Iterator<Item = Result<ConsensusEntry, Box<dyn Error>>> + '_ {
        self.entries.iterator().map(|iter_result| match iter_result {
            Ok((_, entry)) => Ok(entry),
            Err(e) => Err(e),
        })
    }

    fn iterate_inactive_entries(&self) -> impl Iterator<Item = Result<ConsensusEntry, Box<dyn Error>>> + '_ {
        let current_consensus_key = self.metadata.read().unwrap().current_consensus_key;
        self.iterator().filter(move |entry_result| {
            if let Ok(entry) = entry_result {
                return Some(entry.key) != current_consensus_key;
            }

            true
        })
    }

    fn delete_entry(&mut self, entry: ConsensusEntry) -> StoreResult<()> {
        self.entries.delete(DirectDbWriter::new(&self.db), entry.key.into())
    }

    pub fn is_archival_node(&self) -> StoreResult<bool> {
        match self.metadata.read() {
            Ok(data) => Ok(data.is_archival_node),
            Err(StoreError::KeyNotFound(_)) => Ok(false),
            Err(err) => Err(err),
        }
    }

    pub fn set_is_archival_node(&mut self, is_archival_node: bool) {
        let mut metadata = self.metadata.read().unwrap();
        if metadata.is_archival_node != is_archival_node {
            metadata.is_archival_node = is_archival_node;
            self.metadata.write(DirectDbWriter::new(&self.db), &metadata).unwrap();
        }
    }

    /// Returns the current version of this database
    pub fn version(&self) -> StoreResult<u32> {
        match self.metadata.read() {
            Ok(data) => Ok(data.version),
            Err(err) => Err(err),
        }
    }

    /// Set the database version to a different one
    pub fn set_version(&mut self, version: u32) -> StoreResult<()> {
        self.metadata.update(DirectDbWriter::new(&self.db), |mut data| {
            data.version = version;
            data
        })?;
        Ok(())
    }

    pub fn should_upgrade(&self) -> StoreResult<bool> {
        match self.metadata.read() {
            Ok(data) => Ok(data.version != LATEST_DB_VERSION),
            Err(StoreError::KeyNotFound(_)) => Ok(false),
            Err(err) => Err(err),
        }
    }
}

pub struct Factory {
    management_store: Arc<RwLock<MultiConsensusManagementStore>>,
    config: Config,
    db_root_dir: PathBuf,
    db_parallelism: usize,
    notification_root: Arc<ConsensusNotificationRoot>,
    counters: Arc<ProcessingCounters>,
    tx_script_cache_counters: Arc<TxScriptCacheCounters>,
    fd_budget: i32,
    mining_rules: Arc<MiningRules>,
    rocksdb_preset: RocksDbPreset,
    rocksdb_mem_budget: usize,
    wal_dir: Option<PathBuf>,
    cache_budget: Option<usize>,
}

impl Factory {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        management_db: Arc<DB>,
        config: &Config,
        db_root_dir: PathBuf,
        db_parallelism: usize,
        notification_root: Arc<ConsensusNotificationRoot>,
        counters: Arc<ProcessingCounters>,
        tx_script_cache_counters: Arc<TxScriptCacheCounters>,
        fd_budget: i32,
        mining_rules: Arc<MiningRules>,
        rocksdb_preset: RocksDbPreset,
        rocksdb_mem_budget: usize,
        wal_dir: Option<PathBuf>,
        cache_budget: Option<usize>,
    ) -> Self {
        assert!(fd_budget > 0, "fd_budget has to be positive");
        let mut config = config.clone();
        #[cfg(feature = "devnet-prealloc")]
        set_genesis_utxo_commitment_from_config(&mut config);
        config.process_genesis = false;
        let management_store = Arc::new(RwLock::new(MultiConsensusManagementStore::new(management_db)));
        management_store.write().set_is_archival_node(config.is_archival);
        let factory = Self {
            management_store,
            config,
            db_root_dir,
            db_parallelism,
            notification_root,
            counters,
            tx_script_cache_counters,
            fd_budget,
            mining_rules,
            rocksdb_preset,
            rocksdb_mem_budget,
            wal_dir,
            cache_budget,
        };
        factory.delete_inactive_consensus_entries();
        factory
    }

    /// Deletes the WAL subdirectory of a new consensus DB about to be created at `dir`, if the DB does not exist yet.
    /// Such a subdirectory is left over by a deleted DB of the same name (e.g. by older versions, which did not
    /// delete WAL subdirectories), and RocksDB refuses to create a new DB over its log files.
    fn delete_stale_wal_subdir(&self, dir: &Path) {
        if !dir.exists() {
            delete_wal_subdir(self.wal_dir.as_deref(), dir).unwrap();
        }
    }
}

impl ConsensusFactory for Factory {
    fn new_active_consensus(&self) -> (ConsensusInstance, DynConsensusCtl) {
        assert!(!self.notification_root.is_closed());

        let mut config = self.config.clone();
        let mut is_new_consensus = false;
        let entry = match self.management_store.write().active_consensus_entry().unwrap() {
            ConsensusEntryType::Existing(entry) => {
                config.process_genesis = false;
                entry
            }
            ConsensusEntryType::New(entry) => {
                // Configure to process genesis only if this is a brand new consensus
                config.process_genesis = true;
                is_new_consensus = true;
                entry
            }
        };

        let dir = self.db_root_dir.join(entry.directory_name.clone());
        if is_new_consensus {
            self.delete_stale_wal_subdir(&dir);
        }
        let db = kaspa_database::prelude::ConnBuilder::default()
            .with_db_path(dir)
            .with_parallelism(self.db_parallelism)
            .with_files_limit(self.fd_budget / 2) // active and staging consensuses should have equal budgets
            .with_preset(self.rocksdb_preset)
            .with_mem_budget(self.rocksdb_mem_budget)
            .with_wal_dir(self.wal_dir.clone())
            .with_cache_budget(self.cache_budget)
            .build()
            .unwrap();

        let session_lock = SessionLock::new();
        let consensus = Arc::new(Consensus::new(
            db.clone(),
            Arc::new(config),
            session_lock.clone(),
            self.notification_root.clone(),
            self.counters.clone(),
            self.tx_script_cache_counters.clone(),
            entry.creation_timestamp,
            self.mining_rules.clone(),
        ));

        // We write the new active entry only once the instance was created successfully.
        // This way we can safely avoid processing genesis in future process runs
        if is_new_consensus {
            #[cfg(feature = "devnet-prealloc")]
            set_initial_utxo_set(&self.config.initial_utxo_set, consensus.clone(), self.config.params.genesis.hash);
            self.management_store.write().save_new_active_consensus(entry).unwrap();
        }

        (ConsensusInstance::new(session_lock, consensus.clone()), Arc::new(Ctl::new(self.management_store.clone(), db, consensus)))
    }

    fn new_staging_consensus(&self) -> (ConsensusInstance, DynConsensusCtl) {
        assert!(!self.notification_root.is_closed());

        let entry = self.management_store.write().new_staging_consensus_entry().unwrap();
        let dir = self.db_root_dir.join(entry.directory_name);
        self.delete_stale_wal_subdir(&dir);
        let db = kaspa_database::prelude::ConnBuilder::default()
            .with_db_path(dir)
            .with_parallelism(self.db_parallelism)
            .with_files_limit(self.fd_budget / 2) // active and staging consensuses should have equal budgets
            .with_preset(self.rocksdb_preset)
            .with_mem_budget(self.rocksdb_mem_budget)
            .with_wal_dir(self.wal_dir.clone())
            .with_cache_budget(self.cache_budget)
            .build()
            .unwrap();

        let session_lock = SessionLock::new();
        let consensus = Arc::new(Consensus::new(
            db.clone(),
            Arc::new(self.config.to_builder().skip_adding_genesis().build()),
            session_lock.clone(),
            self.notification_root.clone(),
            self.counters.clone(),
            self.tx_script_cache_counters.clone(),
            entry.creation_timestamp,
            self.mining_rules.clone(),
        ));

        // The default for the body_missing_anticone_set is an empty vector, which corresponds precisely to the state before a consensus commit.
        // The default value for the pruning_utxoset_stable_flag is true, but a staging consensus does not have a utxo and hence the flag is dropped explicitly.
        consensus.set_pruning_utxoset_stable_flag(false);
        consensus.set_pruning_smt_stable_flag(false);

        (ConsensusInstance::new(session_lock, consensus.clone()), Arc::new(Ctl::new(self.management_store.clone(), db, consensus)))
    }

    fn close(&self) {
        debug!("Consensus factory: closing");
        self.notification_root.close();
    }

    fn delete_inactive_consensus_entries(&self) {
        // Staging entry is deleted also by archival nodes since it represents non-final data
        self.delete_staging_entry();

        if self.config.is_archival {
            return;
        }

        let mut write_guard = self.management_store.write();
        let entries_to_delete = write_guard
            .iterate_inactive_entries()
            .filter_map(|entry_result| {
                let entry = entry_result.unwrap();
                let dir = self.db_root_dir.join(entry.directory_name.clone());
                // Also delete the WAL subdirectory when the DB directory is already gone, completing an earlier partial delete
                let result = if dir.exists() { fs::remove_dir_all(&dir) } else { Ok(()) }
                    .and_then(|_| delete_wal_subdir(self.wal_dir.as_deref(), &dir));
                match result {
                    Ok(_) => Some(entry),
                    Err(e) => {
                        warn!("Error deleting consensus entry {}: {}", entry.key, e);
                        None
                    }
                }
            })
            .collect_vec();

        for entry in entries_to_delete {
            write_guard.delete_entry(entry).unwrap();
        }
    }

    fn delete_staging_entry(&self) {
        let mut write_guard = self.management_store.write();
        if let Some(entry) = write_guard.staging_consensus_entry() {
            let dir = self.db_root_dir.join(entry.directory_name.clone());
            match fs::remove_dir_all(&dir).and_then(|_| delete_wal_subdir(self.wal_dir.as_deref(), &dir)) {
                Ok(_) => {
                    write_guard.delete_entry(entry).unwrap();
                }
                Err(e) => {
                    warn!("Error deleting staging consensus entry {}: {}", entry.key, e);
                }
            };
            write_guard.cancel_staging_consensus().unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Factory, MultiConsensusManagementStore};
    use kaspa_consensus_core::config::{ConfigBuilder, params::DEVNET_PARAMS};
    use kaspa_consensus_notify::{notification::Notification, root::ConsensusNotificationRoot};
    use kaspa_consensusmanager::ConsensusFactory;
    use kaspa_database::{
        prelude::{ConnBuilder, RocksDbPreset},
        utils::get_kaspa_tempdir,
    };
    use std::{collections::HashSet, fs, path::Path, sync::Arc};

    /// Returns a factory and the receiver of its notification channel, which has to be kept for the factory to stay open
    fn new_factory(db_root_dir: &Path, meta_db_dir: &Path, wal_dir: &Path) -> (Factory, async_channel::Receiver<Notification>) {
        let meta_db = ConnBuilder::default().with_db_path(meta_db_dir.to_owned()).with_files_limit(5).build().unwrap();
        let (notification_sender, notification_receiver) = async_channel::unbounded();
        let factory = Factory::new(
            meta_db,
            &ConfigBuilder::new(DEVNET_PARAMS).build(),
            db_root_dir.to_owned(),
            1,
            Arc::new(ConsensusNotificationRoot::new(notification_sender)),
            Default::default(),
            Default::default(),
            20,
            Default::default(),
            RocksDbPreset::Default,
            RocksDbPreset::Default.mem_budget(1.0),
            Some(wal_dir.to_owned()),
            None,
        );
        (factory, notification_receiver)
    }

    #[test]
    fn test_deleting_consensus_entries_deletes_their_wal_subdirs() {
        let tempdir = get_kaspa_tempdir();
        let (db_root_dir, wal_dir) = (tempdir.path().join("consensus"), tempdir.path().join("wal"));
        let (factory, _notification_receiver) = new_factory(&db_root_dir, &tempdir.path().join("meta"), &wal_dir);
        let wal_subdirs = || fs::read_dir(&wal_dir).unwrap().map(|entry| entry.unwrap().file_name()).collect::<HashSet<_>>();

        // The first active consensus becomes inactive once a staging consensus is committed,
        // and a second staging consensus is left uncommitted
        let first = factory.new_active_consensus();
        let committed = factory.new_staging_consensus();
        factory.management_store.write().commit_staging_consensus().unwrap();
        let uncommitted = factory.new_staging_consensus();
        drop((first, committed, uncommitted));
        assert_eq!(wal_subdirs().len(), 3);

        factory.delete_staging_entry();
        factory.delete_inactive_consensus_entries();

        let active_dir = db_root_dir.join(factory.management_store.read().active_consensus_dir_name().unwrap().unwrap());
        assert_eq!(
            fs::read_dir(&db_root_dir).unwrap().map(|entry| entry.unwrap().path()).collect::<Vec<_>>(),
            vec![active_dir.clone()]
        );
        assert_eq!(wal_subdirs(), HashSet::from([active_dir.file_name().unwrap().to_owned()]));
    }

    #[test]
    fn test_new_consensus_deletes_stale_wal_subdir() {
        let tempdir = get_kaspa_tempdir();
        let (db_root_dir, wal_dir) = (tempdir.path().join("consensus"), tempdir.path().join("wal"));

        // A consensus DB deleted without its WAL subdirectory, as older versions did, leaves log files behind
        // under a directory name that a reset DB reuses for its first consensus
        let (factory, _notification_receiver) = new_factory(&db_root_dir, &tempdir.path().join("meta"), &wal_dir);
        let first_dir = db_root_dir.join(factory.management_store.write().new_staging_consensus_entry().unwrap().directory_name);
        drop(factory);
        let db = ConnBuilder::default()
            .with_db_path(first_dir.clone())
            .with_files_limit(5)
            .with_wal_dir(Some(wal_dir.clone()))
            .build()
            .unwrap();
        db.put(b"key", b"value").unwrap();
        drop(db);
        fs::remove_dir_all(&db_root_dir).unwrap();

        // A reset DB starts over with the same directory name for its first consensus
        let (factory, _notification_receiver) = new_factory(&db_root_dir, &tempdir.path().join("reset-meta"), &wal_dir);
        let (instance, _ctl) = factory.new_active_consensus();
        assert_eq!(db_root_dir.join(factory.management_store.read().active_consensus_dir_name().unwrap().unwrap()), first_dir);
        drop(instance);
    }

    #[test]
    fn archival_node_flag_persists_after_reopen() {
        let db_tempdir = get_kaspa_tempdir();
        let db_path = db_tempdir.path().to_owned();
        let db = ConnBuilder::default().with_db_path(db_path.clone()).with_files_limit(10).build().unwrap();
        let mut store = MultiConsensusManagementStore::new(db.clone());

        store.set_is_archival_node(true);
        assert!(store.is_archival_node().unwrap());
        drop(store);
        drop(db);

        let db = ConnBuilder::default().with_db_path(db_path).with_create_if_missing(false).with_files_limit(10).build().unwrap();
        let store = MultiConsensusManagementStore::new_readonly(db.clone());

        assert!(store.is_archival_node().unwrap());
        drop(store);
        drop(db);
    }
}

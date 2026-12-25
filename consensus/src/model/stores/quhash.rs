// TODO(QuHash): Switch these stores to RocksDB and keep the memory backend for tests.
pub type BlockQueueStore = kaspa_quhash_store::memory::MemoryBlockQueueStore;
pub type FrameDataStore = kaspa_quhash_store::memory::MemoryFrameDataStore;
pub type ActiveFrameStore = kaspa_quhash_store::memory::MemoryActiveFrameStore;
pub type SpendSetStore = kaspa_quhash_store::memory::MemorySpendSetStore;

//! Asset Manager Test Program

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::sync::{Arc, Mutex};
use tracing::info;

// Define error types
#[derive(Debug)]
enum TestError {
    Io(io::Error),
    Format(String),
    Other(String),
}

impl From<io::Error> for TestError {
    fn from(err: io::Error) -> Self {
        TestError::Io(err)
    }
}

impl std::fmt::Display for TestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TestError::Io(err) => write!(f, "IO Error: {}", err),
            TestError::Format(msg) => write!(f, "Format Error: {}", msg),
            TestError::Other(msg) => write!(f, "Other Error: {}", msg),
        }
    }
}

impl std::error::Error for TestError {}

type TestResult<T> = Result<T, TestError>;

/// Simplified Asset Manager for testing
struct AssetManager {
    cache: Mutex<HashMap<String, Arc<()>>>,
}

impl AssetManager {
    /// Create a new asset manager
    fn new() -> Self {
        Self {
            cache: Mutex::new(HashMap::new()),
        }
    }

    /// Simulate loading world map
    fn load_world_map(&self, path: &Path) -> TestResult<Arc<WorldMap>> {
        let path_str = path.to_string_lossy().to_string();
        info!("Loading world map: {}", path_str);

        if !path.exists() {
            return Err(TestError::Other(format!("File not found: {}", path_str)));
        }

        // Read file header
        let mut file = File::open(path)?;
        let mut header_buf = [0u8; 32];
        file.read_exact(&mut header_buf)?;

        // Check magic number
        let magic = &header_buf[0..4];
        if magic != b"RPXM" {
            return Err(TestError::Format(format!(
                "Not a valid world map file: {}",
                path_str
            )));
        }

        // Read chunk count
        let chunk_count = u32::from_le_bytes([
            header_buf[12],
            header_buf[13],
            header_buf[14],
            header_buf[15],
        ]);

        // Create world map
        let world_map = Arc::new(WorldMap {
            path: path_str.clone(),
            chunk_count,
        });

        // Add to cache
        let mut cache = self.cache.lock().unwrap();
        cache.insert(path_str, Arc::new(()));

        Ok(world_map)
    }

    /// Simulate loading mob registry
    fn load_mob_registry(&self, path: &Path) -> TestResult<Arc<MobRegistry>> {
        let path_str = path.to_string_lossy().to_string();
        info!("Loading mob registry: {}", path_str);

        if !path.exists() {
            return Err(TestError::Other(format!("File not found: {}", path_str)));
        }

        // Read file header
        let mut file = File::open(path)?;
        let mut header_buf = [0u8; 32];
        file.read_exact(&mut header_buf)?;

        // Check magic number
        let magic = &header_buf[0..4];
        if magic != b"RPXA" {
            return Err(TestError::Format(format!(
                "Not a valid mob registry file: {}",
                path_str
            )));
        }

        // Read chunk count
        let chunk_count = u32::from_le_bytes([
            header_buf[12],
            header_buf[13],
            header_buf[14],
            header_buf[15],
        ]);

        // Create mob registry
        let mob_registry = Arc::new(MobRegistry {
            path: path_str.clone(),
            chunk_count,
        });

        // Add to cache
        let mut cache = self.cache.lock().unwrap();
        cache.insert(path_str, Arc::new(()));

        Ok(mob_registry)
    }

    /// Simulate loading physics traits
    fn load_physics_traits(&self, path: &Path) -> TestResult<Arc<PhysicsTraits>> {
        let path_str = path.to_string_lossy().to_string();
        info!("Loading physics traits: {}", path_str);

        if !path.exists() {
            return Err(TestError::Other(format!("File not found: {}", path_str)));
        }

        // Read file header
        let mut file = File::open(path)?;
        let mut header_buf = [0u8; 32];
        file.read_exact(&mut header_buf)?;

        // Check magic number
        let magic = &header_buf[0..4];
        if magic != b"RPXP" {
            return Err(TestError::Format(format!(
                "Not a valid physics traits file: {}",
                path_str
            )));
        }

        // Read chunk count
        let chunk_count = u32::from_le_bytes([
            header_buf[12],
            header_buf[13],
            header_buf[14],
            header_buf[15],
        ]);

        // Create physics traits
        let physics_traits = Arc::new(PhysicsTraits {
            path: path_str.clone(),
            chunk_count,
        });

        // Add to cache
        let mut cache = self.cache.lock().unwrap();
        cache.insert(path_str, Arc::new(()));

        Ok(physics_traits)
    }

    /// Simulate loading string table
    fn load_string_table(&self, path: &Path) -> TestResult<Arc<StringTable>> {
        let path_str = path.to_string_lossy().to_string();
        info!("Loading string table: {}", path_str);

        if !path.exists() {
            return Err(TestError::Other(format!("File not found: {}", path_str)));
        }

        // Read file header
        let mut file = File::open(path)?;
        let mut header_buf = [0u8; 32];
        file.read_exact(&mut header_buf)?;

        // Check magic number
        let magic = &header_buf[0..4];
        if magic != b"RPXS" {
            return Err(TestError::Format(format!(
                "Not a valid string table file: {}",
                path_str
            )));
        }

        // Read chunk count
        let chunk_count = u32::from_le_bytes([
            header_buf[12],
            header_buf[13],
            header_buf[14],
            header_buf[15],
        ]);

        // Create string table
        let string_table = Arc::new(StringTable {
            path: path_str.clone(),
            chunk_count,
        });

        // Add to cache
        let mut cache = self.cache.lock().unwrap();
        cache.insert(path_str, Arc::new(()));

        Ok(string_table)
    }

    /// Clear cache
    fn clear_cache(&self) {
        let mut cache = self.cache.lock().unwrap();
        cache.clear();
        info!("Cache cleared");
    }

    /// Remove resource from cache
    fn remove_from_cache(&self, path: &Path) {
        let path_str = path.to_string_lossy().to_string();
        let mut cache = self.cache.lock().unwrap();
        if cache.remove(&path_str).is_some() {
            info!("Resource removed from cache: {}", path_str);
        }
    }

    /// Get cache size
    fn cache_size(&self) -> usize {
        let cache = self.cache.lock().unwrap();
        cache.len()
    }
}

/// Simplified world map
struct WorldMap {
    path: String,
    chunk_count: u32,
}

impl WorldMap {
    /// Get block count
    fn block_count(&self) -> u32 {
        self.chunk_count
    }

    /// Simulate getting a map block by ID
    fn get_block(&self, block_id: u32) -> TestResult<MapBlock> {
        if block_id >= self.chunk_count {
            return Err(TestError::Other(format!(
                "Block ID out of range: {}",
                block_id
            )));
        }

        // Simulate block data
        Ok(MapBlock {
            id: block_id,
            x: block_id % 8,
            y: block_id / 8,
            terrain_ids: [[1, 2, 3, 4, 5, 6, 7, 8]; 8],
            heights: [[10, 20, 30, 40, 50, 60, 70, 80]; 8],
        })
    }

    /// Simulate getting a link table entry for a block ID
    fn get_link_entry(&self, block_id: u32) -> Option<MapTranslationEntry> {
        if block_id >= self.chunk_count {
            return None;
        }

        // Simulate link table entry
        Some(MapTranslationEntry {
            rpx_chunk_index: block_id,
            offset_in_chunk: 0,
        })
    }
}

/// Simplified map block
struct MapBlock {
    id: u32,
    x: u32,
    y: u32,
    terrain_ids: [[u16; 8]; 8],
    heights: [[i8; 8]; 8],
}

/// Simplified map translation entry
struct MapTranslationEntry {
    rpx_chunk_index: u32,
    offset_in_chunk: u16,
}

/// Simplified mob registry
struct MobRegistry {
    path: String,
    chunk_count: u32,
}

impl MobRegistry {
    /// Get chunk count
    fn chunk_count(&self) -> u32 {
        self.chunk_count
    }

    /// Simulate getting a chunk by index
    fn get_chunk(&self, index: u32) -> TestResult<Vec<u8>> {
        if index >= self.chunk_count {
            return Err(TestError::Other(format!(
                "Chunk index out of range: {}",
                index
            )));
        }

        // Simulate chunk data
        Ok(vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10])
    }

    /// Simulate getting and decompressing a chunk by index
    fn get_decompressed_chunk(&self, index: u32) -> TestResult<Vec<u8>> {
        if index >= self.chunk_count {
            return Err(TestError::Other(format!(
                "Chunk index out of range: {}",
                index
            )));
        }

        // Simulate decompressed data
        Ok(vec![10, 20, 30, 40, 50, 60, 70, 80, 90, 100])
    }

    /// Simulate getting original ID for an internal ID
    fn get_original_id(&self, internal_id: u32) -> Option<u16> {
        if internal_id >= 10 {
            return None;
        }

        // Simulate original ID
        Some((internal_id * 2) as u16)
    }

    /// Simulate getting a link table entry for an internal ID
    fn get_link_entry(&self, internal_id: u32) -> Option<IdTranslationEntry> {
        if internal_id >= 10 {
            return None;
        }

        // Simulate link table entry
        Some(IdTranslationEntry {
            original_client_id: (internal_id * 2) as u16,
            client_type_flags: 1,
        })
    }
}

/// Simplified ID translation entry
struct IdTranslationEntry {
    original_client_id: u16,
    client_type_flags: u8,
}

/// Simplified physics traits
struct PhysicsTraits {
    path: String,
    chunk_count: u32,
}

impl PhysicsTraits {
    /// Get chunk count
    fn chunk_count(&self) -> u32 {
        self.chunk_count
    }

    /// Simulate getting a chunk by index
    fn get_chunk(&self, index: u32) -> TestResult<Vec<u8>> {
        if index >= self.chunk_count {
            return Err(TestError::Other(format!(
                "Chunk index out of range: {}",
                index
            )));
        }

        // Simulate chunk data
        Ok(vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10])
    }

    /// Simulate getting and decompressing a chunk by index
    fn get_decompressed_chunk(&self, index: u32) -> TestResult<Vec<u8>> {
        if index >= self.chunk_count {
            return Err(TestError::Other(format!(
                "Chunk index out of range: {}",
                index
            )));
        }

        // Simulate decompressed data
        Ok(vec![10, 20, 30, 40, 50, 60, 70, 80, 90, 100])
    }
}

/// Simplified string table
struct StringTable {
    path: String,
    chunk_count: u32,
}

impl StringTable {
    /// Get chunk count
    fn chunk_count(&self) -> u32 {
        self.chunk_count
    }

    /// Simulate getting a chunk by index
    fn get_chunk(&self, index: u32) -> TestResult<Vec<u8>> {
        if index >= self.chunk_count {
            return Err(TestError::Other(format!(
                "Chunk index out of range: {}",
                index
            )));
        }

        // Simulate chunk data
        Ok(vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10])
    }

    /// Simulate getting and decompressing a chunk by index
    fn get_decompressed_chunk(&self, index: u32) -> TestResult<Vec<u8>> {
        if index >= self.chunk_count {
            return Err(TestError::Other(format!(
                "Chunk index out of range: {}",
                index
            )));
        }

        // Simulate decompressed data
        Ok(vec![10, 20, 30, 40, 50, 60, 70, 80, 90, 100])
    }
}

fn main() -> TestResult<()> {
    // Initialize logger
    tracing_subscriber::fmt()
        .with_env_filter("test_asset_manager=debug")
        .init();

    info!("Starting asset manager test...");

    // Create asset manager
    let asset_manager = AssetManager::new();

    // Test loading world map
    test_world_map(&asset_manager)?;

    // Test loading mob registry
    test_mob_registry(&asset_manager)?;

    // Test loading physics traits
    test_physics_traits(&asset_manager)?;

    // Test loading string table
    test_string_table(&asset_manager)?;

    // Test cache management
    test_cache_management(&asset_manager)?;

    info!("Asset manager test completed!");

    Ok(())
}

/// Test loading world map
fn test_world_map(asset_manager: &AssetManager) -> TestResult<()> {
    let path = Path::new("data/world-map.rpx");
    info!("Testing world map loading: {:?}", path);

    if !path.exists() {
        info!("File does not exist, skipping test");
        return Ok(());
    }

    let world_map = asset_manager.load_world_map(path)?;
    info!("World map block count: {}", world_map.block_count());

    // Test reading first 3 blocks
    let max_blocks = 3.min(world_map.block_count());
    for i in 0..max_blocks {
        let block = world_map.get_block(i)?;
        info!(
            "Block {}: Coordinates ({}, {}), Size 8x8",
            block.id, block.x, block.y
        );

        // Show first cell terrain ID and height
        info!(
            "  First cell: Terrain ID = {}, Height = {}",
            block.terrain_ids[0][0], block.heights[0][0]
        );

        // Check link table
        if let Some(entry) = world_map.get_link_entry(i) {
            info!(
                "  Link table entry: Chunk index = {}, Offset = {}",
                entry.rpx_chunk_index, entry.offset_in_chunk
            );
        }
    }

    info!("World map test completed");
    Ok(())
}

/// Test loading mob registry
fn test_mob_registry(asset_manager: &AssetManager) -> TestResult<()> {
    let path = Path::new("data/mob-registry.rpx");
    info!("Testing mob registry loading: {:?}", path);

    if !path.exists() {
        info!("File does not exist, skipping test");
        return Ok(());
    }

    let mob_registry = asset_manager.load_mob_registry(path)?;
    info!("Mob registry chunk count: {}", mob_registry.chunk_count());

    // Test reading first chunk
    if mob_registry.chunk_count() > 0 {
        let chunk = mob_registry.get_chunk(0)?;
        info!("First chunk size: {} bytes", chunk.len());

        let decompressed = mob_registry.get_decompressed_chunk(0)?;
        info!("Decompressed size: {} bytes", decompressed.len());

        // Show first 16 bytes (if any)
        if !decompressed.is_empty() {
            let preview_size = 16.min(decompressed.len());
            let preview = &decompressed[0..preview_size];
            info!("Data preview: {:?}", preview);
        }

        // Test ID mapping
        for i in 0..5 {
            if let Some(original_id) = mob_registry.get_original_id(i) {
                info!("Internal ID {} maps to original ID: {}", i, original_id);

                if let Some(entry) = mob_registry.get_link_entry(i) {
                    info!("  Type flags: {}", entry.client_type_flags);
                }
            }
        }
    }

    info!("Mob registry test completed");
    Ok(())
}

/// Test loading physics traits
fn test_physics_traits(asset_manager: &AssetManager) -> TestResult<()> {
    let path = Path::new("data/physics-traits.rpx");
    info!("Testing physics traits loading: {:?}", path);

    if !path.exists() {
        info!("File does not exist, skipping test");
        return Ok(());
    }

    let physics_traits = asset_manager.load_physics_traits(path)?;
    info!(
        "Physics traits chunk count: {}",
        physics_traits.chunk_count()
    );

    // Test reading first chunk
    if physics_traits.chunk_count() > 0 {
        let chunk = physics_traits.get_chunk(0)?;
        info!("First chunk size: {} bytes", chunk.len());

        let decompressed = physics_traits.get_decompressed_chunk(0)?;
        info!("Decompressed size: {} bytes", decompressed.len());

        // Show first 16 bytes (if any)
        if !decompressed.is_empty() {
            let preview_size = 16.min(decompressed.len());
            let preview = &decompressed[0..preview_size];
            info!("Data preview: {:?}", preview);
        }
    }

    info!("Physics traits test completed");
    Ok(())
}

/// Test loading string table
fn test_string_table(asset_manager: &AssetManager) -> TestResult<()> {
    let path = Path::new("data/string-table.rpx");
    info!("Testing string table loading: {:?}", path);

    if !path.exists() {
        info!("File does not exist, skipping test");
        return Ok(());
    }

    let string_table = asset_manager.load_string_table(path)?;
    info!("String table chunk count: {}", string_table.chunk_count());

    // Test reading first chunk
    if string_table.chunk_count() > 0 {
        let chunk = string_table.get_chunk(0)?;
        info!("First chunk size: {} bytes", chunk.len());

        let decompressed = string_table.get_decompressed_chunk(0)?;
        info!("Decompressed size: {} bytes", decompressed.len());

        // Show first 16 bytes (if any)
        if !decompressed.is_empty() {
            let preview_size = 16.min(decompressed.len());
            let preview = &decompressed[0..preview_size];
            info!("Data preview: {:?}", preview);
        }
    }

    info!("String table test completed");
    Ok(())
}

/// Test cache management
fn test_cache_management(asset_manager: &AssetManager) -> TestResult<()> {
    info!("Testing cache management");

    // Check current cache size
    info!("Current cache size: {}", asset_manager.cache_size());

    // Clear cache
    asset_manager.clear_cache();
    info!("Cache size after clearing: {}", asset_manager.cache_size());

    // Reload resource
    let world_map_path = Path::new("data/world-map.rpx");
    if world_map_path.exists() {
        let _ = asset_manager.load_world_map(world_map_path)?;
        info!(
            "Cache size after reloading world map: {}",
            asset_manager.cache_size()
        );

        // Remove specific resource
        asset_manager.remove_from_cache(world_map_path);
        info!(
            "Cache size after removing world map: {}",
            asset_manager.cache_size()
        );
    }

    info!("Cache management test completed");
    Ok(())
}

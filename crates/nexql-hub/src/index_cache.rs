use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use nexql_index::{DbObjectKind, IndexManifest, IndexStore, JoinGraph, ObjectEntry, TokenIndex};

use crate::error::HubError;

/// In-memory snapshot of one indexed PostgreSQL database.
#[derive(Debug, Clone)]
pub struct CachedDbIndex {
    pub manifest: IndexManifest,
    pub objects: HashMap<String, ObjectEntry>,
    pub tokens: Option<TokenIndex>,
    pub join_graph: Option<JoinGraph>,
}

/// Compact search hit returned for `Cmd+K` object jump and SQL autocomplete.
#[derive(Debug, Clone, PartialEq)]
pub struct FuzzyObjectHit {
    pub ref_name: String,
    pub kind: DbObjectKind,
    pub row_estimate: f64,
    pub score: i64,
}

type IndexCacheMap = HashMap<(String, String), Arc<CachedDbIndex>>;

/// Thread-safe in-memory cache over [`nexql_index::IndexStore`] shards.
#[derive(Clone)]
pub struct IndexCache {
    store: IndexStore,
    entries: Arc<RwLock<IndexCacheMap>>,
}

impl IndexCache {
    pub fn new(store: IndexStore) -> Self {
        Self {
            store,
            entries: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub fn store(&self) -> &IndexStore {
        &self.store
    }

    /// Returns a cached snapshot if present, otherwise loads shards from disk once.
    pub fn load_or_get(
        &self,
        connection_id: &str,
        database: &str,
    ) -> Result<Option<Arc<CachedDbIndex>>, HubError> {
        let key = (connection_id.to_string(), database.to_string());
        if let Ok(guard) = self.entries.read()
            && let Some(hit) = guard.get(&key)
        {
            return Ok(Some(Arc::clone(hit)));
        }

        let base_dir = self.store.base_dir(connection_id, database);
        let Some(manifest) = self.store.read_manifest(&base_dir)? else {
            return Ok(None);
        };

        let mut objects = HashMap::new();
        for shard in &manifest.shards {
            if let Some(entries) = self.store.read_shard_entries(&base_dir, &shard.file)? {
                for (obj_ref, entry) in entries {
                    objects.insert(obj_ref, entry);
                }
            }
        }
        let tokens = self.store.read_tokens(&base_dir, &manifest).ok().flatten();
        let join_graph = self
            .store
            .read_join_graph(&base_dir, &manifest)
            .ok()
            .flatten();

        let snapshot = Arc::new(CachedDbIndex {
            manifest,
            objects,
            tokens,
            join_graph,
        });

        if let Ok(mut guard) = self.entries.write() {
            guard.insert(key, Arc::clone(&snapshot));
        }
        Ok(Some(snapshot))
    }

    /// Drops cached state after DDL or an index rebuild.
    pub fn invalidate(&self, connection_id: &str, database: &str) {
        if let Ok(mut guard) = self.entries.write() {
            guard.remove(&(connection_id.to_string(), database.to_string()));
        }
    }

    /// Sub-millisecond fuzzy object search over cached `objects` keys.
    pub fn fuzzy_search(
        &self,
        connection_id: &str,
        database: &str,
        query: &str,
        limit: usize,
    ) -> Result<Vec<FuzzyObjectHit>, HubError> {
        let Some(cached) = self.load_or_get(connection_id, database)? else {
            return Ok(Vec::new());
        };
        let q = query.trim().to_ascii_lowercase();
        let mut scored: Vec<FuzzyObjectHit> = cached
            .objects
            .iter()
            .filter_map(|(ref_name, entry)| {
                let score = fuzzy_score(&q, &ref_name.to_ascii_lowercase())?;
                Some(FuzzyObjectHit {
                    ref_name: ref_name.clone(),
                    kind: entry.kind,
                    row_estimate: entry.row_estimate,
                    score,
                })
            })
            .collect();

        scored.sort_by(|a, b| {
            b.score
                .cmp(&a.score)
                .then_with(|| a.ref_name.cmp(&b.ref_name))
        });
        scored.truncate(limit);
        Ok(scored)
    }
}

fn fuzzy_score(query: &str, target: &str) -> Option<i64> {
    if query.is_empty() {
        return Some(1);
    }
    let unqualified = target.rsplit('.').next().unwrap_or(target);
    if unqualified == query {
        return Some(10_000);
    }
    if unqualified.starts_with(query) {
        return Some(5_000 - unqualified.len() as i64);
    }
    if let Some(pos) = unqualified.find(query) {
        return Some(2_500 - pos as i64 * 10);
    }
    if let Some(pos) = target.find(query) {
        return Some(1_500 - pos as i64 * 5);
    }
    // Ordered subsequence check
    let mut qi = query.chars().peekable();
    let mut gaps = 0i64;
    for ch in target.chars() {
        if qi.peek() == Some(&ch) {
            qi.next();
            if qi.peek().is_none() {
                return Some(500 - gaps);
            }
        } else {
            gaps += 1;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexql_index::{
        BuildDepth, BuildMode, IndexCounts, IndexDerived, IndexScope, IndexStats, ObjectShard,
        compute_object_hash,
    };

    #[test]
    fn index_cache_fuzzy_search_and_invalidation() {
        let dir = tempfile::tempdir().unwrap();
        let store = IndexStore::new(dir.path());
        let base_dir = store.base_dir("prod", "claims");
        std::fs::create_dir_all(&base_dir).unwrap();

        let mut shard_map = HashMap::new();
        for (oid, name, rows) in [
            (1u32, "public.orders", 604_000.0),
            (2u32, "public.order_items", 1_900_000.0),
            (3u32, "public.patients", 48_200.0),
        ] {
            let mut entry = ObjectEntry {
                kind: DbObjectKind::Table,
                oid,
                object_hash: String::new(),
                comment: None,
                row_estimate: rows,
                size_bytes: 1024,
                columns: vec![],
                primary_key: None,
                foreign_keys: None,
                indexes: None,
                checks: None,
                excluded: None,
                definition: None,
                signature: None,
                language: None,
                volatility: None,
                body: None,
                values: None,
                base_type: None,
                constraint: None,
            };
            entry.object_hash = compute_object_hash(&entry);
            shard_map.insert(name.to_string(), entry);
        }

        let shard_file = "objects-public-0.json";
        store
            .write_shard_entries(&base_dir, shard_file, &shard_map)
            .unwrap();

        let manifest = IndexManifest {
            format_version: 1,
            connection_id: "prod".into(),
            database: "claims".into(),
            indexed_at: "2026-12-10T00:00:00Z".into(),
            build_mode: BuildMode::Auto,
            build_depth: BuildDepth::Structure,
            schema_fingerprint: "fp1".into(),
            pg_version: "17".into(),
            environment: "production".into(),
            scope: IndexScope {
                included_schemas: vec!["public".into()],
                excluded_objects: vec![],
                pii_excluded_columns: vec![],
            },
            counts: IndexCounts {
                tables: 3,
                views: 0,
                functions: 0,
                enums: 0,
            },
            shards: vec![ObjectShard {
                file: shard_file.into(),
                schema: "public".into(),
                objects: 3,
                bytes: 100,
                hash: "h1".into(),
            }],
            derived: IndexDerived {
                tokens: "tokens.json".into(),
                join_graph: "joingraph.json".into(),
                values: None,
                embeddings: None,
                embeddings_meta: None,
            },
            stats: IndexStats {
                build_ms: 10,
                queries_run: 1,
                warnings: vec![],
            },
        };
        store.write_manifest(&base_dir, &manifest).unwrap();

        let cache = IndexCache::new(store.clone());
        let hits = cache.fuzzy_search("prod", "claims", "ord", 5).unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].ref_name, "public.orders");

        // Remove manifest on disk; cached hit still works until invalidated.
        std::fs::remove_file(base_dir.join("manifest.json")).unwrap();
        assert!(cache.load_or_get("prod", "claims").unwrap().is_some());
        cache.invalidate("prod", "claims");
        assert!(cache.load_or_get("prod", "claims").unwrap().is_none());
    }
}

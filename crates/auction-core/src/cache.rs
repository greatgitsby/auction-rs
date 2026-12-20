use crate::error::{AuctionError, Result};
use crate::model::{Affiliate, Auction, Category, Listing, ShowClosed};
use crate::site::Site;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const CACHE_SCHEMA_VERSION: u32 = 5;

static TMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Serialize, Deserialize)]
struct CacheEnvelope<T> {
    schema_version: u32,
    created_at_ms: u64,
    payload: T,
}

#[derive(Debug, Clone, Copy)]
pub enum CachePolicy {
    Ttl(Duration),

    Refresh,

    Disabled,
}

impl Default for CachePolicy {
    fn default() -> Self {
        Self::Ttl(Duration::from_secs(60))
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct CacheStats {
    pub directory: PathBuf,
    pub file_count: usize,
    pub total_bytes: u64,
    pub oldest_age_secs: Option<u64>,
    pub newest_age_secs: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct DiskCache {
    dir: PathBuf,
    namespace: String,
}

impl DiskCache {
    pub fn default_dir() -> PathBuf {
        dirs::cache_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("auction-rs")
    }

    pub fn open_default() -> Result<Self> {
        Self::open(Self::default_dir())
    }

    pub fn open(dir: PathBuf) -> Result<Self> {
        std::fs::create_dir_all(&dir)?;
        Ok(Self {
            dir,
            namespace: String::new(),
        })
    }

    pub fn for_site(mut self, site: Site) -> Self {
        self.namespace = format!("{}_", site.id());
        self
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn key_path(&self, key: &str) -> PathBuf {
        self.dir.join(format!("{}{key}.bin", self.namespace))
    }

    pub fn get<T: DeserializeOwned>(&self, key: &str, ttl: Duration) -> Option<T> {
        if validate_key(key).is_err() || ttl.is_zero() {
            return None;
        }
        let path = self.key_path(key);
        let bytes = std::fs::read(&path).ok()?;
        let env: CacheEnvelope<T> = postcard::from_bytes(&bytes).ok()?;
        if env.schema_version != CACHE_SCHEMA_VERSION {
            return None;
        }
        let now = now_unix_ms();
        let age_ms = now.saturating_sub(env.created_at_ms);
        if u128::from(age_ms) <= ttl.as_millis() {
            Some(env.payload)
        } else {
            None
        }
    }

    pub fn put<T: Serialize>(&self, key: &str, payload: &T) -> Result<()> {
        validate_key(key).map_err(AuctionError::Cache)?;
        let env = CacheEnvelope {
            schema_version: CACHE_SCHEMA_VERSION,
            created_at_ms: now_unix_ms(),
            payload,
        };
        let bytes = postcard::to_allocvec(&env).map_err(|e| AuctionError::Cache(e.to_string()))?;
        let final_path = self.key_path(key);
        let sequence = TMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let tmp_name = format!(
            ".{}{key}.{}.{}.tmp",
            self.namespace,
            std::process::id(),
            sequence
        );
        let tmp_path = self.dir.join(tmp_name);
        if let Err(err) = std::fs::write(&tmp_path, &bytes) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(err.into());
        }
        if let Err(err) = std::fs::rename(&tmp_path, &final_path) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(err.into());
        }
        Ok(())
    }

    pub fn auctions_key(past_sales: bool) -> &'static str {
        if past_sales {
            "auctions_past"
        } else {
            "auctions_open"
        }
    }

    pub fn auction_items_key(auction_id: u64, show_closed: ShowClosed) -> String {
        format!("auction_{auction_id}_{}", show_closed.as_api_param())
    }

    pub fn get_auctions(&self, past_sales: bool, ttl: Duration) -> Option<Vec<Auction>> {
        self.get(Self::auctions_key(past_sales), ttl)
    }

    pub fn put_auctions(&self, past_sales: bool, auctions: &[Auction]) -> Result<()> {
        self.put(Self::auctions_key(past_sales), &auctions)
    }

    pub fn get_auction_items(
        &self,
        auction_id: u64,
        show_closed: ShowClosed,
        ttl: Duration,
    ) -> Option<Vec<Listing>> {
        self.get(&Self::auction_items_key(auction_id, show_closed), ttl)
    }

    pub fn put_auction_items(
        &self,
        auction_id: u64,
        show_closed: ShowClosed,
        items: &[Listing],
    ) -> Result<()> {
        self.put(&Self::auction_items_key(auction_id, show_closed), &items)
    }

    pub fn get_categories(&self, ttl: Duration) -> Option<Vec<Category>> {
        self.get("categories", ttl)
    }

    pub fn put_categories(&self, categories: &[Category]) -> Result<()> {
        self.put("categories", &categories)
    }

    pub fn get_affiliates(&self, ttl: Duration) -> Option<Vec<Affiliate>> {
        self.get("affiliates", ttl)
    }

    pub fn put_affiliates(&self, affiliates: &[Affiliate]) -> Result<()> {
        self.put("affiliates", &affiliates)
    }

    pub fn stats(&self) -> Result<CacheStats> {
        let mut file_count = 0usize;
        let mut total_bytes = 0u64;
        let mut oldest_age: Option<u64> = None;
        let mut newest_age: Option<u64> = None;
        let now = SystemTime::now();

        if self.dir.exists() {
            for entry in std::fs::read_dir(&self.dir)? {
                let entry = entry?;
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("bin") {
                    continue;
                }
                if let Ok(meta) = entry.metadata() {
                    file_count += 1;
                    total_bytes += meta.len();
                    if let Ok(modified) = meta.modified()
                        && let Ok(age) = now.duration_since(modified)
                    {
                        let secs = age.as_secs();
                        oldest_age = Some(oldest_age.map_or(secs, |o| o.max(secs)));
                        newest_age = Some(newest_age.map_or(secs, |n| n.min(secs)));
                    }
                }
            }
        }

        Ok(CacheStats {
            directory: self.dir.clone(),
            file_count,
            total_bytes,
            oldest_age_secs: oldest_age,
            newest_age_secs: newest_age,
        })
    }

    pub fn clear(&self) -> Result<usize> {
        let mut removed = 0usize;
        if self.dir.exists() {
            for entry in std::fs::read_dir(&self.dir)? {
                let entry = entry?;
                let path = entry.path();
                if path.is_file() {
                    std::fs::remove_file(path)?;
                    removed += 1;
                }
            }
        }
        Ok(removed)
    }
}

fn validate_key(key: &str) -> std::result::Result<(), String> {
    if key.is_empty() {
        return Err("cache key must not be empty".to_string());
    }
    if key.contains('/') || key.contains('\\') || key.contains("..") || key.contains('\0') {
        return Err(format!("invalid cache key: {key}"));
    }
    Ok(())
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::AuctionStatus;

    #[test]
    fn roundtrip_cache_envelope() {
        let tmp = std::env::temp_dir().join(format!("auction_test_cache_{}", std::process::id()));
        let cache = DiskCache::open(tmp.clone()).unwrap();
        let sample = vec![Auction {
            id: 42,
            title: "Test Auction".into(),
            status: AuctionStatus::Open,
            item_count: 10,
            starts_at: None,
            ends_at: Some(1_800_000_000),
            last_item_closes_at: None,
            address: "123 Main".into(),
            city: "Turlock".into(),
            state: "CA".into(),
            zip: "95380".into(),
            affiliate_id: Some(19),
            affiliate_name: "Turlock".into(),
            url: "https://www.bidrl.com/auction/42/bidgallery/".into(),
            slug: "test-42".into(),
            thumb_url: None,
            completed: false,
        }];

        cache.put_auctions(false, &sample).unwrap();
        let got = cache.get_auctions(false, Duration::from_secs(60)).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].id, 42);
        assert_eq!(got[0].affiliate_name, "Turlock");

        let _ = std::fs::remove_dir_all(tmp);
    }
}

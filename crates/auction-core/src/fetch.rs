use crate::cache::{CachePolicy, DiskCache};
use crate::enrich::EnrichmentPipeline;
use crate::error::Result;
use crate::model::{Affiliate, Auction, Category, Listing, ListingDetail, ShowClosed};
use crate::source::AuctionSource;
use futures::stream::{self, StreamExt};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;
use tracing::{debug, warn};

#[derive(Debug, Clone)]
pub struct FetchOptions {
    pub concurrency: usize,
    pub cache_policy: CachePolicy,
    pub show_closed: ShowClosed,
}

impl Default for FetchOptions {
    fn default() -> Self {
        Self {
            concurrency: 24,
            cache_policy: CachePolicy::default(),
            show_closed: ShowClosed::Open,
        }
    }
}

#[derive(Debug, Clone)]
pub struct AuctionTarget {
    pub id: u64,
    pub affiliate_name: String,
    pub city: String,
    pub state: String,
    pub title: String,
}

impl From<&Auction> for AuctionTarget {
    fn from(a: &Auction) -> Self {
        Self {
            id: a.id,
            affiliate_name: a.affiliate_name.clone(),
            city: a.city.clone(),
            state: a.state.clone(),
            title: a.title.clone(),
        }
    }
}

impl AuctionTarget {
    pub fn by_id(id: u64) -> Self {
        Self {
            id,
            affiliate_name: String::new(),
            city: String::new(),
            state: String::new(),
            title: String::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct FetchProgress {
    pub completed_auctions: usize,
    pub total_auctions: usize,
    pub auction_id: u64,
    pub items_in_auction: usize,
    pub from_cache: bool,
    pub failed: bool,
}

#[derive(Debug, Clone)]
pub struct AuctionFetchError {
    pub auction_id: u64,
    pub message: String,
}

#[derive(Debug, Clone)]
pub struct FetchStats {
    pub auctions_requested: usize,
    pub auctions_succeeded: usize,
    pub auctions_failed: usize,
    pub cache_hits: usize,
    pub network_fetches: usize,
    pub total_listings: usize,
    pub elapsed: Duration,
}

impl FetchStats {
    pub fn items_per_sec(&self) -> f64 {
        let secs = self.elapsed.as_secs_f64();
        if secs > 0.0 {
            self.total_listings as f64 / secs
        } else {
            self.total_listings as f64
        }
    }
}

#[derive(Debug, Clone)]
pub struct FetchReport {
    pub listings: Vec<Listing>,
    pub stats: FetchStats,
    pub errors: Vec<AuctionFetchError>,
}

pub struct FetchEngine<S: AuctionSource> {
    source: Arc<S>,
    cache: Option<Arc<DiskCache>>,
    pipeline: Arc<EnrichmentPipeline>,
}

impl<S: AuctionSource> FetchEngine<S> {
    pub fn new(
        source: Arc<S>,
        cache: Option<Arc<DiskCache>>,
        pipeline: Arc<EnrichmentPipeline>,
    ) -> Self {
        Self {
            source,
            cache,
            pipeline,
        }
    }

    pub fn source(&self) -> &S {
        &self.source
    }

    pub fn get_cached_auctions(&self, past_sales: bool, ttl: Duration) -> Option<Vec<Auction>> {
        self.cache
            .as_ref()
            .and_then(|c| c.get_auctions(past_sales, ttl))
    }

    pub async fn fetch_auctions(
        &self,
        past_sales: bool,
        policy: CachePolicy,
    ) -> Result<(Vec<Auction>, bool)> {
        if let (Some(cache), CachePolicy::Ttl(ttl)) = (&self.cache, policy) {
            let cache = Arc::clone(cache);
            if let Some(hit) = run_blocking(move || cache.get_auctions(past_sales, ttl))
                .await
                .ok()
                .flatten()
            {
                debug!(past_sales, count = hit.len(), "auctions cache hit");
                return Ok((hit, true));
            }
        }

        let auctions = self.source.list_auctions(past_sales).await?;

        if let (Some(cache), CachePolicy::Ttl(_) | CachePolicy::Refresh) = (&self.cache, policy) {
            let cache = Arc::clone(cache);
            let auctions_for_cache = auctions.clone();
            match run_blocking(move || cache.put_auctions(past_sales, &auctions_for_cache)).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => warn!(error = %e, "failed to write auctions cache"),
                Err(e) => warn!(error = %e, "failed to write auctions cache"),
            }
        }

        Ok((auctions, false))
    }

    pub async fn fetch_categories(&self, policy: CachePolicy) -> Result<Vec<Category>> {
        if let (Some(cache), CachePolicy::Ttl(ttl)) = (&self.cache, policy) {
            let cache = Arc::clone(cache);
            if let Some(hit) = run_blocking(move || cache.get_categories(ttl))
                .await
                .ok()
                .flatten()
            {
                return Ok(hit);
            }
        }
        let cats = self.source.list_categories().await?;
        if let (Some(cache), CachePolicy::Ttl(_) | CachePolicy::Refresh) = (&self.cache, policy) {
            let cache = Arc::clone(cache);
            let cats_for_cache = cats.clone();
            let _ = run_blocking(move || cache.put_categories(&cats_for_cache)).await;
        }
        Ok(cats)
    }

    pub async fn fetch_affiliates(&self, policy: CachePolicy) -> Result<Vec<Affiliate>> {
        if let (Some(cache), CachePolicy::Ttl(ttl)) = (&self.cache, policy) {
            let cache = Arc::clone(cache);
            if let Some(hit) = run_blocking(move || cache.get_affiliates(ttl))
                .await
                .ok()
                .flatten()
            {
                return Ok(hit);
            }
        }
        let affs = self.source.list_affiliates().await?;
        if let (Some(cache), CachePolicy::Ttl(_) | CachePolicy::Refresh) = (&self.cache, policy) {
            let cache = Arc::clone(cache);
            let affs_for_cache = affs.clone();
            let _ = run_blocking(move || cache.put_affiliates(&affs_for_cache)).await;
        }
        Ok(affs)
    }

    pub async fn fetch_item_detail(
        &self,
        item_id: u64,
        auction_id: u64,
        override_tax_pct: Option<f64>,
    ) -> Result<ListingDetail> {
        let mut detail = self.source.get_item_detail(item_id, auction_id).await?;
        self.pipeline.enrich_detail(&mut detail, override_tax_pct);
        Ok(detail)
    }

    pub async fn fetch_listings<F>(
        &self,
        targets: Vec<AuctionTarget>,
        options: &FetchOptions,
        mut on_progress: F,
    ) -> FetchReport
    where
        F: FnMut(FetchProgress),
    {
        let start = Instant::now();
        let total_auctions = targets.len();
        let concurrency = options.concurrency.max(1);
        let semaphore = Arc::new(Semaphore::new(concurrency));
        let source = Arc::clone(&self.source);
        let cache = self.cache.clone();
        let pipeline = Arc::clone(&self.pipeline);
        let cache_policy = options.cache_policy;
        let show_closed = options.show_closed;

        let mut futs = stream::iter(targets)
            .map(|target| {
                let sem = Arc::clone(&semaphore);
                let src = Arc::clone(&source);
                let cache = cache.clone();
                let pipe = Arc::clone(&pipeline);
                async move {
                    let target_id = target.id;
                    if let (Some(c), CachePolicy::Ttl(ttl)) = (&cache, cache_policy) {
                        let c = Arc::clone(c);
                        if let Some(mut cached) = run_blocking(move || {
                            c.get_auction_items(target_id, show_closed, ttl)
                        })
                        .await
                        .ok()
                        .flatten()
                        {
                            stamp_target(&mut cached, &target);
                            pipe.enrich_dynamic_all(&mut cached);
                            return (target_id, true, Ok(cached));
                        }
                    }

                    let _permit = sem.acquire_owned().await.expect("semaphore open");
                    match src.list_auction_items(target_id, show_closed).await {
                        Ok(mut items) => {
                            stamp_target(&mut items, &target);
                            pipe.enrich_static_all(&mut items);
                            if let (Some(c), CachePolicy::Ttl(_) | CachePolicy::Refresh) =
                                (&cache, cache_policy)
                            {
                                let c = Arc::clone(c);
                                let items_for_cache = items.clone();
                                match run_blocking(move || {
                                    c.put_auction_items(target_id, show_closed, &items_for_cache)
                                })
                                .await
                                {
                                    Ok(Ok(())) => {}
                                    Ok(Err(e)) => {
                                        warn!(auction_id = target_id, error = %e, "cache write failed");
                                    }
                                    Err(e) => {
                                        warn!(auction_id = target_id, error = %e, "cache write failed");
                                    }
                                }
                            }
                            pipe.enrich_dynamic_all(&mut items);
                            (target_id, false, Ok(items))
                        }
                        Err(err) => (target_id, false, Err(err)),
                    }
                }
            })
            .buffer_unordered(concurrency * 2);

        let mut listings = Vec::with_capacity(total_auctions * 64);
        let mut errors = Vec::new();
        let mut completed_auctions = 0usize;
        let mut auctions_succeeded = 0usize;
        let mut cache_hits = 0usize;
        let mut network_fetches = 0usize;

        while let Some((auction_id, from_cache, res)) = futs.next().await {
            completed_auctions += 1;
            if from_cache {
                cache_hits += 1;
            } else {
                network_fetches += 1;
            }

            match res {
                Ok(mut batch) => {
                    auctions_succeeded += 1;
                    let count = batch.len();
                    listings.append(&mut batch);
                    on_progress(FetchProgress {
                        completed_auctions,
                        total_auctions,
                        auction_id,
                        items_in_auction: count,
                        from_cache,
                        failed: false,
                    });
                }
                Err(err) => {
                    errors.push(AuctionFetchError {
                        auction_id,
                        message: err.to_string(),
                    });
                    on_progress(FetchProgress {
                        completed_auctions,
                        total_auctions,
                        auction_id,
                        items_in_auction: 0,
                        from_cache,
                        failed: true,
                    });
                }
            }
        }

        let stats = FetchStats {
            auctions_requested: total_auctions,
            auctions_succeeded,
            auctions_failed: errors.len(),
            cache_hits,
            network_fetches,
            total_listings: listings.len(),
            elapsed: start.elapsed(),
        };

        FetchReport {
            listings,
            stats,
            errors,
        }
    }
}

async fn run_blocking<T, F>(f: F) -> std::result::Result<T, tokio::task::JoinError>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    tokio::task::spawn_blocking(f).await
}

fn stamp_target(items: &mut [Listing], target: &AuctionTarget) {
    for item in items.iter_mut() {
        if item.affiliate_name.is_empty() && !target.affiliate_name.is_empty() {
            item.affiliate_name = target.affiliate_name.clone();
        }
        if item.city.is_empty() && !target.city.is_empty() {
            item.city = target.city.clone();
        }
        if item.state.is_empty() && !target.state.is_empty() {
            item.state = target.state.clone();
        }
        if item.auction_title.is_empty() && !target.title.is_empty() {
            item.auction_title = target.title.clone();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::AuctionError;
    use crate::model::{AuctionStatus, Condition};
    use crate::source::RemoteSearchResult;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct MockSource {
        calls: AtomicUsize,
        fail_auction_id: Option<u64>,
    }

    impl AuctionSource for MockSource {
        async fn list_auctions(&self, _past_sales: bool) -> Result<Vec<Auction>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(vec![Auction {
                id: 100,
                title: "Mock Auction".into(),
                status: AuctionStatus::Open,
                item_count: 1,
                starts_at: None,
                ends_at: Some(2_000_000_000),
                last_item_closes_at: None,
                address: String::new(),
                city: "Turlock".into(),
                state: "CA".into(),
                zip: "95380".into(),
                affiliate_id: Some(19),
                affiliate_name: "Turlock".into(),
                url: "https://www.bidrl.com/auction/100/bidgallery/".into(),
                slug: "mock-100".into(),
                thumb_url: None,
                completed: false,
            }])
        }

        async fn list_auction_items(
            &self,
            auction_id: u64,
            _show_closed: ShowClosed,
        ) -> Result<Vec<Listing>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.fail_auction_id == Some(auction_id) {
                return Err(AuctionError::HttpStatus {
                    url: "mock".into(),
                    status: 500,
                    body: "boom".into(),
                });
            }
            Ok(vec![Listing {
                id: auction_id * 10 + 1,
                auction_id,
                lot_number: "A100".into(),
                title: "DeWalt 20V Impact Driver Kit (Retail $199) NEW".into(),
                description: String::new(),
                quantity: 1,
                category_id: Some(1),
                category_name: "Tools".into(),
                current_bid: 40.0,
                minimum_bid: 42.0,
                starting_bid: 1.0,
                buy_now: None,
                bid_count: 5,
                buyer_premium_pct: 15.0,
                tax_rate_pct: 0.0,
                convenience_fee: 0.0,
                has_reserve: false,
                reserve_met: false,
                bidding_extended: false,
                start_time: None,
                end_time: Some(2_000_000_000),
                display_end_time: "Soon".into(),
                auction_title: String::new(),
                affiliate_name: String::new(),
                address: String::new(),
                city: String::new(),
                state: String::new(),
                zip: String::new(),
                url: "https://www.bidrl.com/auction/100/item/1001/".into(),
                thumb_url: None,
                images: vec![],
                retail_price: None,
                condition: Condition::Unknown,
                all_in_cost: 0.0,
                next_bid_all_in: 0.0,
                retail_discount_pct: None,
                est_gross_spread: None,
            }])
        }

        async fn search_items_remote(
            &self,
            _keyword: &str,
            _page: u32,
            _per_page: u32,
        ) -> Result<RemoteSearchResult> {
            Ok(RemoteSearchResult {
                total: 0,
                page: 1,
                total_pages: 1,
                items: vec![],
            })
        }

        async fn get_item_detail(&self, _item_id: u64, _auction_id: u64) -> Result<ListingDetail> {
            unreachable!()
        }

        async fn list_categories(&self) -> Result<Vec<Category>> {
            Ok(vec![])
        }

        async fn list_affiliates(&self) -> Result<Vec<Affiliate>> {
            Ok(vec![])
        }
    }

    #[tokio::test]
    async fn engine_fetches_parallel_caches_enriches_and_tolerates_partial_failures() {
        let tmp = std::env::temp_dir().join(format!("auction_engine_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let cache = Arc::new(DiskCache::open(tmp.clone()).unwrap());
        let source = Arc::new(MockSource {
            calls: AtomicUsize::new(0),
            fail_auction_id: Some(200),
        });
        let pipeline = Arc::new(EnrichmentPipeline::with_reseller_defaults(None));
        let engine = FetchEngine::new(Arc::clone(&source), Some(cache), pipeline);

        let targets = vec![
            AuctionTarget {
                id: 100,
                affiliate_name: "Turlock".into(),
                city: "Turlock".into(),
                state: "CA".into(),
                title: "Tools Auction".into(),
            },
            AuctionTarget::by_id(200),
        ];

        let report1 = engine
            .fetch_listings(
                targets.clone(),
                &FetchOptions {
                    concurrency: 4,
                    cache_policy: CachePolicy::Ttl(Duration::from_secs(60)),
                    show_closed: ShowClosed::Open,
                },
                |_| {},
            )
            .await;

        assert_eq!(report1.stats.auctions_succeeded, 1);
        assert_eq!(report1.stats.auctions_failed, 1);
        assert_eq!(report1.stats.network_fetches, 2);
        assert_eq!(report1.listings.len(), 1);

        let item = &report1.listings[0];
        assert_eq!(item.affiliate_name, "Turlock");
        assert_eq!(item.retail_price, Some(199.0));
        assert_eq!(item.condition, Condition::New);
        assert_eq!(item.all_in_cost, 46.0);
        assert_eq!(item.est_gross_spread, Some(153.0));

        let before = source.calls.load(Ordering::SeqCst);
        let report2 = engine
            .fetch_listings(
                vec![targets[0].clone()],
                &FetchOptions {
                    concurrency: 4,
                    cache_policy: CachePolicy::Ttl(Duration::from_secs(60)),
                    show_closed: ShowClosed::Open,
                },
                |_| {},
            )
            .await;
        assert_eq!(source.calls.load(Ordering::SeqCst), before);
        assert_eq!(report2.stats.cache_hits, 1);
        assert_eq!(report2.listings[0].all_in_cost, 46.0);

        let taxed_engine = FetchEngine::new(
            Arc::clone(&source),
            Some(Arc::new(DiskCache::open(tmp.clone()).unwrap())),
            Arc::new(EnrichmentPipeline::with_reseller_defaults(Some(10.0))),
        );
        let report3 = taxed_engine
            .fetch_listings(
                vec![targets[0].clone()],
                &FetchOptions {
                    concurrency: 4,
                    cache_policy: CachePolicy::Ttl(Duration::from_secs(60)),
                    show_closed: ShowClosed::Open,
                },
                |_| {},
            )
            .await;
        assert_eq!(source.calls.load(Ordering::SeqCst), before);
        assert_eq!(report3.listings[0].retail_price, Some(199.0));
        assert_eq!(report3.listings[0].condition, Condition::New);
        assert_eq!(report3.listings[0].all_in_cost, 50.6);

        let _ = std::fs::remove_dir_all(tmp);
    }
}

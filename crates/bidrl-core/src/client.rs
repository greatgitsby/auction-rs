use crate::error::{BidrlError, Result};
use crate::model::{
    Affiliate, Auction, AuctionStatus, BidHistoryEntry, Category, Condition, Listing,
    ListingDetail, ShowClosed,
};
use crate::text::clean_text;
use chrono::NaiveDateTime;
use futures::stream::{self, StreamExt};
use reqwest::StatusCode;
use serde::Deserialize;
use serde::de::{self, Deserializer, Visitor};
use std::fmt;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tracing::{debug, warn};

static RETRY_SEQUENCE: AtomicU64 = AtomicU64::new(0);

pub const DEFAULT_BASE_URL: &str = "https://www.bidrl.com";

#[derive(Debug, Clone, Copy)]
pub enum ItemsPageStrategy {
    AllWithFallback(u32),

    Chunked(u32),
}

impl Default for ItemsPageStrategy {
    fn default() -> Self {
        Self::AllWithFallback(500)
    }
}

#[derive(Debug, Clone)]
pub struct ClientConfig {
    pub base_url: String,
    pub timeout: Duration,
    pub connect_timeout: Duration,
    pub max_retries: u32,
    pub retry_base_delay: Duration,
    pub user_agent: String,
    pub pool_max_idle_per_host: usize,
    pub auctions_per_page: u32,
    pub items_page_strategy: ItemsPageStrategy,
    pub page_concurrency: usize,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_BASE_URL.to_string(),
            timeout: Duration::from_secs(30),
            connect_timeout: Duration::from_secs(10),
            max_retries: 3,
            retry_base_delay: Duration::from_millis(250),
            user_agent: format!(
                "bidrl-cli/{} (+https://www.bidrl.com)",
                env!("CARGO_PKG_VERSION")
            ),
            pool_max_idle_per_host: 32,
            auctions_per_page: 500,
            items_page_strategy: ItemsPageStrategy::default(),
            page_concurrency: 6,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RemoteSearchResult {
    pub total: u32,
    pub page: u32,
    pub total_pages: u32,
    pub items: Vec<Listing>,
}

pub trait AuctionSource: Send + Sync {
    fn list_auctions(&self, past_sales: bool) -> impl Future<Output = Result<Vec<Auction>>> + Send;

    fn list_auction_items(
        &self,
        auction_id: u64,
        show_closed: ShowClosed,
    ) -> impl Future<Output = Result<Vec<Listing>>> + Send;

    fn search_items_remote(
        &self,
        keyword: &str,
        page: u32,
        per_page: u32,
    ) -> impl Future<Output = Result<RemoteSearchResult>> + Send;

    fn get_item_detail(
        &self,
        item_id: u64,
        auction_id: u64,
    ) -> impl Future<Output = Result<ListingDetail>> + Send;

    fn list_categories(&self) -> impl Future<Output = Result<Vec<Category>>> + Send;

    fn list_affiliates(&self) -> impl Future<Output = Result<Vec<Affiliate>>> + Send;
}

#[derive(Debug, Clone)]
pub struct BidrlClient {
    http: Arc<OnceLock<reqwest::Client>>,
    http_init: Arc<Mutex<()>>,
    config: ClientConfig,
}

impl BidrlClient {
    pub fn new(config: ClientConfig) -> Result<Self> {
        Ok(Self {
            http: Arc::new(OnceLock::new()),
            http_init: Arc::new(Mutex::new(())),
            config,
        })
    }

    pub fn with_defaults() -> Result<Self> {
        Self::new(ClientConfig::default())
    }

    pub fn config(&self) -> &ClientConfig {
        &self.config
    }

    fn http(&self) -> Result<&reqwest::Client> {
        if let Some(client) = self.http.get() {
            return Ok(client);
        }
        let _guard = self
            .http_init
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(client) = self.http.get() {
            return Ok(client);
        }
        let built = reqwest::Client::builder()
            .user_agent(&self.config.user_agent)
            .timeout(self.config.timeout)
            .connect_timeout(self.config.connect_timeout)
            .pool_max_idle_per_host(self.config.pool_max_idle_per_host)
            .pool_idle_timeout(Duration::from_secs(90))
            .tcp_nodelay(true)
            .gzip(true)
            .deflate(true)
            .brotli(true)
            .build()
            .map_err(|source| BidrlError::Http {
                url: self.config.base_url.clone(),
                source,
            })?;
        let client = self.http.get_or_init(|| built);
        Ok(client)
    }

    fn url(&self, path: &str) -> String {
        format!(
            "{}/{}",
            self.config.base_url.trim_end_matches('/'),
            path.trim_start_matches('/')
        )
    }

    async fn get_json<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T> {
        let url = self.url(path);
        let http = self.http()?;
        let bytes = self.send_with_retry(&url, || http.get(&url)).await?;
        serde_json::from_slice(&bytes).map_err(|source| BidrlError::Json { url, source })
    }

    async fn post_form_json<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        form: &[(&str, String)],
    ) -> Result<T> {
        let url = self.url(path);
        let http = self.http()?;
        let bytes = self
            .send_with_retry(&url, || http.post(&url).form(form))
            .await?;
        serde_json::from_slice(&bytes).map_err(|source| BidrlError::Json { url, source })
    }

    async fn send_with_retry<F>(&self, url: &str, build_req: F) -> Result<bytes::Bytes>
    where
        F: Fn() -> reqwest::RequestBuilder,
    {
        let mut attempt = 0u32;
        loop {
            attempt += 1;
            let resp = build_req().send().await;

            match resp {
                Ok(r) => {
                    let status = r.status();
                    if status.is_success() {
                        match r.bytes().await {
                            Ok(b) => return Ok(b),
                            Err(source) => {
                                if attempt <= self.config.max_retries {
                                    self.backoff(attempt, url, &source.to_string(), None).await;
                                    continue;
                                }
                                return Err(BidrlError::Http {
                                    url: url.to_string(),
                                    source,
                                });
                            }
                        }
                    }

                    let retryable = status == StatusCode::TOO_MANY_REQUESTS
                        || status.is_server_error()
                        || status == StatusCode::REQUEST_TIMEOUT;

                    let retry_after = if status == StatusCode::TOO_MANY_REQUESTS
                        || status == StatusCode::SERVICE_UNAVAILABLE
                    {
                        parse_retry_after(r.headers())
                    } else {
                        None
                    };

                    let body = r.text().await.unwrap_or_default();
                    if retryable && attempt <= self.config.max_retries {
                        self.backoff(attempt, url, &format!("HTTP {status}"), retry_after)
                            .await;
                        continue;
                    }

                    return Err(BidrlError::HttpStatus {
                        url: url.to_string(),
                        status: status.as_u16(),
                        body: body.chars().take(240).collect(),
                    });
                }
                Err(source) => {
                    let retryable =
                        source.is_timeout() || source.is_connect() || source.is_request();
                    if retryable && attempt <= self.config.max_retries {
                        self.backoff(attempt, url, &source.to_string(), None).await;
                        continue;
                    }
                    return Err(BidrlError::Http {
                        url: url.to_string(),
                        source,
                    });
                }
            }
        }
    }

    async fn backoff(&self, attempt: u32, url: &str, reason: &str, retry_after: Option<Duration>) {
        let delay = if let Some(delay) = retry_after {
            delay
        } else {
            let shift = attempt.saturating_sub(1).min(5);
            let base_ms = self.config.retry_base_delay.as_millis() as u64;
            let jitter_ms = retry_jitter_ms();
            Duration::from_millis(base_ms.saturating_mul(1u64 << shift) + jitter_ms)
        };
        warn!(attempt, %url, %reason, delay_ms = delay.as_millis() as u64, "retrying request");
        tokio::time::sleep(delay).await;
    }

    async fn fetch_auctions_page(
        &self,
        past_sales: bool,
        page: u32,
        per_page: u32,
    ) -> Result<RawAuctionsResponse> {
        let form = [
            ("filters[perpage]", per_page.to_string()),
            ("filters[page]", page.to_string()),
            (
                "past_sales",
                if past_sales { "true" } else { "false" }.to_string(),
            ),
        ];
        self.post_form_json("/api/auctions", &form).await
    }

    async fn fetch_items_page(
        &self,
        auction_id: u64,
        show_closed: ShowClosed,
        page: u32,
        per_page: &str,
    ) -> Result<RawItemsResponse> {
        let form = [
            ("auction_id", auction_id.to_string()),
            ("filters[perpage]", per_page.to_string()),
            ("filters[page]", page.to_string()),
            ("item_type", "itemlist".to_string()),
            ("show_closed", show_closed.as_api_param().to_string()),
        ];
        self.post_form_json("/api/getitems", &form).await
    }

    async fn fetch_items_chunked(
        &self,
        auction_id: u64,
        show_closed: ShowClosed,
        chunk_size: u32,
    ) -> Result<Vec<Listing>> {
        let per_page_str = chunk_size.to_string();
        let first = self
            .fetch_items_page(auction_id, show_closed, 1, &per_page_str)
            .await?;

        let total_pages = first.total_pages.max(1);
        let mut all_items: Vec<Listing> = first
            .items
            .into_iter()
            .filter_map(RawItem::into_listing)
            .collect();

        if total_pages <= 1 {
            return Ok(all_items);
        }

        let per_page_owned = per_page_str;
        let mut pages = stream::iter(2..=total_pages)
            .map(|page| {
                let per_page = per_page_owned.clone();
                async move {
                    let resp = self
                        .fetch_items_page(auction_id, show_closed, page, &per_page)
                        .await?;
                    Ok::<(u32, Vec<Listing>), BidrlError>((
                        page,
                        resp.items
                            .into_iter()
                            .filter_map(RawItem::into_listing)
                            .collect(),
                    ))
                }
            })
            .buffer_unordered(self.config.page_concurrency);

        let mut remaining: Vec<(u32, Vec<Listing>)> =
            Vec::with_capacity((total_pages - 1) as usize);
        while let Some(res) = pages.next().await {
            remaining.push(res?);
        }
        remaining.sort_by_key(|(p, _)| *p);
        for (_, mut batch) in remaining {
            all_items.append(&mut batch);
        }

        Ok(all_items)
    }
}

impl AuctionSource for BidrlClient {
    async fn list_auctions(&self, past_sales: bool) -> Result<Vec<Auction>> {
        let per_page = self.config.auctions_per_page;
        let first = self.fetch_auctions_page(past_sales, 1, per_page).await?;
        let total_pages = first.total_pages.max(1);

        let mut auctions: Vec<Auction> = first
            .data
            .into_iter()
            .filter_map(RawAuction::into_auction)
            .collect();

        if total_pages > 1 {
            let mut pages = stream::iter(2..=total_pages)
                .map(|page| async move {
                    let resp = self.fetch_auctions_page(past_sales, page, per_page).await?;
                    let batch: Vec<Auction> = resp
                        .data
                        .into_iter()
                        .filter_map(RawAuction::into_auction)
                        .collect();
                    Ok::<(u32, Vec<Auction>), BidrlError>((page, batch))
                })
                .buffer_unordered(self.config.page_concurrency);

            let mut rest = Vec::with_capacity((total_pages - 1) as usize);
            while let Some(res) = pages.next().await {
                rest.push(res?);
            }
            rest.sort_by_key(|(p, _)| *p);
            for (_, mut batch) in rest {
                auctions.append(&mut batch);
            }
        }

        debug!(
            past_sales,
            count = auctions.len(),
            total_pages,
            "fetched auctions list"
        );
        Ok(auctions)
    }

    async fn list_auction_items(
        &self,
        auction_id: u64,
        show_closed: ShowClosed,
    ) -> Result<Vec<Listing>> {
        match self.config.items_page_strategy {
            ItemsPageStrategy::AllWithFallback(fallback_chunk) => {
                match self
                    .fetch_items_page(auction_id, show_closed, 1, "all")
                    .await
                {
                    Ok(resp) => {
                        let expected = resp.total;
                        let returned = resp.items.len() as u32;
                        if expected > 0 && returned < expected {
                            debug!(
                                auction_id,
                                expected,
                                returned,
                                "perpage=all returned partial results; falling back to chunked pagination"
                            );
                            self.fetch_items_chunked(auction_id, show_closed, fallback_chunk)
                                .await
                        } else {
                            Ok(resp
                                .items
                                .into_iter()
                                .filter_map(RawItem::into_listing)
                                .collect())
                        }
                    }
                    Err(err) => {
                        debug!(
                            auction_id,
                            error = %err,
                            "perpage=all failed; falling back to chunked pagination"
                        );
                        self.fetch_items_chunked(auction_id, show_closed, fallback_chunk)
                            .await
                    }
                }
            }
            ItemsPageStrategy::Chunked(chunk_size) => {
                self.fetch_items_chunked(auction_id, show_closed, chunk_size)
                    .await
            }
        }
    }

    async fn search_items_remote(
        &self,
        keyword: &str,
        page: u32,
        per_page: u32,
    ) -> Result<RemoteSearchResult> {
        let form = [
            ("filters[keyword]", keyword.to_string()),
            ("filters[page]", page.max(1).to_string()),
            ("filters[perpage]", per_page.max(1).to_string()),
        ];
        let resp: RawItemsResponse = self.post_form_json("/api/getitems", &form).await?;
        Ok(RemoteSearchResult {
            total: resp.total,
            page: resp.page.max(1),
            total_pages: resp.total_pages.max(1),
            items: resp
                .items
                .into_iter()
                .filter_map(RawItem::into_listing)
                .collect(),
        })
    }

    async fn get_item_detail(&self, item_id: u64, auction_id: u64) -> Result<ListingDetail> {
        let url = self.url("/api/ItemData");
        let form = [
            ("item_id", item_id.to_string()),
            ("auction_id", auction_id.to_string()),
        ];
        let raw: RawItemDetail = self.post_form_json("/api/ItemData", &form).await?;
        raw.into_detail(&url)
    }

    async fn list_categories(&self) -> Result<Vec<Category>> {
        let raw: Vec<RawCategory> = self.get_json("/api/categories").await?;
        Ok(raw
            .into_iter()
            .filter_map(|c| {
                let id = c.id?;
                let name = clean_text(&c.name);
                if name.is_empty() || name.contains("PLEASE DON'T ADD OR REMOVE") {
                    return None;
                }
                Some(Category {
                    id,
                    name,
                    parent_id: c.parent_id.filter(|&p| p > 0),
                })
            })
            .collect())
    }

    async fn list_affiliates(&self) -> Result<Vec<Affiliate>> {
        let form = [("filters[perpage]", "500".to_string())];
        let raw: RawAffiliatesResponse = self
            .post_form_json("/api/affiliatedirectory", &form)
            .await?;
        Ok(raw
            .data
            .into_iter()
            .filter_map(|a| {
                let company_name = clean_text(&a.company_name);
                if company_name.is_empty() || a.fullname == "_Site Owner" {
                    return None;
                }
                Some(Affiliate {
                    company_name,
                    slug: a.landing_page_slug,
                    city: clean_text(&a.aff_city),
                    state: clean_text(&a.aff_state),
                    zip: clean_text(&a.aff_zip),
                    address: clean_text(&a.aff_address),
                    phone: clean_text(&a.aff_phone),
                    email: clean_text(&a.aff_email),
                })
            })
            .collect())
    }
}

#[derive(Debug, Deserialize)]
struct RawAuctionsResponse {
    #[serde(default)]
    data: Vec<RawAuction>,
    #[serde(default, deserialize_with = "de_u32")]
    total_pages: u32,
}

#[derive(Debug, Deserialize)]
struct RawAuction {
    #[serde(default, deserialize_with = "de_opt_u64")]
    id: Option<u64>,
    #[serde(default, deserialize_with = "de_string")]
    title: String,
    #[serde(default, deserialize_with = "de_string")]
    status: String,
    #[serde(default, deserialize_with = "de_u32")]
    item_count: u32,
    #[serde(default, deserialize_with = "de_opt_timestamp")]
    starts: Option<i64>,
    #[serde(default, deserialize_with = "de_opt_timestamp")]
    ends: Option<i64>,
    #[serde(default, deserialize_with = "de_opt_timestamp")]
    last_item_closes: Option<i64>,
    #[serde(default, deserialize_with = "de_string")]
    address: String,
    #[serde(default, deserialize_with = "de_string")]
    city: String,
    #[serde(default, deserialize_with = "de_string")]
    state_abbreviation: String,
    #[serde(default, deserialize_with = "de_string")]
    zip: String,
    #[serde(default, deserialize_with = "de_opt_u64")]
    affiliate_id: Option<u64>,
    #[serde(default, deserialize_with = "de_string")]
    aff_company_name: String,
    #[serde(default, deserialize_with = "de_string")]
    url: String,
    #[serde(default, deserialize_with = "de_string")]
    auction_id_slug: String,
    #[serde(default, deserialize_with = "de_string")]
    main_thumb_url: String,
    #[serde(default, deserialize_with = "de_bool_loose")]
    completed: bool,
}

impl RawAuction {
    fn into_auction(self) -> Option<Auction> {
        let id = self.id?;
        let status = if self.completed && self.status.trim().is_empty() {
            AuctionStatus::Closed
        } else {
            AuctionStatus::from_raw(&self.status)
        };
        let url = if self.url.is_empty() {
            format!("https://www.bidrl.com/auction/{id}/bidgallery/")
        } else {
            self.url
        };
        Some(Auction {
            id,
            title: clean_text(&self.title),
            status,
            item_count: self.item_count,
            starts_at: self.starts.filter(|&t| t > 0),
            ends_at: self.ends.filter(|&t| t > 0),
            last_item_closes_at: self.last_item_closes.filter(|&t| t > 0),
            address: clean_text(&self.address),
            city: clean_text(&self.city),
            state: clean_text(&self.state_abbreviation).to_ascii_uppercase(),
            zip: clean_text(&self.zip),
            affiliate_id: self.affiliate_id,
            affiliate_name: clean_text(&self.aff_company_name),
            url,
            slug: self.auction_id_slug,
            thumb_url: (!self.main_thumb_url.trim().is_empty()).then_some(self.main_thumb_url),
            completed: self.completed,
        })
    }
}

#[derive(Debug, Deserialize)]
struct RawItemsResponse {
    #[serde(default, deserialize_with = "de_u32")]
    total: u32,
    #[serde(default, deserialize_with = "de_u32")]
    page: u32,
    #[serde(default, deserialize_with = "de_u32")]
    total_pages: u32,
    #[serde(default)]
    items: Vec<RawItem>,
}

#[derive(Debug, Deserialize)]
struct RawImage {
    #[serde(default, deserialize_with = "de_string")]
    image_url: String,
    #[serde(default, deserialize_with = "de_string")]
    thumb_url: String,
}

#[derive(Debug, Deserialize)]
struct RawItem {
    #[serde(default, deserialize_with = "de_opt_u64")]
    id: Option<u64>,
    #[serde(default, deserialize_with = "de_opt_u64")]
    auction_id: Option<u64>,
    #[serde(default, deserialize_with = "de_string")]
    lot_number: String,
    #[serde(default, deserialize_with = "de_string")]
    title: String,
    #[serde(default, deserialize_with = "de_string")]
    description: String,
    #[serde(default, deserialize_with = "de_u32")]
    quantity: u32,
    #[serde(default, deserialize_with = "de_opt_u64")]
    category_id: Option<u64>,
    #[serde(default, deserialize_with = "de_string")]
    category_name: String,
    #[serde(default, deserialize_with = "de_f64")]
    current_bid: f64,
    #[serde(default, deserialize_with = "de_f64")]
    minimum_bid: f64,
    #[serde(default, deserialize_with = "de_f64")]
    starting_bid: f64,
    #[serde(default, deserialize_with = "de_f64")]
    buy_now: f64,
    #[serde(default, deserialize_with = "de_u32")]
    bid_count: u32,
    #[serde(default, deserialize_with = "de_f64")]
    buyer_premium: f64,
    #[serde(default, deserialize_with = "de_f64")]
    convenience_fee: f64,
    #[serde(default, deserialize_with = "de_bool_loose")]
    has_reserve: bool,
    #[serde(default, deserialize_with = "de_bool_loose")]
    reserve_met: bool,
    #[serde(default, deserialize_with = "de_bool_loose")]
    bidding_extended: bool,
    #[serde(default, deserialize_with = "de_opt_i64")]
    start_time: Option<i64>,
    #[serde(default, deserialize_with = "de_opt_i64")]
    end_time: Option<i64>,
    #[serde(default, deserialize_with = "de_opt_i64")]
    timezone: Option<i64>,
    #[serde(default, deserialize_with = "de_opt_i64")]
    time_offset: Option<i64>,
    #[serde(default, deserialize_with = "de_string")]
    display_end_time: String,
    #[serde(default, deserialize_with = "de_string")]
    auction_title: String,
    #[serde(default, deserialize_with = "de_string")]
    item_address: String,
    #[serde(default, deserialize_with = "de_string")]
    mapping_city: String,
    #[serde(default, deserialize_with = "de_string")]
    state: String,
    #[serde(default, deserialize_with = "de_string")]
    mapping_zip: String,
    #[serde(default, deserialize_with = "de_string")]
    item_url: String,
    #[serde(default, deserialize_with = "de_string")]
    thumb_url: String,
    #[serde(default)]
    images: Vec<RawImage>,
}

impl RawItem {
    fn into_listing(self) -> Option<Listing> {
        let id = self.id.filter(|&id| id > 0)?;
        let auction_id = self.auction_id.unwrap_or(0);
        let url = if self.item_url.is_empty() {
            format!("https://www.bidrl.com/auction/{auction_id}/item/{id}/")
        } else {
            self.item_url
        };
        let images: Vec<String> = self
            .images
            .into_iter()
            .filter_map(|img| {
                if !img.image_url.trim().is_empty() {
                    Some(img.image_url)
                } else if !img.thumb_url.trim().is_empty() {
                    Some(img.thumb_url)
                } else {
                    None
                }
            })
            .collect();

        Some(Listing {
            id,
            auction_id,
            lot_number: clean_text(&self.lot_number),
            title: clean_text(&self.title),
            description: clean_text(&self.description),
            quantity: self.quantity.max(1),
            category_id: self.category_id.filter(|&c| c > 0),
            category_name: clean_text(&self.category_name),
            current_bid: self.current_bid,
            minimum_bid: self.minimum_bid,
            starting_bid: self.starting_bid,
            buy_now: (self.buy_now > 0.0).then_some(self.buy_now),
            bid_count: self.bid_count,
            buyer_premium_pct: self.buyer_premium,
            convenience_fee: self.convenience_fee,
            has_reserve: self.has_reserve,
            reserve_met: self.reserve_met,
            bidding_extended: self.bidding_extended,
            start_time: adjust_item_ts(self.start_time, self.timezone.or(self.time_offset)),
            end_time: adjust_item_ts(self.end_time, self.timezone.or(self.time_offset)),
            display_end_time: clean_text(&self.display_end_time),
            auction_title: clean_text(&self.auction_title),
            affiliate_name: String::new(),
            address: clean_text(&self.item_address),
            city: clean_text(&self.mapping_city),
            state: clean_text(&self.state).to_ascii_uppercase(),
            zip: clean_text(&self.mapping_zip),
            url,
            thumb_url: (!self.thumb_url.trim().is_empty()).then_some(self.thumb_url),
            images,
            retail_price: None,
            condition: Condition::Unknown,
            all_in_cost: 0.0,
            next_bid_all_in: 0.0,
            retail_discount_pct: None,
            est_gross_spread: None,
        })
    }
}

#[derive(Debug, Deserialize)]
struct RawBidHistoryEntry {
    #[serde(default, deserialize_with = "de_string")]
    user_name: String,
    #[serde(default, deserialize_with = "de_f64")]
    bid: f64,
    #[serde(default, deserialize_with = "de_string")]
    bid_time: String,
}

#[derive(Debug, Deserialize)]
struct RawItemDetail {
    #[serde(default, deserialize_with = "de_opt_u64")]
    id: Option<u64>,
    #[serde(default, deserialize_with = "de_opt_u64")]
    auction_id: Option<u64>,
    #[serde(default, deserialize_with = "de_string")]
    lot_number: String,
    #[serde(default, deserialize_with = "de_string")]
    title: String,
    #[serde(default, deserialize_with = "de_string")]
    item_description: String,
    #[serde(default, deserialize_with = "de_string")]
    auction_title: String,
    #[serde(default, deserialize_with = "de_string")]
    category_name: String,
    #[serde(default, deserialize_with = "de_f64")]
    current_bid: f64,
    #[serde(default, deserialize_with = "de_f64")]
    minimum_bid: f64,
    #[serde(default, deserialize_with = "de_f64")]
    starting_bid: f64,
    #[serde(default, deserialize_with = "de_f64")]
    buy_now: f64,
    #[serde(default, deserialize_with = "de_u32")]
    bid_count: u32,
    #[serde(default, deserialize_with = "de_f64")]
    buyer_premium: f64,
    #[serde(default, deserialize_with = "de_f64")]
    tax_rate: f64,
    #[serde(default, deserialize_with = "de_f64")]
    tax: f64,
    #[serde(default, deserialize_with = "de_f64")]
    convenience_fee: f64,
    #[serde(default, deserialize_with = "de_u32")]
    quantity: u32,
    #[serde(default, deserialize_with = "de_u32")]
    viewed: u32,
    #[serde(default, deserialize_with = "de_string")]
    highbidder_username: String,
    #[serde(default, deserialize_with = "de_bool_loose")]
    has_reserve: bool,
    #[serde(default, deserialize_with = "de_bool_loose")]
    reserve_met: bool,
    #[serde(default, deserialize_with = "de_string")]
    bidding_status: String,
    #[serde(default, deserialize_with = "de_opt_i64")]
    end_time_unix: Option<i64>,
    #[serde(default, deserialize_with = "de_opt_i64")]
    end_time: Option<i64>,
    #[serde(default, deserialize_with = "de_opt_i64")]
    timezone: Option<i64>,
    #[serde(default, deserialize_with = "de_opt_i64")]
    time_offset: Option<i64>,
    #[serde(default, deserialize_with = "de_string")]
    end_time_display: String,
    #[serde(default, deserialize_with = "de_string")]
    mapping_address: String,
    #[serde(default, deserialize_with = "de_string")]
    mapping_city: String,
    #[serde(default, deserialize_with = "de_string")]
    state_abbreviation: String,
    #[serde(default, deserialize_with = "de_string")]
    mapping_zip: String,
    #[serde(default, deserialize_with = "de_string")]
    shipping_from_zip: String,
    #[serde(default, deserialize_with = "de_string")]
    payment_happens: String,
    #[serde(default, deserialize_with = "de_string")]
    removal_happens: String,
    #[serde(default, deserialize_with = "de_string")]
    disclaimers: String,
    #[serde(default, deserialize_with = "de_string")]
    url: String,
    #[serde(default)]
    images: Vec<RawImage>,
    #[serde(default)]
    bid_history: Vec<RawBidHistoryEntry>,
}

impl RawItemDetail {
    fn into_detail(self, request_url: &str) -> Result<ListingDetail> {
        let Some(id) = self.id.filter(|&id| id > 0) else {
            return Err(BidrlError::InvalidResponse {
                url: request_url.to_string(),
                message: "missing or invalid item id".to_string(),
            });
        };
        let auction_id = self.auction_id.unwrap_or(0);
        let tax_rate_pct = if self.tax_rate > 0.0 {
            self.tax_rate
        } else {
            self.tax
        };
        let url = if self.url.is_empty() {
            format!("https://www.bidrl.com/auction/{auction_id}/item/{id}/")
        } else {
            self.url
        };
        let images = self
            .images
            .into_iter()
            .filter_map(|i| {
                if !i.image_url.trim().is_empty() {
                    Some(i.image_url)
                } else if !i.thumb_url.trim().is_empty() {
                    Some(i.thumb_url)
                } else {
                    None
                }
            })
            .collect();
        let bid_history = self
            .bid_history
            .into_iter()
            .map(|b| BidHistoryEntry {
                bidder: clean_text(&b.user_name),
                amount: b.bid,
                time: clean_text(&b.bid_time),
            })
            .collect();

        Ok(ListingDetail {
            id,
            auction_id,
            lot_number: clean_text(&self.lot_number),
            title: clean_text(&self.title),
            description: clean_text(&self.item_description),
            auction_title: clean_text(&self.auction_title),
            category_name: clean_text(&self.category_name),
            current_bid: self.current_bid,
            minimum_bid: self.minimum_bid,
            starting_bid: self.starting_bid,
            buy_now: (self.buy_now > 0.0).then_some(self.buy_now),
            bid_count: self.bid_count,
            buyer_premium_pct: self.buyer_premium,
            tax_rate_pct,
            convenience_fee: self.convenience_fee,
            quantity: self.quantity.max(1),
            viewed: self.viewed,
            high_bidder: clean_text(&self.highbidder_username),
            has_reserve: self.has_reserve,
            reserve_met: self.reserve_met,
            bidding_status: clean_text(&self.bidding_status),
            end_time: adjust_item_ts(
                self.end_time_unix.or(self.end_time),
                self.time_offset.or(self.timezone),
            ),
            end_time_display: clean_text(&self.end_time_display),
            address: clean_text(&self.mapping_address),
            city: clean_text(&self.mapping_city),
            state: clean_text(&self.state_abbreviation).to_ascii_uppercase(),
            zip: clean_text(&self.mapping_zip),
            shipping_from_zip: clean_text(&self.shipping_from_zip),
            payment_info: clean_text(&self.payment_happens),
            removal_info: clean_text(&self.removal_happens),
            disclaimers: clean_text(&self.disclaimers),
            url,
            images,
            bid_history,
            retail_price: None,
            condition: Condition::Unknown,
            all_in_cost: 0.0,
            next_bid_all_in: 0.0,
            retail_discount_pct: None,
            est_gross_spread: None,
        })
    }
}

#[derive(Debug, Deserialize)]
struct RawCategory {
    #[serde(default, deserialize_with = "de_opt_u64")]
    id: Option<u64>,
    #[serde(default, deserialize_with = "de_string")]
    name: String,
    #[serde(default, deserialize_with = "de_opt_u64")]
    parent_id: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct RawAffiliatesResponse {
    #[serde(default)]
    data: Vec<RawAffiliate>,
}

#[derive(Debug, Deserialize)]
struct RawAffiliate {
    #[serde(default, deserialize_with = "de_string")]
    fullname: String,
    #[serde(default, deserialize_with = "de_string")]
    company_name: String,
    #[serde(default, deserialize_with = "de_string")]
    landing_page_slug: String,
    #[serde(default, deserialize_with = "de_string")]
    aff_city: String,
    #[serde(default, deserialize_with = "de_string")]
    aff_state: String,
    #[serde(default, deserialize_with = "de_string")]
    aff_zip: String,
    #[serde(default, deserialize_with = "de_string")]
    aff_address: String,
    #[serde(default, deserialize_with = "de_string")]
    aff_phone: String,
    #[serde(default, deserialize_with = "de_string")]
    aff_email: String,
}

fn parse_retry_after(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let value = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?;
    let seconds = value.trim().parse::<u64>().ok()?.min(60);
    Some(Duration::from_secs(seconds))
}

fn retry_jitter_ms() -> u64 {
    let sequence = RETRY_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let mut x = nanos ^ sequence.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^= x >> 31;
    (x % 120) + 25
}

fn de_string<'de, D>(deserializer: D) -> std::result::Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    struct V;
    impl<'de> Visitor<'de> for V {
        type Value = String;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a string, number, bool, or null")
        }
        fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<String, E> {
            Ok(v.to_string())
        }
        fn visit_string<E: de::Error>(self, v: String) -> std::result::Result<String, E> {
            Ok(v)
        }
        fn visit_i64<E: de::Error>(self, v: i64) -> std::result::Result<String, E> {
            Ok(v.to_string())
        }
        fn visit_u64<E: de::Error>(self, v: u64) -> std::result::Result<String, E> {
            Ok(v.to_string())
        }
        fn visit_f64<E: de::Error>(self, v: f64) -> std::result::Result<String, E> {
            Ok(v.to_string())
        }
        fn visit_bool<E: de::Error>(self, v: bool) -> std::result::Result<String, E> {
            Ok(v.to_string())
        }
        fn visit_none<E: de::Error>(self) -> std::result::Result<String, E> {
            Ok(String::new())
        }
        fn visit_unit<E: de::Error>(self) -> std::result::Result<String, E> {
            Ok(String::new())
        }
    }
    deserializer.deserialize_any(V)
}

fn de_opt_u64<'de, D>(deserializer: D) -> std::result::Result<Option<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    struct V;
    impl<'de> Visitor<'de> for V {
        type Value = Option<u64>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("optional u64 or numeric string")
        }
        fn visit_u64<E: de::Error>(self, v: u64) -> std::result::Result<Option<u64>, E> {
            Ok(Some(v))
        }
        fn visit_i64<E: de::Error>(self, v: i64) -> std::result::Result<Option<u64>, E> {
            Ok(u64::try_from(v).ok())
        }
        fn visit_f64<E: de::Error>(self, v: f64) -> std::result::Result<Option<u64>, E> {
            Ok((v >= 0.0).then_some(v as u64))
        }
        fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<Option<u64>, E> {
            let t = v.trim();
            if t.is_empty() {
                return Ok(None);
            }
            Ok(t.parse::<u64>().ok())
        }
        fn visit_none<E: de::Error>(self) -> std::result::Result<Option<u64>, E> {
            Ok(None)
        }
        fn visit_unit<E: de::Error>(self) -> std::result::Result<Option<u64>, E> {
            Ok(None)
        }
        fn visit_bool<E: de::Error>(self, _: bool) -> std::result::Result<Option<u64>, E> {
            Ok(None)
        }
    }
    deserializer.deserialize_any(V)
}

fn adjust_item_ts(ts: Option<i64>, tz_offset: Option<i64>) -> Option<i64> {
    let raw = ts.filter(|&t| t > 0)?;

    Some(raw - tz_offset.unwrap_or(0))
}

fn de_opt_timestamp<'de, D>(deserializer: D) -> std::result::Result<Option<i64>, D::Error>
where
    D: Deserializer<'de>,
{
    struct V;
    impl<'de> Visitor<'de> for V {
        type Value = Option<i64>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("unix timestamp or ISO-8601 datetime string")
        }
        fn visit_i64<E: de::Error>(self, v: i64) -> std::result::Result<Option<i64>, E> {
            Ok((v > 0).then_some(v))
        }
        fn visit_u64<E: de::Error>(self, v: u64) -> std::result::Result<Option<i64>, E> {
            Ok(i64::try_from(v).ok().filter(|&x| x > 0))
        }
        fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<Option<i64>, E> {
            let t = v.trim();
            if t.is_empty() {
                return Ok(None);
            }
            if let Ok(n) = t.parse::<i64>() {
                return Ok((n > 0).then_some(n));
            }

            let core = t.get(..19).unwrap_or(t);
            if let Ok(ndt) = NaiveDateTime::parse_from_str(core, "%Y-%m-%dT%H:%M:%S") {
                return Ok(Some(ndt.and_utc().timestamp()));
            }
            if let Ok(ndt) = NaiveDateTime::parse_from_str(core, "%Y-%m-%d %H:%M:%S") {
                return Ok(Some(ndt.and_utc().timestamp()));
            }
            Ok(None)
        }
        fn visit_none<E: de::Error>(self) -> std::result::Result<Option<i64>, E> {
            Ok(None)
        }
        fn visit_unit<E: de::Error>(self) -> std::result::Result<Option<i64>, E> {
            Ok(None)
        }
        fn visit_bool<E: de::Error>(self, _: bool) -> std::result::Result<Option<i64>, E> {
            Ok(None)
        }
    }
    deserializer.deserialize_any(V)
}

fn de_opt_i64<'de, D>(deserializer: D) -> std::result::Result<Option<i64>, D::Error>
where
    D: Deserializer<'de>,
{
    struct V;
    impl<'de> Visitor<'de> for V {
        type Value = Option<i64>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("optional i64 or numeric string")
        }
        fn visit_i64<E: de::Error>(self, v: i64) -> std::result::Result<Option<i64>, E> {
            Ok(Some(v))
        }
        fn visit_u64<E: de::Error>(self, v: u64) -> std::result::Result<Option<i64>, E> {
            Ok(i64::try_from(v).ok())
        }
        fn visit_f64<E: de::Error>(self, v: f64) -> std::result::Result<Option<i64>, E> {
            Ok(Some(v as i64))
        }
        fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<Option<i64>, E> {
            let t = v.trim();
            if t.is_empty() {
                return Ok(None);
            }
            Ok(t.parse::<i64>().ok())
        }
        fn visit_none<E: de::Error>(self) -> std::result::Result<Option<i64>, E> {
            Ok(None)
        }
        fn visit_unit<E: de::Error>(self) -> std::result::Result<Option<i64>, E> {
            Ok(None)
        }
        fn visit_bool<E: de::Error>(self, _: bool) -> std::result::Result<Option<i64>, E> {
            Ok(None)
        }
    }
    deserializer.deserialize_any(V)
}

fn de_u32<'de, D>(deserializer: D) -> std::result::Result<u32, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(de_opt_u64(deserializer)?
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(0))
}

fn de_f64<'de, D>(deserializer: D) -> std::result::Result<f64, D::Error>
where
    D: Deserializer<'de>,
{
    struct V;
    impl<'de> Visitor<'de> for V {
        type Value = f64;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("f64 or numeric string")
        }
        fn visit_f64<E: de::Error>(self, v: f64) -> std::result::Result<f64, E> {
            Ok(if v.is_finite() { v } else { 0.0 })
        }
        fn visit_i64<E: de::Error>(self, v: i64) -> std::result::Result<f64, E> {
            Ok(v as f64)
        }
        fn visit_u64<E: de::Error>(self, v: u64) -> std::result::Result<f64, E> {
            Ok(v as f64)
        }
        fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<f64, E> {
            let cleaned = v.trim().trim_start_matches('$').replace(',', "");
            if cleaned.is_empty() {
                return Ok(0.0);
            }
            Ok(cleaned
                .parse::<f64>()
                .ok()
                .filter(|n| n.is_finite())
                .unwrap_or(0.0))
        }
        fn visit_none<E: de::Error>(self) -> std::result::Result<f64, E> {
            Ok(0.0)
        }
        fn visit_unit<E: de::Error>(self) -> std::result::Result<f64, E> {
            Ok(0.0)
        }
        fn visit_bool<E: de::Error>(self, _: bool) -> std::result::Result<f64, E> {
            Ok(0.0)
        }
    }
    deserializer.deserialize_any(V)
}

fn de_bool_loose<'de, D>(deserializer: D) -> std::result::Result<bool, D::Error>
where
    D: Deserializer<'de>,
{
    struct V;
    impl<'de> Visitor<'de> for V {
        type Value = bool;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("bool, 0/1 integer, or string")
        }
        fn visit_bool<E: de::Error>(self, v: bool) -> std::result::Result<bool, E> {
            Ok(v)
        }
        fn visit_i64<E: de::Error>(self, v: i64) -> std::result::Result<bool, E> {
            Ok(v != 0)
        }
        fn visit_u64<E: de::Error>(self, v: u64) -> std::result::Result<bool, E> {
            Ok(v != 0)
        }
        fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<bool, E> {
            Ok(matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "y"
            ))
        }
        fn visit_none<E: de::Error>(self) -> std::result::Result<bool, E> {
            Ok(false)
        }
        fn visit_unit<E: de::Error>(self) -> std::result::Result<bool, E> {
            Ok(false)
        }
    }
    deserializer.deserialize_any(V)
}

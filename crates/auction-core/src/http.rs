use crate::error::{AuctionError, Result};
use crate::site::Site;
use reqwest::StatusCode;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tracing::warn;

static RETRY_SEQUENCE: AtomicU64 = AtomicU64::new(0);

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

impl ClientConfig {
    pub fn for_site(site: Site) -> Self {
        Self {
            base_url: site.base_url().to_string(),
            timeout: Duration::from_secs(30),
            connect_timeout: Duration::from_secs(10),
            max_retries: 3,
            retry_base_delay: Duration::from_millis(250),
            user_agent: format!("auction-cli/{}", env!("CARGO_PKG_VERSION")),
            pool_max_idle_per_host: 32,
            auctions_per_page: 500,
            items_page_strategy: match site {
                Site::AuctionNation | Site::LocalAuctions => ItemsPageStrategy::Chunked(500),
                _ => ItemsPageStrategy::default(),
            },
            page_concurrency: 6,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct HttpClient {
    http: Arc<OnceLock<reqwest::Client>>,
    http_init: Arc<Mutex<()>>,
    config: ClientConfig,
}

impl HttpClient {
    pub fn new(config: ClientConfig) -> Self {
        Self {
            http: Arc::new(OnceLock::new()),
            http_init: Arc::new(Mutex::new(())),
            config,
        }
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
            .map_err(|source| AuctionError::Http {
                url: self.config.base_url.clone(),
                source,
            })?;
        let client = self.http.get_or_init(|| built);
        Ok(client)
    }

    pub fn url(&self, path: &str) -> String {
        format!(
            "{}/{}",
            self.config.base_url.trim_end_matches('/'),
            path.trim_start_matches('/')
        )
    }

    pub async fn get_json<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T> {
        let url = self.url(path);
        let http = self.http()?;
        let bytes = self.send_with_retry(&url, || http.get(&url)).await?;
        serde_json::from_slice(&bytes).map_err(|source| AuctionError::Json { url, source })
    }

    pub async fn get_text(&self, path: &str) -> Result<String> {
        let url = self.url(path);
        let http = self.http()?;
        let bytes = self.send_with_retry(&url, || http.get(&url)).await?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    pub async fn get_json_query<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<T> {
        let url = self.url(path);
        let http = self.http()?;
        let bytes = self
            .send_with_retry(&url, || http.get(&url).query(query))
            .await?;
        serde_json::from_slice(&bytes).map_err(|source| AuctionError::Json { url, source })
    }

    pub async fn post_form_json<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        form: &[(&str, String)],
    ) -> Result<T> {
        let url = self.url(path);
        let http = self.http()?;
        let bytes = self
            .send_with_retry(&url, || http.post(&url).form(form))
            .await?;
        serde_json::from_slice(&bytes).map_err(|source| AuctionError::Json { url, source })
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
                                return Err(AuctionError::Http {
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

                    return Err(AuctionError::HttpStatus {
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
                    return Err(AuctionError::Http {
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

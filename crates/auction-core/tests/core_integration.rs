use auction_core::{
    Auction, AuctionError, AuctionFilter, AuctionSort, AuctionSource, AuctionStatus,
    BidgalleryClient, ClientConfig, Condition, DiskCache, EnrichmentPipeline, FetchEngine,
    FetchOptions, ItemsPageStrategy, Listing, ListingFilter, ListingSort, ShowClosed, Site,
    compute_all_in, sort_auctions, sort_listings,
};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

type Handler = Arc<dyn Fn(&RecordedRequest) -> MockResponse + Send + Sync>;

#[derive(Debug, Clone)]
struct RecordedRequest {
    method: String,
    path: String,
    body: String,
}

impl RecordedRequest {
    fn form(&self) -> HashMap<String, String> {
        self.body
            .split('&')
            .filter(|pair| !pair.is_empty())
            .map(|pair| {
                let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
                (percent_decode(key), percent_decode(value))
            })
            .collect()
    }
}

struct MockResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl MockResponse {
    fn json(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            headers: vec![("Content-Type".to_string(), "application/json".to_string())],
            body: body.into(),
        }
    }

    fn ok_json(body: impl Into<String>) -> Self {
        Self::json(200, body)
    }

    fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_string(), value.to_string()));
        self
    }
}

struct MockServer {
    addr: SocketAddr,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    shutdown: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl MockServer {
    fn start<F>(handler: F) -> Self
    where
        F: Fn(&RecordedRequest) -> MockResponse + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
        let addr = listener.local_addr().expect("mock server addr");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let shutdown = Arc::new(AtomicBool::new(false));
        let handler: Handler = Arc::new(handler);
        let thread_requests = Arc::clone(&requests);
        let thread_shutdown = Arc::clone(&shutdown);
        let join = thread::spawn(move || {
            let mut connection_handles = Vec::new();
            while let Ok((stream, _)) = listener.accept() {
                if thread_shutdown.load(Ordering::SeqCst) {
                    break;
                }
                let handler = Arc::clone(&handler);
                let requests = Arc::clone(&thread_requests);
                connection_handles.push(thread::spawn(move || {
                    handle_connection(stream, handler, requests);
                }));
            }
            for handle in connection_handles {
                let _ = handle.join();
            }
        });
        Self {
            addr,
            requests,
            shutdown,
            join: Some(join),
        }
    }

    fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn requests(&self) -> Vec<RecordedRequest> {
        self.requests.lock().unwrap().clone()
    }

    fn request_count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn handle_connection(
    mut stream: TcpStream,
    handler: Handler,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        if let Some(pos) = find_subsequence(&buffer, b"\r\n\r\n") {
            break pos;
        }
        match stream.read(&mut chunk) {
            Ok(0) => return,
            Ok(n) => buffer.extend_from_slice(&chunk[..n]),
            Err(_) => return,
        }
    };
    let head = String::from_utf8_lossy(&buffer[..header_end]).into_owned();
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or("");
    let mut request_parts = request_line.split_whitespace();
    let method = request_parts.next().unwrap_or("").to_string();
    let path = request_parts.next().unwrap_or("").to_string();
    let mut content_length = 0usize;
    for line in lines {
        if let Some((key, value)) = line.split_once(':')
            && key.trim().eq_ignore_ascii_case("content-length")
        {
            content_length = value.trim().parse().unwrap_or(0);
        }
    }
    let body_start = header_end + 4;
    while buffer.len() < body_start + content_length {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => buffer.extend_from_slice(&chunk[..n]),
            Err(_) => break,
        }
    }
    let body_end = (body_start + content_length).min(buffer.len());
    let body = String::from_utf8_lossy(&buffer[body_start..body_end]).into_owned();
    let request = RecordedRequest { method, path, body };
    requests.lock().unwrap().push(request.clone());
    let response = handler(&request);
    let mut head = format!(
        "HTTP/1.1 {} {}\r\n",
        response.status,
        reason_phrase(response.status)
    );
    for (name, value) in &response.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\n\r\n",
        response.body.len()
    ));
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(response.body.as_bytes());
    let _ = stream.flush();
    let _ = stream.shutdown(Shutdown::Both);
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(high), Some(low)) = (hex_value(bytes[i + 1]), hex_value(bytes[i + 2]))
                {
                    out.push((high << 4) | low);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        404 => "Not Found",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Response",
    }
}

fn client_config(base_url: &str) -> ClientConfig {
    ClientConfig {
        base_url: base_url.to_string(),
        timeout: Duration::from_secs(5),
        connect_timeout: Duration::from_secs(2),
        max_retries: 2,
        retry_base_delay: Duration::from_millis(10),
        auctions_per_page: 500,
        items_page_strategy: ItemsPageStrategy::AllWithFallback(500),
        page_concurrency: 4,
        ..ClientConfig::for_site(Site::Bidrl)
    }
}

fn raw_item(id: u64, title: &str) -> Value {
    json!({
        "id": id,
        "auction_id": 100,
        "lot_number": format!("A{id}"),
        "title": title
    })
}

fn default_options(cache_policy: auction_core::CachePolicy) -> FetchOptions {
    FetchOptions {
        concurrency: 4,
        cache_policy,
        show_closed: ShowClosed::Open,
    }
}

fn find_listing(listings: &[Listing], id: u64) -> &Listing {
    listings
        .iter()
        .find(|listing| listing.id == id)
        .expect("listing present")
}

fn expected_all_in(bid: f64, bp: f64, tax: f64, fee: f64) -> f64 {
    let with_bp = bid * (1.0 + bp.max(0.0) / 100.0);
    let with_tax = with_bp * (1.0 + tax.max(0.0) / 100.0);
    (((with_tax + fee.max(0.0)) * 100.0).round()) / 100.0
}

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn temp_cache_dir(label: &str) -> PathBuf {
    let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "auction_it_{label}_{}_{}_{}",
        std::process::id(),
        sequence,
        nanos
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[tokio::test]
async fn clean_text_and_enrichment_end_to_end() {
    let items = vec![
        raw_item(1, "<p>Good <b>condition</b><br/>Tested</p>"),
        raw_item(2, "Weight &lt; 5 lbs (Retail $129)"),
        raw_item(3, "Size < 12\" wide (Retail $80)"),
        raw_item(4, "Box Damaged - Brand New"),
        raw_item(5, "New Balance 574 Shoes"),
        raw_item(6, "Never used, can be used indoors"),
        raw_item(7, "Damaged Cracked Screen"),
        raw_item(8, "No damage, factory sealed"),
    ];
    let body = json!({
        "total": 8,
        "page": 1,
        "total_pages": 1,
        "items": items
    })
    .to_string();
    let server = MockServer::start(move |req| {
        if req.path == "/api/getitems" && req.method == "POST" {
            MockResponse::ok_json(body.clone())
        } else {
            MockResponse::json(404, "{}")
        }
    });
    let client = Arc::new(BidgalleryClient::new(
        Site::Bidrl,
        client_config(&server.base_url()),
    ));
    let pipeline = Arc::new(EnrichmentPipeline::with_reseller_defaults(Some(0.0)));
    let engine = FetchEngine::new(client, None, pipeline);
    let report = engine
        .fetch_listings(
            vec![auction_core::AuctionTarget::by_id(100)],
            &default_options(auction_core::CachePolicy::Disabled),
            |_| {},
        )
        .await;
    assert!(report.errors.is_empty());
    assert_eq!(report.listings.len(), 8);

    let html = find_listing(&report.listings, 1);
    assert_eq!(html.title, "Good condition Tested");
    assert_eq!(html.condition, Condition::Unknown);

    let less = find_listing(&report.listings, 2);
    assert_eq!(less.title, "Weight < 5 lbs (Retail $129)");
    assert_eq!(less.retail_price, Some(129.0));
    assert_eq!(less.condition, Condition::Unknown);

    let wide = find_listing(&report.listings, 3);
    assert_eq!(wide.title, "Size < 12\" wide (Retail $80)");
    assert_eq!(wide.retail_price, Some(80.0));

    let box_damaged = find_listing(&report.listings, 4);
    assert_eq!(box_damaged.condition, Condition::OpenBox);

    let new_balance = find_listing(&report.listings, 5);
    assert_eq!(new_balance.condition, Condition::Unknown);

    let never_used = find_listing(&report.listings, 6);
    assert_eq!(never_used.condition, Condition::Unknown);

    let cracked = find_listing(&report.listings, 7);
    assert_eq!(cracked.condition, Condition::Damaged);

    let sealed = find_listing(&report.listings, 8);
    assert_eq!(sealed.condition, Condition::Sealed);

    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].path, "/api/getitems");
}

#[tokio::test]
async fn all_with_fallback_reassembles_chunked_pages_and_filters_bogus_ids() {
    let handler = move |req: &RecordedRequest| {
        if req.path != "/api/getitems" || req.method != "POST" {
            return MockResponse::json(404, "{}");
        }
        let form = req.form();
        let perpage = form.get("filters[perpage]").cloned().unwrap_or_default();
        let page = form.get("filters[page]").cloned().unwrap_or_default();
        if perpage == "all" {
            let body = json!({
                "total": 5,
                "page": 1,
                "total_pages": 1,
                "items": [raw_item(1, "Item 1"), raw_item(2, "Item 2")]
            });
            MockResponse::ok_json(body.to_string())
        } else if page == "1" {
            let body = json!({
                "total": 5,
                "page": 1,
                "total_pages": 2,
                "items": [
                    raw_item(1, "Item 1"),
                    raw_item(2, "Item 2"),
                    json!({"id": 0, "auction_id": 100, "title": "Bogus Zero"}),
                    json!({"auction_id": 100, "title": "Missing Id"})
                ]
            });
            MockResponse::ok_json(body.to_string())
        } else if page == "2" {
            let body = json!({
                "total": 5,
                "page": 2,
                "total_pages": 2,
                "items": [
                    raw_item(3, "Item 3"),
                    raw_item(4, "Item 4"),
                    raw_item(5, "Item 5")
                ]
            });
            MockResponse::ok_json(body.to_string())
        } else {
            MockResponse::ok_json(json!({"total": 0, "items": []}).to_string())
        }
    };
    let server = MockServer::start(handler);
    let mut config = client_config(&server.base_url());
    config.items_page_strategy = ItemsPageStrategy::AllWithFallback(3);
    let client = BidgalleryClient::new(Site::Bidrl, config);

    let listings = client
        .list_auction_items(100, ShowClosed::Open)
        .await
        .unwrap();
    let ids: Vec<u64> = listings.iter().map(|listing| listing.id).collect();
    assert_eq!(ids, vec![1, 2, 3, 4, 5]);
    let titles: Vec<&str> = listings
        .iter()
        .map(|listing| listing.title.as_str())
        .collect();
    assert_eq!(
        titles,
        vec!["Item 1", "Item 2", "Item 3", "Item 4", "Item 5"]
    );

    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    let perpages: Vec<String> = requests
        .iter()
        .map(|req| {
            req.form()
                .get("filters[perpage]")
                .cloned()
                .unwrap_or_default()
        })
        .collect();
    assert_eq!(perpages, vec!["all", "3", "3"]);
    let pages: Vec<String> = requests
        .iter()
        .map(|req| req.form().get("filters[page]").cloned().unwrap_or_default())
        .collect();
    assert_eq!(pages, vec!["1", "1", "2"]);
}

#[tokio::test]
async fn http_200_error_payloads_are_rejected_as_invalid_response() {
    let handler = move |req: &RecordedRequest| {
        if req.path != "/api/ItemData" {
            return MockResponse::json(404, "{}");
        }
        let form = req.form();
        match form.get("item_id").map(String::as_str) {
            Some("1") => MockResponse::ok_json(r#"{"error":"Item not found"}"#),
            Some("2") => MockResponse::ok_json("{}"),
            Some("3") => MockResponse::ok_json(r#"{"id":0,"title":"Zero"}"#),
            _ => MockResponse::ok_json(r#"{"id":9,"title":"Valid"}"#),
        }
    };
    let server = MockServer::start(handler);
    let client = Arc::new(BidgalleryClient::new(
        Site::Bidrl,
        client_config(&server.base_url()),
    ));
    let pipeline = Arc::new(EnrichmentPipeline::default());
    let engine = FetchEngine::new(client, None, pipeline);

    for item_id in [1u64, 2u64, 3u64] {
        let err = engine
            .fetch_item_detail(item_id, 100, None)
            .await
            .expect_err("invalid payload must fail");
        match err {
            AuctionError::InvalidResponse { url, message } => {
                assert!(url.ends_with("/api/ItemData"));
                assert!(!message.is_empty());
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }
    assert_eq!(server.request_count(), 3);
}

#[tokio::test]
async fn item_detail_tax_override_and_retail_clearing() {
    let detail_body = json!({
        "id": 9,
        "auction_id": 100,
        "title": "Widget (Retail $100)",
        "item_description": "",
        "current_bid": 10.0,
        "minimum_bid": 12.0,
        "starting_bid": 5.0,
        "buyer_premium": 10.0,
        "tax_rate": 7.75,
        "tax": 0.0,
        "convenience_fee": 5.0,
        "quantity": 1
    })
    .to_string();
    let server = MockServer::start(move |req| {
        if req.path == "/api/ItemData" && req.method == "POST" {
            MockResponse::ok_json(detail_body.clone())
        } else {
            MockResponse::json(404, "{}")
        }
    });
    let client = Arc::new(BidgalleryClient::new(
        Site::Bidrl,
        client_config(&server.base_url()),
    ));
    let pipeline = Arc::new(EnrichmentPipeline::with_reseller_defaults(Some(0.0)));
    let engine = FetchEngine::new(client, None, Arc::clone(&pipeline));

    let api_tax = engine.fetch_item_detail(9, 100, None).await.unwrap();
    assert_eq!(api_tax.tax_rate_pct, 7.75);
    assert_eq!(api_tax.retail_price, Some(100.0));
    assert_eq!(api_tax.all_in_cost, expected_all_in(10.0, 10.0, 7.75, 5.0));
    assert_eq!(api_tax.all_in_cost, compute_all_in(10.0, 10.0, 7.75, 5.0));
    assert_eq!(
        api_tax.next_bid_all_in,
        expected_all_in(12.0, 10.0, 7.75, 5.0)
    );
    assert!(api_tax.est_gross_spread.is_some());
    assert!(api_tax.retail_discount_pct.is_some());

    let zero_tax = engine.fetch_item_detail(9, 100, Some(0.0)).await.unwrap();
    assert_eq!(zero_tax.tax_rate_pct, 0.0);
    assert_eq!(zero_tax.all_in_cost, expected_all_in(10.0, 10.0, 0.0, 5.0));
    assert_eq!(zero_tax.all_in_cost, compute_all_in(10.0, 10.0, 0.0, 5.0));
    assert_eq!(
        zero_tax.next_bid_all_in,
        expected_all_in(12.0, 10.0, 0.0, 5.0)
    );
    assert!(zero_tax.all_in_cost < api_tax.all_in_cost);

    let custom_tax = engine.fetch_item_detail(9, 100, Some(9.5)).await.unwrap();
    assert_eq!(custom_tax.tax_rate_pct, 9.5);
    assert_eq!(
        custom_tax.all_in_cost,
        expected_all_in(10.0, 10.0, 9.5, 5.0)
    );
    assert_eq!(custom_tax.all_in_cost, compute_all_in(10.0, 10.0, 9.5, 5.0));
    assert_eq!(
        custom_tax.next_bid_all_in,
        expected_all_in(12.0, 10.0, 9.5, 5.0)
    );
    assert!(custom_tax.all_in_cost > zero_tax.all_in_cost);

    let mut stale = engine.fetch_item_detail(9, 100, None).await.unwrap();
    assert!(stale.est_gross_spread.is_some());
    assert!(stale.retail_discount_pct.is_some());
    stale.title = "Plain Widget".to_string();
    stale.description.clear();
    stale.retail_price = None;
    pipeline.enrich_detail(&mut stale, None);
    assert_eq!(stale.retail_price, None);
    assert_eq!(stale.est_gross_spread, None);
    assert_eq!(stale.retail_discount_pct, None);
}

#[tokio::test]
async fn retry_honors_retry_after_header() {
    let calls = Arc::new(AtomicUsize::new(0));
    let handler_calls = Arc::clone(&calls);
    let server = MockServer::start(move |req| {
        if req.path != "/api/categories" || req.method != "GET" {
            return MockResponse::json(404, "{}");
        }
        let call = handler_calls.fetch_add(1, Ordering::SeqCst);
        if call == 0 {
            MockResponse::json(429, r#"{"error":"slow down"}"#).header("Retry-After", "1")
        } else {
            MockResponse::ok_json(r#"[{"id":1,"name":"Tools"}]"#)
        }
    });
    let mut config = client_config(&server.base_url());
    config.max_retries = 2;
    config.retry_base_delay = Duration::from_millis(1);
    let client = BidgalleryClient::new(Site::Bidrl, config);
    let started = Instant::now();
    let categories = client.list_categories().await.unwrap();
    let elapsed = started.elapsed();
    assert_eq!(categories.len(), 1);
    assert_eq!(categories[0].name, "Tools");
    assert!(
        elapsed >= Duration::from_millis(900),
        "elapsed {elapsed:?} did not honor Retry-After"
    );
    assert_eq!(server.request_count(), 2);
}

#[tokio::test]
async fn retry_recovers_after_server_errors_and_concurrent_retries_succeed() {
    let calls = Arc::new(AtomicUsize::new(0));
    let handler_calls = Arc::clone(&calls);
    let body = json!({
        "total": 1,
        "page": 1,
        "total_pages": 1,
        "items": [raw_item(1, "Recovered Item")]
    })
    .to_string();
    let server = MockServer::start(move |req| {
        if req.path != "/api/getitems" || req.method != "POST" {
            return MockResponse::json(404, "{}");
        }
        let call = handler_calls.fetch_add(1, Ordering::SeqCst);
        if call < 2 {
            MockResponse::json(500, r#"{"error":"temporary"}"#)
        } else {
            MockResponse::ok_json(body.clone())
        }
    });
    let mut config = client_config(&server.base_url());
    config.max_retries = 3;
    config.retry_base_delay = Duration::from_millis(5);
    let client = BidgalleryClient::new(Site::Bidrl, config);
    let listings = client
        .list_auction_items(100, ShowClosed::Open)
        .await
        .unwrap();
    assert_eq!(listings.len(), 1);
    assert_eq!(listings[0].id, 1);
    assert_eq!(server.request_count(), 3);

    let concurrent_calls = Arc::new(AtomicUsize::new(0));
    let concurrent_handler_calls = Arc::clone(&concurrent_calls);
    let concurrent_body = json!({
        "total": 1,
        "page": 1,
        "total_pages": 1,
        "items": [raw_item(7, "Concurrent Item")]
    })
    .to_string();
    let concurrent_server = MockServer::start(move |req| {
        if req.path != "/api/getitems" || req.method != "POST" {
            return MockResponse::json(404, "{}");
        }
        let call = concurrent_handler_calls.fetch_add(1, Ordering::SeqCst);
        if call < 2 {
            MockResponse::json(500, r#"{"error":"temporary"}"#)
        } else {
            MockResponse::ok_json(concurrent_body.clone())
        }
    });
    let mut concurrent_config = client_config(&concurrent_server.base_url());
    concurrent_config.max_retries = 3;
    concurrent_config.retry_base_delay = Duration::from_millis(20);
    let concurrent_client = BidgalleryClient::new(Site::Bidrl, concurrent_config);
    let first = concurrent_client.list_auction_items(100, ShowClosed::Open);
    let second = concurrent_client.list_auction_items(100, ShowClosed::Open);
    let (first_result, second_result) = tokio::join!(first, second);
    assert_eq!(first_result.unwrap()[0].id, 7);
    assert_eq!(second_result.unwrap()[0].id, 7);
    assert!(concurrent_server.request_count() >= 3);
}

#[derive(Serialize)]
struct LegacyEnvelope<T> {
    schema_version: u32,
    created_at_ms: u64,
    payload: T,
}

#[test]
fn cache_ttl_schema_mismatch_key_validation_and_temp_cleanup() {
    let dir = temp_cache_dir("cache");
    let cache = DiskCache::open(dir.clone()).unwrap();

    cache.put("sample", &vec![1u8, 2, 3]).unwrap();
    assert_eq!(
        cache.get::<Vec<u8>>("sample", Duration::from_secs(60)),
        Some(vec![1u8, 2, 3])
    );
    assert_eq!(cache.get::<Vec<u8>>("sample", Duration::ZERO), None);
    assert_eq!(
        cache.get::<Vec<u8>>("sample", Duration::from_millis(500)),
        Some(vec![1u8, 2, 3])
    );

    cache.put("short", &String::from("value")).unwrap();
    assert_eq!(
        cache.get::<String>("short", Duration::from_secs(30)),
        Some("value".to_string())
    );
    thread::sleep(Duration::from_millis(250));
    assert_eq!(
        cache.get::<String>("short", Duration::from_millis(150)),
        None
    );
    assert_eq!(
        cache.get::<String>("short", Duration::from_secs(30)),
        Some("value".to_string())
    );

    let stale = LegacyEnvelope {
        schema_version: 3,
        created_at_ms: now_unix_ms(),
        payload: vec![9u8],
    };
    let stale_bytes = postcard::to_allocvec(&stale).unwrap();
    std::fs::write(dir.join("stale.bin"), stale_bytes).unwrap();
    assert_eq!(cache.get::<Vec<u8>>("stale", Duration::from_secs(60)), None);

    for key in [
        "",
        "/absolute",
        "a/b",
        "a\\b",
        "..",
        "../escape",
        "nested/../../escape",
        "null\0byte",
    ] {
        let put_error = cache.put(key, &"bad").unwrap_err();
        assert!(matches!(put_error, AuctionError::Cache(_)));
        assert!(cache.get::<String>(key, Duration::from_secs(60)).is_none());
    }
    assert!(!dir.parent().unwrap().join("escape.bin").exists());

    std::fs::create_dir_all(dir.join("blocked.bin")).unwrap();
    let rename_error = cache.put("blocked", &"value").unwrap_err();
    assert!(matches!(rename_error, AuctionError::Io(_)));
    let temporary_leftovers: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".tmp"))
        .collect();
    assert!(temporary_leftovers.is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn cache_hit_backfills_target_metadata_without_extra_http() {
    let body = json!({
        "total": 1,
        "page": 1,
        "total_pages": 1,
        "items": [{
            "id": 1001,
            "auction_id": 100,
            "lot_number": "A1",
            "title": "Widget (Retail $50)",
            "current_bid": 10,
            "starting_bid": 1,
            "buyer_premium": 0
        }]
    })
    .to_string();
    let server = MockServer::start(move |req| {
        if req.path == "/api/getitems" && req.method == "POST" {
            MockResponse::ok_json(body.clone())
        } else {
            MockResponse::json(404, "{}")
        }
    });
    let dir = temp_cache_dir("backfill");
    let cache = Arc::new(DiskCache::open(dir.clone()).unwrap());
    let client = Arc::new(BidgalleryClient::new(
        Site::Bidrl,
        client_config(&server.base_url()),
    ));
    let pipeline = Arc::new(EnrichmentPipeline::with_reseller_defaults(Some(0.0)));
    let engine = FetchEngine::new(Arc::clone(&client), Some(cache), pipeline);
    let options = default_options(auction_core::CachePolicy::Ttl(Duration::from_secs(60)));

    let first = engine
        .fetch_listings(
            vec![auction_core::AuctionTarget::by_id(100)],
            &options,
            |_| {},
        )
        .await;
    assert_eq!(first.stats.network_fetches, 1);
    assert_eq!(first.stats.cache_hits, 0);
    assert_eq!(server.request_count(), 1);
    let first_listing = &first.listings[0];
    assert_eq!(first_listing.affiliate_name, "");
    assert_eq!(first_listing.city, "");
    assert_eq!(first_listing.state, "");
    assert_eq!(first_listing.auction_title, "");

    let target = auction_core::AuctionTarget {
        id: 100,
        affiliate_name: "Turlock".to_string(),
        city: "Turlock".to_string(),
        state: "CA".to_string(),
        title: "Tools Auction".to_string(),
    };
    let second = engine.fetch_listings(vec![target], &options, |_| {}).await;
    assert_eq!(server.request_count(), 1);
    assert_eq!(second.stats.network_fetches, 0);
    assert_eq!(second.stats.cache_hits, 1);
    let cached = &second.listings[0];
    assert_eq!(cached.affiliate_name, "Turlock");
    assert_eq!(cached.city, "Turlock");
    assert_eq!(cached.state, "CA");
    assert_eq!(cached.auction_title, "Tools Auction");
    assert_eq!(cached.all_in_cost, 10.0);

    let _ = std::fs::remove_dir_all(&dir);
}

fn make_auction(id: u64, title: &str, ends_at: Option<i64>, item_count: u32) -> Auction {
    Auction {
        id,
        title: title.to_string(),
        status: AuctionStatus::Closed,
        item_count,
        starts_at: None,
        ends_at,
        last_item_closes_at: None,
        address: String::new(),
        city: "Turlock".to_string(),
        state: "CA".to_string(),
        zip: "95380".to_string(),
        affiliate_id: Some(1),
        affiliate_name: "Turlock".to_string(),
        url: format!("https://www.bidrl.com/auction/{id}/bidgallery/"),
        slug: format!("auction-{id}"),
        thumb_url: None,
        completed: true,
    }
}

fn make_listing(
    id: u64,
    title: &str,
    current_bid: f64,
    end_time: Option<i64>,
    condition: Condition,
) -> Listing {
    Listing {
        id,
        auction_id: 100,
        lot_number: format!("A{id}"),
        title: title.to_string(),
        description: String::new(),
        quantity: 1,
        category_id: Some(1),
        category_name: "Tools".to_string(),
        current_bid,
        minimum_bid: current_bid,
        starting_bid: 1.0,
        buy_now: None,
        bid_count: 0,
        buyer_premium_pct: 0.0,
        tax_rate_pct: 0.0,
        convenience_fee: 0.0,
        has_reserve: false,
        reserve_met: false,
        bidding_extended: false,
        start_time: None,
        end_time,
        display_end_time: String::new(),
        auction_title: String::new(),
        affiliate_name: String::new(),
        address: String::new(),
        city: String::new(),
        state: "CA".to_string(),
        zip: String::new(),
        url: format!("https://www.bidrl.com/auction/100/item/{id}/"),
        thumb_url: None,
        images: Vec::new(),
        retail_price: None,
        condition,
        all_in_cost: 0.0,
        next_bid_all_in: 0.0,
        retail_discount_pct: None,
        est_gross_spread: None,
    }
}

#[test]
fn auction_sorting_and_filters() {
    let mut auctions = vec![
        make_auction(1, "Auction One", Some(1000), 2),
        make_auction(2, "Auction Two", Some(3000), 2),
        make_auction(3, "Auction Three", Some(2000), 2),
        make_auction(4, "Auction Four", None, 2),
        make_auction(5, "Auction Five", Some(3000), 2),
    ];
    sort_auctions(&mut auctions, AuctionSort::EndedRecently);
    let ended_ids: Vec<u64> = auctions.iter().map(|auction| auction.id).collect();
    assert_eq!(ended_ids, vec![5, 2, 3, 1, 4]);

    sort_auctions(&mut auctions, AuctionSort::EndingSoon);
    let ending_ids: Vec<u64> = auctions.iter().map(|auction| auction.id).collect();
    assert_eq!(ending_ids[0], 1);
    assert_eq!(ending_ids[4], 4);
    assert_ne!(ending_ids, ended_ids);

    let filter = AuctionFilter {
        include_empty: true,
        ending_within: Some(Duration::from_secs(2100)),
        ..AuctionFilter::default()
    };
    let matched = filter.apply(auctions.clone(), 0, AuctionSort::EndingSoon);
    let matched_ids: Vec<u64> = matched.iter().map(|auction| auction.id).collect();
    assert_eq!(matched_ids, vec![1, 3]);
    let recent = filter.apply(auctions, 0, AuctionSort::EndedRecently);
    let recent_ids: Vec<u64> = recent.iter().map(|auction| auction.id).collect();
    assert_eq!(recent_ids, vec![3, 1]);
}

#[test]
fn listing_natural_sort_and_filters_with_nan() {
    let mut lots = Vec::new();
    for (index, lot) in ["A10", "A2", "A1", "B2", "100", "20"].iter().enumerate() {
        let mut listing =
            make_listing(index as u64 + 1, "Lot", 1.0, Some(1000), Condition::Unknown);
        listing.lot_number = (*lot).to_string();
        lots.push(listing);
    }
    sort_listings(&mut lots, ListingSort::LotAsc);
    let sorted_lots: Vec<&str> = lots
        .iter()
        .map(|listing| listing.lot_number.as_str())
        .collect();
    assert_eq!(sorted_lots, vec!["20", "100", "A1", "A2", "A10", "B2"]);

    let mut l1 = make_listing(1, "DeWalt Drill Kit", 10.0, Some(1000), Condition::New);
    l1.minimum_bid = 12.0;
    l1.bid_count = 0;
    l1.retail_price = Some(100.0);
    l1.all_in_cost = 15.0;
    l1.retail_discount_pct = Some(85.0);
    l1.est_gross_spread = Some(85.0);

    let mut l2 = make_listing(2, "Bosch Sander", 50.0, Some(12000), Condition::Damaged);
    l2.bid_count = 3;
    l2.retail_price = Some(60.0);
    l2.all_in_cost = 20.0;
    l2.retail_discount_pct = Some(66.67);
    l2.est_gross_spread = Some(40.0);

    let mut l3 = make_listing(3, "Drill Bit Set", f64::NAN, Some(60000), Condition::Used);
    l3.minimum_bid = f64::NAN;
    l3.starting_bid = f64::NAN;
    l3.all_in_cost = f64::NAN;
    l3.bid_count = 1;

    let listing_list = vec![l1.clone(), l2.clone(), l3.clone()];
    let now_ts = 500;

    let regex_filter = ListingFilter {
        query: Some("^DeWalt".to_string()),
        regex: true,
        ..ListingFilter::default()
    };
    let regex_result = regex_filter.compile().unwrap().apply(
        listing_list.clone(),
        now_ts,
        ListingSort::EndingSoon,
        None,
    );
    let regex_ids: Vec<u64> = regex_result.iter().map(|listing| listing.id).collect();
    assert_eq!(regex_ids, vec![1]);

    let exclude_filter = ListingFilter {
        query: Some("drill".to_string()),
        exclude: vec!["bit".to_string()],
        ..ListingFilter::default()
    };
    let exclude_result = exclude_filter.compile().unwrap().apply(
        listing_list.clone(),
        now_ts,
        ListingSort::EndingSoon,
        None,
    );
    let exclude_ids: Vec<u64> = exclude_result.iter().map(|listing| listing.id).collect();
    assert_eq!(exclude_ids, vec![1]);

    let spread_filter = ListingFilter {
        min_spread: Some(50.0),
        ..ListingFilter::default()
    };
    let spread_result = spread_filter.compile().unwrap().apply(
        listing_list.clone(),
        now_ts,
        ListingSort::EndingSoon,
        None,
    );
    let spread_ids: Vec<u64> = spread_result.iter().map(|listing| listing.id).collect();
    assert_eq!(spread_ids, vec![1]);

    let discount_filter = ListingFilter {
        min_discount_pct: Some(80.0),
        ..ListingFilter::default()
    };
    let discount_result = discount_filter.compile().unwrap().apply(
        listing_list.clone(),
        now_ts,
        ListingSort::EndingSoon,
        None,
    );
    let discount_ids: Vec<u64> = discount_result.iter().map(|listing| listing.id).collect();
    assert_eq!(discount_ids, vec![1]);

    let bid_filter = ListingFilter {
        max_bid: Some(20.0),
        ..ListingFilter::default()
    };
    let bid_result = bid_filter.compile().unwrap().apply(
        vec![l1.clone(), l2.clone()],
        now_ts,
        ListingSort::EndingSoon,
        None,
    );
    let bid_ids: Vec<u64> = bid_result.iter().map(|listing| listing.id).collect();
    assert_eq!(bid_ids, vec![1]);

    let condition_filter = ListingFilter {
        condition: Some(Condition::Damaged),
        ..ListingFilter::default()
    };
    let condition_result = condition_filter.compile().unwrap().apply(
        listing_list.clone(),
        now_ts,
        ListingSort::EndingSoon,
        None,
    );
    let condition_ids: Vec<u64> = condition_result.iter().map(|listing| listing.id).collect();
    assert_eq!(condition_ids, vec![2]);

    let ending_filter = ListingFilter {
        ending_within: Some(Duration::from_secs(500)),
        ..ListingFilter::default()
    };
    let ending_result = ending_filter.compile().unwrap().apply(
        listing_list.clone(),
        now_ts,
        ListingSort::EndingSoon,
        None,
    );
    let ending_ids: Vec<u64> = ending_result.iter().map(|listing| listing.id).collect();
    assert_eq!(ending_ids, vec![1]);

    let mut nan_sorted = listing_list;
    sort_listings(&mut nan_sorted, ListingSort::BidAsc);
    let nan_ids: Vec<u64> = nan_sorted.iter().map(|listing| listing.id).collect();
    assert_eq!(nan_ids, vec![1, 2, 3]);
    assert!(ListingFilter::default().compile().is_ok());
}

fn utc_wall_clock_timestamp(value: &str) -> i64 {
    chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%dT%H:%M:%S")
        .unwrap()
        .and_utc()
        .timestamp()
}

#[tokio::test]
async fn timestamp_quirks_are_preserved_end_to_end() {
    let auctions_body = json!({
        "data": [{
            "id": 10,
            "title": "Tools &amp; More",
            "status": "open",
            "item_count": 2,
            "starts": "2026-12-20T19:00:00-0700",
            "ends": "2026-12-20T20:00:00+0400",
            "last_item_closes": "2026-12-20T20:30:00+0400",
            "affiliate_id": 5,
            "aff_company_name": "Turlock",
            "completed": false
        }],
        "total_pages": 1
    })
    .to_string();
    let items_body = json!({
        "total": 2,
        "page": 1,
        "total_pages": 1,
        "items": [
            {
                "id": 11,
                "auction_id": 10,
                "title": "Item One",
                "start_time": 1700000000,
                "end_time": 1800000000,
                "timezone": -7200
            },
            {
                "id": 12,
                "auction_id": 10,
                "title": "Item Two",
                "end_time": 1800000000,
                "time_offset": 3600
            }
        ]
    })
    .to_string();
    let detail_21 = json!({
        "id": 21,
        "auction_id": 10,
        "title": "Detail One",
        "end_time_unix": 1800000000,
        "timezone": -7200
    })
    .to_string();
    let detail_22 = json!({
        "id": 22,
        "auction_id": 10,
        "title": "Detail Two",
        "end_time_unix": 1800000000,
        "timezone": -7200,
        "time_offset": 3600
    })
    .to_string();
    let detail_23 = json!({
        "id": 23,
        "auction_id": 10,
        "title": "Detail Three",
        "end_time": 1800000500,
        "timezone": -7200
    })
    .to_string();
    let server = MockServer::start(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/api/auctions") => MockResponse::ok_json(auctions_body.clone()),
        ("POST", "/api/getitems") => MockResponse::ok_json(items_body.clone()),
        ("POST", "/api/ItemData") => {
            let item_id = req.form().get("item_id").cloned().unwrap_or_default();
            match item_id.as_str() {
                "21" => MockResponse::ok_json(detail_21.clone()),
                "22" => MockResponse::ok_json(detail_22.clone()),
                "23" => MockResponse::ok_json(detail_23.clone()),
                _ => MockResponse::json(404, "{}"),
            }
        }
        _ => MockResponse::json(404, "{}"),
    });
    let client = BidgalleryClient::new(Site::Bidrl, client_config(&server.base_url()));

    let past = client.list_auctions(true).await.unwrap();
    assert_eq!(past.len(), 1);
    assert_eq!(past[0].id, 10);
    assert_eq!(past[0].title, "Tools & More");
    assert_eq!(past[0].status, AuctionStatus::Open);
    assert_eq!(
        past[0].starts_at,
        Some(utc_wall_clock_timestamp("2026-12-20T19:00:00"))
    );
    assert_eq!(
        past[0].ends_at,
        Some(utc_wall_clock_timestamp("2026-12-20T20:00:00"))
    );
    assert_eq!(
        past[0].last_item_closes_at,
        Some(utc_wall_clock_timestamp("2026-12-20T20:30:00"))
    );

    let open = client.list_auctions(false).await.unwrap();
    assert_eq!(open.len(), 1);
    let requests = server.requests();
    let auction_requests: Vec<HashMap<String, String>> = requests
        .iter()
        .filter(|req| req.path == "/api/auctions")
        .map(RecordedRequest::form)
        .collect();
    assert_eq!(auction_requests.len(), 2);
    assert_eq!(
        auction_requests[0].get("past_sales").map(String::as_str),
        Some("true")
    );
    assert_eq!(
        auction_requests[1].get("past_sales").map(String::as_str),
        Some("false")
    );

    let listings = client
        .list_auction_items(10, ShowClosed::Open)
        .await
        .unwrap();
    let item_one = find_listing(&listings, 11);
    assert_eq!(item_one.start_time, Some(1700007200));
    assert_eq!(item_one.end_time, Some(1800007200));
    let item_two = find_listing(&listings, 12);
    assert_eq!(item_two.end_time, Some(1799996400));

    let detail_21 = client.get_item_detail(21, 10).await.unwrap();
    assert_eq!(detail_21.id, 21);
    assert_eq!(detail_21.end_time, Some(1800007200));
    assert_eq!(detail_21.tax_rate_pct, 0.0);
    let detail_22 = client.get_item_detail(22, 10).await.unwrap();
    assert_eq!(detail_22.end_time, Some(1799996400));
    let detail_23 = client.get_item_detail(23, 10).await.unwrap();
    assert_eq!(detail_23.end_time, Some(1800007700));
}

#[tokio::test]
async fn placeholder_categories_and_affiliates_are_filtered_out() {
    let categories_body = json!([
        {"id": 1, "name": "Tools"},
        {"id": 2, "name": "PLEASE DON'T ADD OR REMOVE..."},
        {"id": 3, "name": "Home &amp; Garden"},
        {"id": 4, "name": "<b>Outdoor</b>"},
        {"id": null, "name": "No Id"}
    ])
    .to_string();
    let affiliates_body = json!({
        "data": [
            {
                "fullname": "Alice",
                "company_name": "Turlock Auction &amp; Co",
                "landing_page_slug": "turlock",
                "aff_city": "Turlock",
                "aff_state": "CA",
                "aff_zip": "95380",
                "aff_address": "1 Main St",
                "aff_phone": "555-0100",
                "aff_email": "alice@example.com"
            },
            {
                "fullname": "_Site Owner",
                "company_name": "BidRL",
                "landing_page_slug": "bidrl"
            },
            {
                "fullname": "Bob",
                "company_name": "   ",
                "landing_page_slug": "empty"
            }
        ]
    })
    .to_string();
    let server = MockServer::start(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/categories") => MockResponse::ok_json(categories_body.clone()),
        ("POST", "/api/affiliatedirectory") => MockResponse::ok_json(affiliates_body.clone()),
        _ => MockResponse::json(404, "{}"),
    });
    let client = BidgalleryClient::new(Site::Bidrl, client_config(&server.base_url()));

    let categories = client.list_categories().await.unwrap();
    let category_names: Vec<&str> = categories
        .iter()
        .map(|category| category.name.as_str())
        .collect();
    assert_eq!(category_names, vec!["Tools", "Home & Garden", "Outdoor"]);
    assert!(
        categories
            .iter()
            .all(|category| !category.name.contains("PLEASE DON'T ADD OR REMOVE"))
    );
    let category_ids: Vec<u64> = categories.iter().map(|category| category.id).collect();
    assert_eq!(category_ids, vec![1, 3, 4]);

    let affiliates = client.list_affiliates().await.unwrap();
    assert_eq!(affiliates.len(), 1);
    assert_eq!(affiliates[0].company_name, "Turlock Auction & Co");
    assert_eq!(affiliates[0].slug, "turlock");
    assert_eq!(affiliates[0].city, "Turlock");
    assert_eq!(affiliates[0].state, "CA");
    assert_eq!(affiliates[0].zip, "95380");
    assert_eq!(affiliates[0].address, "1 Main St");
    assert_eq!(affiliates[0].phone, "555-0100");
    assert_eq!(affiliates[0].email, "alice@example.com");

    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].method, "GET");
    assert_eq!(requests[0].path, "/api/categories");
    assert_eq!(requests[1].method, "POST");
    assert_eq!(requests[1].path, "/api/affiliatedirectory");
    let affiliate_requests: Vec<&RecordedRequest> = requests
        .iter()
        .filter(|req| req.path == "/api/affiliatedirectory")
        .collect();
    assert_eq!(
        affiliate_requests[0]
            .form()
            .get("filters[perpage]")
            .map(String::as_str),
        Some("500")
    );
}

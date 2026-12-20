use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

struct CliOutput {
    status: std::process::ExitStatus,
    stdout: String,
    stderr: String,
}

impl CliOutput {
    fn json(&self) -> Value {
        serde_json::from_str(&self.stdout).unwrap_or_else(|err| {
            panic!(
                "invalid json output: {err}\nstdout:\n{}\nstderr:\n{}",
                self.stdout, self.stderr
            )
        })
    }
}

fn run_cli(args: &[&str]) -> CliOutput {
    let mut child = Command::new(env!("CARGO_BIN_EXE_bidrl"))
        .args(args)
        .env_remove("BIDRL_BASE_URL")
        .env_remove("BIDRL_CACHE_DIR")
        .env_remove("BIDRL_TAX_RATE")
        .env_remove("BIDRL_CACHE_TTL")
        .env_remove("BIDRL_CONCURRENCY")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn bidrl");
    let mut stdout = child.stdout.take().expect("stdout pipe");
    let mut stderr = child.stderr.take().expect("stderr pipe");
    let stdout_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        buf
    });
    let stderr_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stderr.read_to_end(&mut buf);
        buf
    });
    let deadline = Instant::now() + Duration::from_secs(40);
    let status = loop {
        match child.try_wait().expect("wait child") {
            Some(status) => break status,
            None => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("bidrl timed out: {args:?}");
                }
                thread::sleep(Duration::from_millis(10));
            }
        }
    };
    let out = stdout_handle.join().expect("stdout reader");
    let err = stderr_handle.join().expect("stderr reader");
    CliOutput {
        status,
        stdout: String::from_utf8_lossy(&out).into_owned(),
        stderr: String::from_utf8_lossy(&err).into_owned(),
    }
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let seq = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "bidrl_cli_it_{label}_{}_{}_{}",
            std::process::id(),
            seq,
            nanos
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn str(&self) -> &str {
        self.path.to_str().expect("utf8 temp dir")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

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
        let addr = listener.local_addr().expect("mock addr");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let shutdown = Arc::new(AtomicBool::new(false));
        let handler: Handler = Arc::new(handler);
        let thread_requests = Arc::clone(&requests);
        let thread_shutdown = Arc::clone(&shutdown);
        let join = thread::spawn(move || {
            let mut connections = Vec::new();
            while let Ok((stream, _)) = listener.accept() {
                if thread_shutdown.load(Ordering::SeqCst) {
                    break;
                }
                let handler = Arc::clone(&handler);
                let requests = Arc::clone(&thread_requests);
                connections.push(thread::spawn(move || {
                    handle_connection(stream, handler, requests);
                }));
            }
            for connection in connections {
                let _ = connection.join();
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
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();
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
        500 => "Internal Server Error",
        _ => "Response",
    }
}

fn now_ts() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn future_ts() -> i64 {
    now_ts() + 7200
}

#[allow(clippy::too_many_arguments)]
fn auction_json(
    id: u64,
    title: &str,
    status: &str,
    item_count: u32,
    ends: i64,
    affiliate: &str,
    city: &str,
    state: &str,
    completed: bool,
) -> Value {
    json!({
        "id": id,
        "title": title,
        "status": status,
        "item_count": item_count,
        "starts": ends - 7200,
        "ends": ends,
        "last_item_closes": ends,
        "address": "123 Test St",
        "city": city,
        "state_abbreviation": state,
        "zip": "95380",
        "affiliate_id": 19,
        "aff_company_name": affiliate,
        "url": "",
        "auction_id_slug": format!("auction-{id}"),
        "main_thumb_url": "",
        "completed": completed
    })
}

fn auctions_body(auctions: Vec<Value>) -> String {
    json!({
        "data": auctions,
        "total_pages": 1
    })
    .to_string()
}

fn item_json(
    id: u64,
    auction_id: u64,
    title: &str,
    current_bid: f64,
    bid_count: u32,
    category: &str,
    end_time: i64,
) -> Value {
    json!({
        "id": id,
        "auction_id": auction_id,
        "lot_number": format!("LOT-{id}"),
        "title": title,
        "description": "",
        "quantity": 1,
        "category_id": 1,
        "category_name": category,
        "current_bid": current_bid,
        "minimum_bid": current_bid + 2.0,
        "starting_bid": current_bid,
        "buy_now": 0.0,
        "bid_count": bid_count,
        "buyer_premium": 10.0,
        "convenience_fee": 0.0,
        "has_reserve": false,
        "reserve_met": false,
        "bidding_extended": false,
        "end_time": end_time,
        "display_end_time": "2026-12-31 12:00:00",
        "auction_title": "Mock Auction",
        "item_address": "123 Test St",
        "mapping_city": "Turlock",
        "state": "CA",
        "mapping_zip": "95380",
        "item_url": "",
        "thumb_url": "",
        "images": []
    })
}

fn items_body(items: Vec<Value>) -> String {
    let total = items.len();
    json!({
        "total": total,
        "page": 1,
        "total_pages": 1,
        "items": items
    })
    .to_string()
}

fn detail_json() -> Value {
    json!({
        "id": 9,
        "auction_id": 100,
        "lot_number": "A9",
        "title": "Cordless Drill Kit (Retail $200)",
        "item_description": "Great condition drill kit",
        "auction_title": "Tools Auction",
        "category_name": "Tools",
        "current_bid": 100.0,
        "minimum_bid": 110.0,
        "starting_bid": 100.0,
        "buy_now": 150.0,
        "bid_count": 2,
        "buyer_premium": 10.0,
        "tax_rate": 7.75,
        "tax": 0.0,
        "convenience_fee": 5.0,
        "quantity": 3,
        "viewed": 12,
        "highbidder_username": "alice",
        "has_reserve": true,
        "reserve_met": false,
        "bidding_status": "Open",
        "end_time_unix": future_ts(),
        "end_time_display": "2026-12-31 12:00:00",
        "timezone": 0,
        "mapping_address": "123 Test St",
        "mapping_city": "Turlock",
        "state_abbreviation": "CA",
        "mapping_zip": "95380",
        "shipping_from_zip": "95380",
        "payment_happens": "Cash on pickup",
        "removal_happens": "Bring help",
        "disclaimers": "All sales final",
        "url": "",
        "images": [],
        "bid_history": []
    })
}

fn request_forms(server: &MockServer, path: &str) -> Vec<HashMap<String, String>> {
    server
        .requests()
        .into_iter()
        .filter(|req| req.path == path)
        .map(|req| req.form())
        .collect()
}

fn ids_from_listing_json(output: &CliOutput) -> Vec<u64> {
    let value = output.json();
    value
        .as_array()
        .expect("json array")
        .iter()
        .map(|item| item["id"].as_u64().expect("listing id"))
        .collect()
}

#[test]
fn search_past_max_auctions_picks_most_recently_closed() {
    let now = now_ts();
    let server = MockServer::start(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/api/auctions") => MockResponse::ok_json(auctions_body(vec![
            auction_json(
                10,
                "Old Auction 10",
                "closed",
                1,
                now - 4000,
                "Turlock",
                "Turlock",
                "CA",
                true,
            ),
            auction_json(
                20,
                "Old Auction 20",
                "closed",
                1,
                now - 3000,
                "Turlock",
                "Turlock",
                "CA",
                true,
            ),
            auction_json(
                30,
                "Recent Auction 30",
                "closed",
                1,
                now - 2000,
                "Turlock",
                "Turlock",
                "CA",
                true,
            ),
            auction_json(
                40,
                "Newest Auction 40",
                "closed",
                1,
                now - 1000,
                "Turlock",
                "Turlock",
                "CA",
                true,
            ),
        ])),
        ("POST", "/api/getitems") => {
            let form = req.form();
            let auction_id: u64 = form
                .get("auction_id")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            MockResponse::ok_json(items_body(vec![item_json(
                auction_id,
                auction_id,
                &format!("Dyson Vacuum {auction_id}"),
                25.0,
                1,
                "Home",
                future_ts(),
            )]))
        }
        _ => MockResponse::json(404, "{}"),
    });
    let tmp = TempDir::new("past_search");
    let url = server.base_url();
    let output = run_cli(&[
        "--base-url",
        &url,
        "--cache-dir",
        tmp.str(),
        "--no-cache",
        "-o",
        "json",
        "search",
        "dyson",
        "--past",
        "--max-auctions",
        "2",
    ]);
    assert!(
        output.status.success(),
        "stderr: {}\nstdout: {}",
        output.stderr,
        output.stdout
    );
    let ids = ids_from_listing_json(&output);
    assert_eq!(ids, vec![30, 40]);
    let auction_forms = request_forms(&server, "/api/auctions");
    assert_eq!(auction_forms.len(), 1);
    assert_eq!(
        auction_forms[0].get("past_sales").map(String::as_str),
        Some("true")
    );
    let mut fetched_auction_ids: Vec<u64> = request_forms(&server, "/api/getitems")
        .iter()
        .filter_map(|form| form.get("auction_id").and_then(|v| v.parse::<u64>().ok()))
        .collect();
    fetched_auction_ids.sort_unstable();
    assert_eq!(fetched_auction_ids, vec![30, 40]);
    assert!(!fetched_auction_ids.contains(&10));
    assert!(!fetched_auction_ids.contains(&20));
}

#[test]
fn search_routes_plain_queries_remotely_and_filters_locally() {
    let server = MockServer::start(|req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/api/auctions") => MockResponse::ok_json(auctions_body(vec![auction_json(
            100,
            "Open Auction 100",
            "open",
            3,
            future_ts(),
            "Turlock",
            "Turlock",
            "CA",
            false,
        )])),
        ("POST", "/api/getitems") => {
            let form = req.form();
            if form.contains_key("auction_id") {
                let now = now_ts();
                MockResponse::ok_json(items_body(vec![
                    item_json(
                        1,
                        100,
                        "Drill 20V (Retail $100)",
                        40.0,
                        2,
                        "Tools",
                        now + 500,
                    ),
                    item_json(
                        2,
                        100,
                        "Drill 20V Pro (Retail $120)",
                        60.0,
                        0,
                        "Tools",
                        now + 100,
                    ),
                    item_json(3, 100, "Hammer", 30.0, 0, "Tools", now + 300),
                ]))
            } else {
                MockResponse::ok_json(items_body(vec![item_json(
                    99,
                    100,
                    "Remote Only Drill",
                    20.0,
                    0,
                    "Tools",
                    future_ts(),
                )]))
            }
        }
        _ => MockResponse::json(404, "{}"),
    });
    let tmp = TempDir::new("search_routes");
    let url = server.base_url();

    let plain = run_cli(&[
        "--base-url",
        &url,
        "--cache-dir",
        tmp.str(),
        "--no-cache",
        "-o",
        "json",
        "search",
        "drill",
    ]);
    assert!(plain.status.success(), "stderr: {}", plain.stderr);
    assert_eq!(ids_from_listing_json(&plain), vec![99]);
    let requests = server.requests();
    assert!(
        requests.iter().all(|req| req.path != "/api/auctions"),
        "plain search must not scan auctions: {requests:?}"
    );
    let remote_forms: Vec<HashMap<String, String>> = requests
        .iter()
        .filter(|req| req.path == "/api/getitems")
        .map(RecordedRequest::form)
        .collect();
    assert_eq!(remote_forms.len(), 1);
    assert_eq!(
        remote_forms[0].get("filters[keyword]").map(String::as_str),
        Some("drill")
    );
    assert!(!remote_forms[0].contains_key("auction_id"));

    let cases: Vec<(&str, Vec<&str>, Vec<u64>)> = vec![
        (
            "max-bid",
            vec!["search", "drill", "--max-bid", "50"],
            vec![1],
        ),
        (
            "category",
            vec!["search", "drill", "--category", "Tools"],
            vec![2, 1],
        ),
        (
            "sort-spread",
            vec!["search", "drill", "--sort", "spread"],
            vec![1, 2],
        ),
        ("no-bids", vec!["search", "drill", "--no-bids"], vec![2]),
    ];

    for (label, sub_args, expected) in cases {
        let before = server.request_count();
        let mut args = vec![
            "--base-url",
            &url,
            "--cache-dir",
            tmp.str(),
            "--no-cache",
            "-o",
            "json",
        ];
        args.extend(sub_args);
        let output = run_cli(&args);
        assert!(
            output.status.success(),
            "{label} stderr: {}\nstdout: {}",
            output.stderr,
            output.stdout
        );
        assert_eq!(ids_from_listing_json(&output), expected, "case {label}");
        let new_requests = &server.requests()[before..];
        assert!(
            new_requests.iter().any(|req| req.path == "/api/auctions"),
            "{label} must trigger local auction scan: {new_requests:?}"
        );
        let local_forms: Vec<HashMap<String, String>> = new_requests
            .iter()
            .filter(|req| req.path == "/api/getitems")
            .map(RecordedRequest::form)
            .collect();
        assert!(
            local_forms
                .iter()
                .any(|form| form.get("auction_id").map(String::as_str) == Some("100")),
            "{label} must fetch auction 100 items locally: {local_forms:?}"
        );
    }
}

#[test]
fn item_tax_rate_modes_and_table_detail_fields() {
    let body = detail_json().to_string();
    let server = MockServer::start(move |req| {
        if req.method == "POST" && req.path == "/api/ItemData" {
            let form = req.form();
            assert_eq!(form.get("item_id").map(String::as_str), Some("9"));
            assert_eq!(form.get("auction_id").map(String::as_str), Some("100"));
            MockResponse::ok_json(body.clone())
        } else {
            MockResponse::json(404, "{}")
        }
    });
    let tmp = TempDir::new("item_tax");
    let url = server.base_url();
    let expected_api = bidrl_core::compute_all_in(100.0, 10.0, 7.75, 5.0);
    let expected_zero = bidrl_core::compute_all_in(100.0, 10.0, 0.0, 5.0);
    let expected_custom = bidrl_core::compute_all_in(100.0, 10.0, 9.5, 5.0);

    let api_tax = run_cli(&[
        "--base-url",
        &url,
        "--cache-dir",
        tmp.str(),
        "--no-cache",
        "-o",
        "json",
        "item",
        "9",
        "-a",
        "100",
    ]);
    assert!(api_tax.status.success(), "stderr: {}", api_tax.stderr);
    let api_value = api_tax.json();
    assert_eq!(api_value["tax_rate_pct"].as_f64(), Some(7.75));
    assert!(
        (api_value["all_in_cost"].as_f64().unwrap() - expected_api).abs() < 1e-6,
        "api all_in_cost: {}",
        api_value["all_in_cost"]
    );

    let zero_tax = run_cli(&[
        "--base-url",
        &url,
        "--cache-dir",
        tmp.str(),
        "--no-cache",
        "-o",
        "json",
        "item",
        "9",
        "-a",
        "100",
        "--tax-rate",
        "0",
    ]);
    assert!(zero_tax.status.success(), "stderr: {}", zero_tax.stderr);
    let zero_value = zero_tax.json();
    assert_eq!(zero_value["tax_rate_pct"].as_f64(), Some(0.0));
    let zero_cost = zero_value["all_in_cost"].as_f64().unwrap();
    assert!(
        (zero_cost - expected_zero).abs() < 1e-6,
        "zero all_in_cost: {zero_cost}"
    );
    assert!(zero_cost < api_value["all_in_cost"].as_f64().unwrap());

    let custom_tax = run_cli(&[
        "--base-url",
        &url,
        "--cache-dir",
        tmp.str(),
        "--no-cache",
        "-o",
        "json",
        "item",
        "9",
        "-a",
        "100",
        "--tax-rate",
        "9.5",
    ]);
    assert!(custom_tax.status.success(), "stderr: {}", custom_tax.stderr);
    let custom_value = custom_tax.json();
    assert_eq!(custom_value["tax_rate_pct"].as_f64(), Some(9.5));
    assert!(
        (custom_value["all_in_cost"].as_f64().unwrap() - expected_custom).abs() < 1e-6,
        "custom all_in_cost: {}",
        custom_value["all_in_cost"]
    );

    let table = run_cli(&[
        "--base-url",
        &url,
        "--cache-dir",
        tmp.str(),
        "--no-cache",
        "-o",
        "table",
        "item",
        "9",
        "-a",
        "100",
        "--tax-rate",
        "9.5",
    ]);
    assert!(table.status.success(), "stderr: {}", table.stderr);
    let text = &table.stdout;
    let expected_cost = format!("${expected_custom:.2}");
    for needle in [
        "Tax: 9.500%",
        expected_cost.as_str(),
        "Buy Now",
        "$150.00",
        "Reserve",
        "Not Met",
        "Quantity",
        "Status",
        "Open",
        "Ships From",
        "95380",
        "Disclaimers",
        "All sales final",
    ] {
        assert!(
            text.contains(needle),
            "table output missing {needle:?}:\n{text}"
        );
    }
}

#[test]
fn jsonl_output_is_single_line_for_item_and_cache_status() {
    let body = detail_json().to_string();
    let server = MockServer::start(move |req| {
        if req.method == "POST" && req.path == "/api/ItemData" {
            MockResponse::ok_json(body.clone())
        } else {
            MockResponse::json(404, "{}")
        }
    });
    let tmp = TempDir::new("jsonl_output");
    let url = server.base_url();

    let item = run_cli(&[
        "--base-url",
        &url,
        "--cache-dir",
        tmp.str(),
        "--no-cache",
        "-o",
        "jsonl",
        "item",
        "9",
        "-a",
        "100",
    ]);
    assert!(item.status.success(), "stderr: {}", item.stderr);
    assert_eq!(item.stdout.lines().count(), 1, "stdout: {}", item.stdout);
    let line = item.stdout.lines().next().expect("item jsonl line");
    let item_value: Value = serde_json::from_str(line).expect("item jsonl json");
    assert_eq!(item_value["id"].as_u64(), Some(9));

    return_cli_test_cache_status(&tmp);
}

fn return_cli_test_cache_status(tmp: &TempDir) {
    let status = run_cli(&["--cache-dir", tmp.str(), "-o", "jsonl", "cache", "status"]);
    assert!(status.status.success(), "stderr: {}", status.stderr);
    assert_eq!(
        status.stdout.lines().count(),
        1,
        "stdout: {}",
        status.stdout
    );
    let line = status.stdout.lines().next().expect("cache jsonl line");
    let value: Value = serde_json::from_str(line).expect("cache jsonl json");
    assert_eq!(value["file_count"].as_u64(), Some(0));
}

fn watch_server() -> MockServer {
    let item_calls = Arc::new(AtomicUsize::new(0));
    let handler_calls = Arc::clone(&item_calls);
    MockServer::start(move |req| {
        if req.method == "POST" && req.path == "/api/getitems" {
            let call = handler_calls.fetch_add(1, Ordering::SeqCst);
            let mut item = item_json(
                77,
                100,
                "Drill, \"Pro\" Edition",
                if call == 0 { 0.0 } else { 10.0 },
                if call == 0 { 0 } else { 1 },
                "Tools",
                future_ts(),
            );
            item["lot_number"] = json!("LOT-7");
            if call == 0 {
                item["minimum_bid"] = json!(5.0);
                item["starting_bid"] = json!(5.0);
            } else {
                item["minimum_bid"] = json!(12.0);
                item["starting_bid"] = json!(5.0);
            }
            MockResponse::ok_json(items_body(vec![item]))
        } else {
            MockResponse::json(404, "{}")
        }
    })
}

fn watch_args<'a>(url: &'a str, format: &'a str) -> Vec<&'a str> {
    vec![
        "--base-url",
        url,
        "--no-cache",
        "-o",
        format,
        "watch",
        "-a",
        "100",
        "--interval",
        "50ms",
        "--iterations",
        "2",
    ]
}

#[test]
fn watch_json_jsonl_and_csv_formats_are_valid_and_track_effective_bid() {
    let json_server = watch_server();
    let url = json_server.base_url();
    let json_output = run_cli(&watch_args(&url, "json"));
    assert!(
        json_output.status.success(),
        "stderr: {}",
        json_output.stderr
    );
    let events: Vec<Value> =
        serde_json::from_str(&json_output.stdout).expect("valid watch json array");
    assert_eq!(events.len(), 1, "json stdout: {}", json_output.stdout);
    assert_eq!(events[0]["kind"].as_str(), Some("bid_change"));
    assert_eq!(events[0]["old_bid"].as_f64(), Some(5.0));
    assert_eq!(events[0]["new_bid"].as_f64(), Some(10.0));
    assert_eq!(events[0]["item_id"].as_u64(), Some(77));
    assert_eq!(events[0]["title"].as_str(), Some("Drill, \"Pro\" Edition"));

    let jsonl_server = watch_server();
    let jsonl_url = jsonl_server.base_url();
    let jsonl_output = run_cli(&watch_args(&jsonl_url, "jsonl"));
    assert!(
        jsonl_output.status.success(),
        "stderr: {}",
        jsonl_output.stderr
    );
    assert_eq!(
        jsonl_output.stdout.lines().count(),
        1,
        "jsonl stdout: {}",
        jsonl_output.stdout
    );
    let jsonl_event: Value = serde_json::from_str(
        jsonl_output
            .stdout
            .lines()
            .next()
            .expect("jsonl event line"),
    )
    .expect("valid watch jsonl");
    assert_eq!(jsonl_event["old_bid"].as_f64(), Some(5.0));
    assert_eq!(jsonl_event["new_bid"].as_f64(), Some(10.0));

    let csv_server = watch_server();
    let csv_url = csv_server.base_url();
    let csv_output = run_cli(&watch_args(&csv_url, "csv"));
    assert!(csv_output.status.success(), "stderr: {}", csv_output.stderr);
    let mut reader = csv::Reader::from_reader(csv_output.stdout.as_bytes());
    let headers: Vec<String> = reader
        .headers()
        .expect("csv headers")
        .iter()
        .map(str::to_string)
        .collect();
    assert_eq!(
        headers,
        vec![
            "timestamp",
            "kind",
            "auction_id",
            "item_id",
            "lot_number",
            "old_bid",
            "new_bid",
            "all_in_cost",
            "retail_price",
            "bid_count",
            "ends_in",
            "title",
            "url",
        ]
    );
    let records: Vec<csv::StringRecord> = reader
        .records()
        .collect::<Result<Vec<_>, _>>()
        .expect("csv records");
    assert_eq!(records.len(), 1, "csv stdout: {}", csv_output.stdout);
    let record = &records[0];
    let col = |name: &str| -> usize {
        headers
            .iter()
            .position(|header| header == name)
            .expect("column present")
    };
    assert_eq!(record.get(col("kind")), Some("bid_change"));
    assert_eq!(record.get(col("old_bid")), Some("5.00"));
    assert_eq!(record.get(col("new_bid")), Some("10.00"));
    assert_eq!(record.get(col("title")), Some("Drill, \"Pro\" Edition"));
}

#[test]
fn watch_recovers_from_transient_auctions_error() {
    let auction_calls = Arc::new(AtomicUsize::new(0));
    let item_calls = Arc::new(AtomicUsize::new(0));
    let handler_auction_calls = Arc::clone(&auction_calls);
    let handler_item_calls = Arc::clone(&item_calls);
    let server = MockServer::start(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/api/auctions") => {
            let call = handler_auction_calls.fetch_add(1, Ordering::SeqCst) + 1;
            if call == 1 || call >= 6 {
                MockResponse::ok_json(auctions_body(vec![auction_json(
                    100,
                    "Watched Auction",
                    "open",
                    1,
                    future_ts(),
                    "Turlock",
                    "Turlock",
                    "CA",
                    false,
                )]))
            } else {
                MockResponse::json(500, r#"{"error":"transient"}"#)
            }
        }
        ("POST", "/api/getitems") => {
            let call = handler_item_calls.fetch_add(1, Ordering::SeqCst);
            let mut item = item_json(
                88,
                100,
                "Watched Drill",
                if call == 0 { 5.0 } else { 10.0 },
                if call == 0 { 0 } else { 1 },
                "Tools",
                future_ts(),
            );
            if call == 0 {
                item["minimum_bid"] = json!(5.0);
                item["starting_bid"] = json!(5.0);
            } else {
                item["minimum_bid"] = json!(12.0);
                item["starting_bid"] = json!(5.0);
            }
            MockResponse::ok_json(items_body(vec![item]))
        }
        _ => MockResponse::json(404, "{}"),
    });
    let url = server.base_url();
    let output = run_cli(&[
        "--base-url",
        &url,
        "--no-cache",
        "-o",
        "jsonl",
        "watch",
        "--interval",
        "50ms",
        "--iterations",
        "3",
    ]);
    assert!(
        output.status.success(),
        "stderr: {}\nstdout: {}",
        output.stderr,
        output.stdout
    );
    assert!(
        output.stderr.contains("Warning") && output.stderr.contains("watch poll failed"),
        "stderr: {}",
        output.stderr
    );
    let lines: Vec<&str> = output.stdout.lines().collect();
    assert_eq!(lines.len(), 1, "stdout: {}", output.stdout);
    let event: Value = serde_json::from_str(lines[0]).expect("valid event json");
    assert_eq!(event["kind"].as_str(), Some("bid_change"));
    assert_eq!(event["old_bid"].as_f64(), Some(5.0));
    assert_eq!(event["new_bid"].as_f64(), Some(10.0));
    assert_eq!(event["item_id"].as_u64(), Some(88));
    assert_eq!(item_calls.load(Ordering::SeqCst), 2);
    assert_eq!(auction_calls.load(Ordering::SeqCst), 6);
}

#[test]
fn listings_parse_deals_backfill_cache_and_clear() {
    let server = MockServer::start(|req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/api/auctions") => MockResponse::ok_json(auctions_body(vec![auction_json(
            100,
            "Tools Auction 100",
            "open",
            1,
            future_ts(),
            "Turlock",
            "Turlock",
            "CA",
            false,
        )])),
        ("POST", "/api/getitems") => {
            let form = req.form();
            if form.get("auction_id").map(String::as_str) == Some("100") {
                let mut item = item_json(
                    50,
                    100,
                    "DeWalt Drill (Retail $200)",
                    20.0,
                    1,
                    "Tools",
                    future_ts(),
                );
                item["minimum_bid"] = json!(20.0);
                item["starting_bid"] = json!(20.0);
                MockResponse::ok_json(items_body(vec![item]))
            } else {
                MockResponse::ok_json(items_body(Vec::new()))
            }
        }
        _ => MockResponse::json(404, "{}"),
    });
    let tmp = TempDir::new("cache_backfill");
    let url = server.base_url();

    let listings = run_cli(&[
        "--base-url",
        &url,
        "--cache-dir",
        tmp.str(),
        "--cache-ttl",
        "60s",
        "-o",
        "json",
        "listings",
        "-a",
        "100",
    ]);
    assert!(listings.status.success(), "stderr: {}", listings.stderr);
    let listings_value = listings.json();
    let listing_array = listings_value.as_array().expect("listings array");
    assert_eq!(listing_array.len(), 1);
    assert_eq!(listing_array[0]["id"].as_u64(), Some(50));
    assert_eq!(listing_array[0]["affiliate_name"].as_str(), Some(""));
    assert_eq!(request_forms(&server, "/api/auctions").len(), 0);
    assert_eq!(request_forms(&server, "/api/getitems").len(), 1);

    let deals = run_cli(&[
        "--base-url",
        &url,
        "--cache-dir",
        tmp.str(),
        "--cache-ttl",
        "60s",
        "-o",
        "json",
        "deals",
        "--affiliate",
        "Turlock",
    ]);
    assert!(deals.status.success(), "stderr: {}", deals.stderr);
    let deals_value = deals.json();
    let deal_array = deals_value.as_array().expect("deals array");
    assert_eq!(deal_array.len(), 1, "deals: {deals_value}");
    assert_eq!(deal_array[0]["id"].as_u64(), Some(50));
    assert_eq!(deal_array[0]["affiliate_name"].as_str(), Some("Turlock"));
    assert_eq!(deal_array[0]["retail_price"].as_f64(), Some(200.0));
    assert_eq!(request_forms(&server, "/api/auctions").len(), 1);
    assert_eq!(request_forms(&server, "/api/getitems").len(), 1);

    let clear = run_cli(&["--cache-dir", tmp.str(), "cache", "clear"]);
    assert!(clear.status.success(), "stderr: {}", clear.stderr);
    let status = run_cli(&["--cache-dir", tmp.str(), "-o", "json", "cache", "status"]);
    assert!(status.status.success(), "stderr: {}", status.stderr);
    let stats = status.json();
    assert_eq!(stats["file_count"].as_u64(), Some(0));
}

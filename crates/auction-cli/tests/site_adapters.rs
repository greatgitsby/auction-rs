mod common;

use common::*;
use serde_json::{Value, json};
use std::collections::HashMap;

const SALE_TERMS: &str = "<p><strong>Item Condition Details: <span>On Premise Guarantee</span></strong> \u{2013} All items are guaranteed for their \u{2018}Functionality Only\u{2019}. This Guarantee does NOT include any hardware missing from the Item.</p><p><strong>Notes</strong>: Bring your own help and tools.</p><p><strong>Buyer\u{2019}s Premium: </strong>There is a 15.000 % Buyer\u{2019}s Premium on this item.</p><p><strong>Sales Tax: </strong>There is <span id=\"tax\">8.100</span> % Sales Tax on this item.</p>";

fn run_json(site: &str, server: &MockServer, cache: &TempDir, args: &[&str]) -> Value {
    let output = run_against(site, server, cache, args);
    assert!(output.status.success(), "stderr: {}", output.stderr);
    output.json()
}

fn run_against(site: &str, server: &MockServer, cache: &TempDir, args: &[&str]) -> CliOutput {
    let url = server.base_url();
    let mut full = vec![
        "--base-url",
        url.as_str(),
        "--cache-dir",
        cache.str(),
        "-o",
        "json",
    ];
    full.extend_from_slice(args);
    run_site_cli(Some(site), &full)
}

fn ids(value: &Value) -> Vec<u64> {
    value
        .as_array()
        .expect("json array")
        .iter()
        .map(|item| item["id"].as_u64().expect("id"))
        .collect()
}

fn bidgallery_item(id: u64, title: &str, description: &str, extra_info: &str) -> Value {
    json!({
        "id": id.to_string(),
        "auction_id": "83781",
        "lot_number": id.to_string(),
        "buyer_premium": "15.000",
        "title": title,
        "description": description,
        "extra_info": extra_info,
        "quantity": "1",
        "buy_now": "0.00",
        "category_id": null,
        "category_name": null,
        "convenience_fee": "0",
        "start_time": "1797469200",
        "end_time": (now_ts() + 3600 - 7200).to_string(),
        "timezone": -7200,
        "current_bid": "200.00",
        "minimum_bid": "205.00",
        "starting_bid": "5.00",
        "bid_count": "3",
        "mapping_city": "Peoria",
        "state": "AZ",
        "mapping_zip": "85345",
        "item_url": "",
        "images": []
    })
}

fn bidgallery_page(items: &[Value], form: &HashMap<String, String>) -> MockResponse {
    let per_page = form["filters[perpage]"].parse::<usize>();
    let Ok(per_page) = per_page else {
        return MockResponse::json(500, "");
    };
    let page = form["filters[page]"].parse::<usize>().expect("page");
    let slice: Vec<&Value> = items
        .iter()
        .skip((page - 1) * per_page)
        .take(per_page)
        .collect();
    MockResponse::ok_json(
        json!({
            "total": items.len().to_string(),
            "page": page.to_string(),
            "total_pages": items.len().div_ceil(per_page),
            "items": slice
        })
        .to_string(),
    )
}

fn seller_auction(id: u64, seller: &str) -> Value {
    let ends = now_ts() + 3600;
    json!({
        "id": id.to_string(),
        "title": format!("{seller} Auction"),
        "status": "open",
        "item_count": "1",
        "ends": ends,
        "last_item_closes": ends,
        "city": "Glendale",
        "state_abbreviation": "AZ",
        "aff_company_name": seller,
        "completed": "0"
    })
}

#[test]
fn auction_nation_lots_use_stated_tax_and_drop_sale_terms() {
    let items = vec![
        bidgallery_item(1, "Garage Light (Retail $300)", SALE_TERMS, ""),
        bidgallery_item(
            2,
            "Recliner",
            &format!("<p>Grey fabric recliner.</p>{SALE_TERMS}"),
            "<div>Item Condition : AS-IS</div>",
        ),
    ];
    let server = MockServer::start(move |req| match req.path.as_str() {
        "/api/getitems" => bidgallery_page(&items, &req.form()),
        _ => MockResponse::json(404, "{}"),
    });
    let cache = TempDir::new("an_lots");

    let lots = run_json(
        "auction-nation",
        &server,
        &cache,
        &["listings", "-a", "83781", "-x", "hardware", "--sort", "lot"],
    );
    assert_eq!(ids(&lots), vec![1, 2]);
    assert_eq!(lots[0]["description"], "On Premise Guarantee");
    assert_eq!(lots[1]["description"], "AS-IS. Grey fabric recliner.");
    assert_eq!(lots[0]["tax_rate_pct"], 8.1);
    assert_eq!(lots[0]["all_in_cost"], 248.63);
    assert_eq!(lots[0]["est_gross_spread"], 51.37);
    assert_eq!(
        lots[0]["url"],
        "https://online.auctionnation.com/auction/83781/item/1/"
    );
    let closes_in = lots[0]["end_time"].as_i64().unwrap() - now_ts();
    assert!((3540..=3600).contains(&closes_in), "closes in {closes_in}s");

    let untaxed = run_json(
        "auction-nation",
        &server,
        &cache,
        &["--tax-rate", "0", "listings", "-a", "83781", "-n", "1"],
    );
    assert_eq!(untaxed[0]["all_in_cost"], 230.0);
    assert_eq!(server.request_count(), 1);
}

#[test]
fn endpoints_that_hang_fail_fast_without_a_request() {
    let server = MockServer::start(|_| MockResponse::json(500, ""));
    let cache = TempDir::new("fail_fast");
    for (site, args) in [
        ("auction-nation", vec!["auctions", "--past"]),
        ("auction-nation", vec!["categories"]),
        ("local-auctions", vec!["auctions", "--past"]),
        ("mac-bid", vec!["auctions", "--past"]),
        ("valley-bids", vec!["auctions", "--past"]),
    ] {
        let output = run_against(site, &server, &cache, &args);
        assert!(!output.status.success(), "{site} {args:?} should fail");
        assert!(output.stderr.contains("Error: "), "{}", output.stderr);
    }
    assert_eq!(server.request_count(), 0);
}

#[test]
fn local_auctions_scans_only_the_requested_seller() {
    let server = MockServer::start(|req| match req.path.as_str() {
        "/api/auctions" => MockResponse::ok_json(
            json!({
                "data": [
                    seller_auction(10, "Fara Liquidators "),
                    seller_auction(20, "Casa de Bargains")
                ],
                "total_pages": 1
            })
            .to_string(),
        ),
        "/api/getitems" => bidgallery_page(
            &[
                bidgallery_item(101, "Fridge", SALE_TERMS, "<b>AS-IS</b>"),
                bidgallery_item(102, "Faucet", SALE_TERMS, "<b>2 Day Guarantee</b>"),
            ],
            &req.form(),
        ),
        _ => MockResponse::json(404, "{}"),
    });
    let cache = TempDir::new("la_seller");

    let lots = run_json(
        "local-auctions",
        &server,
        &cache,
        &["listings", "-l", "fara", "-x", "as-is"],
    );
    assert_eq!(ids(&lots), vec![102]);
    assert_eq!(lots[0]["affiliate_name"], "Fara Liquidators");
    let scanned: Vec<String> = server
        .requests()
        .iter()
        .filter(|req| req.path == "/api/getitems")
        .map(|req| req.form()["auction_id"].clone())
        .collect();
    assert_eq!(scanned, vec!["10"]);
}

fn mac_buildings() -> String {
    json!([
        {
            "id": 25, "name": "Phoenix", "code": "PH", "address": "1711 South 47th Avenue",
            "city_state": "Phoenix, AZ", "state_abbr": "AZ", "zip_code": "85043",
            "sales_tax": 0.091
        },
        {
            "id": 13, "name": "Pittsburgh Mills", "code": "PM", "address": "590 Mills Dr",
            "city_state": "Tarentum,PA", "state_abbr": "PA", "zip_code": "15084",
            "sales_tax": 0.07
        }
    ])
    .to_string()
}

fn mac_auction(id: u64, building_id: u64, closing_date: &str) -> Value {
    json!({
        "id": id,
        "auction_number": format!("N{id}"),
        "opening_date": "2026-07-01T00:00:00.000Z",
        "closing_date": closing_date,
        "is_open": 1,
        "total_lots": 251,
        "title": null,
        "lot_fee_override": 3,
        "buyers_premium_override": null,
        "location_name": "Phoenix - A",
        "building_id": building_id
    })
}

fn mac_lot_document(lot_id: u64, closes_at: i64) -> Value {
    json!({
        "document": {
            "lot_id": lot_id,
            "auction_id": "105647",
            "auction_location": "Phoenix",
            "auction_number": "PHA1",
            "lot_number": format!("{lot_id}X"),
            "product_name": "Storage Shed",
            "description": "Being sold \"As-Is\".",
            "category": "Outdoor",
            "condition": if lot_id == 2 { "LIKE NEW" } else { "OPEN BOX" },
            "is_partial": lot_id == 3,
            "current_bid": if lot_id == 1 { 310 } else { 0 },
            "total_bids": if lot_id == 1 { 64 } else { 0 },
            "retail_price": 1452.0,
            "expected_closing_utc": closes_at,
            "us_state": "AZ",
            "image_url": "",
            "images": []
        }
    })
}

fn query_params(path: &str) -> HashMap<String, String> {
    path.split_once('?')
        .map(|(_, query)| query)
        .unwrap_or("")
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(key, value)| (percent_decode(key), percent_decode(value)))
        .collect()
}

#[test]
fn mac_bid_reads_every_lot_page_with_fees_tax_and_condition() {
    let server = MockServer::start(|req| {
        let path = req.path.split('?').next().unwrap_or("");
        match path {
            "/buildings" => MockResponse::ok_json(mac_buildings()),
            "/auctionsummary" => MockResponse::ok_json(
                json!({
                    "data": [
                        mac_auction(105647, 25, "2026-01-01T00:00:00.000Z"),
                        mac_auction(9, 13, "2026-01-01T00:00:00.000Z")
                    ],
                    "pagination": { "pg": "1", "per_pg": "1000", "total": 2 }
                })
                .to_string(),
            ),
            "/auctions/105647" => MockResponse::ok_json(
                mac_auction(105647, 25, "2026-01-01T00:00:00.000Z").to_string(),
            ),
            "/collections/prod_macdiscount_alias/documents/search" => {
                let params = query_params(&req.path);
                assert_eq!(params["filter_by"], "auction_id:=105647 && is_open:=1");
                let lots = match params["page"].as_str() {
                    "1" => 1..=250,
                    _ => 250..=251,
                };
                let hits: Vec<Value> = lots
                    .map(|id| mac_lot_document(id, now_ts() + 1800 + id as i64))
                    .collect();
                MockResponse::ok_json(json!({ "found": 251, "hits": hits }).to_string())
            }
            _ => MockResponse::json(404, "\"not found\""),
        }
    });
    let cache = TempDir::new("mac_lots");

    let lots = run_json(
        "mac-bid",
        &server,
        &cache,
        &["listings", "--state", "AZ", "--ending-within", "2h"],
    );
    assert_eq!(ids(&lots), (1..=251).collect::<Vec<u64>>());
    assert_eq!(lots[0]["tax_rate_pct"], 9.1);
    assert_eq!(lots[0]["convenience_fee"], 3.0);
    assert_eq!(lots[0]["all_in_cost"], 391.94);
    assert_eq!(lots[0]["est_gross_spread"], 1060.06);
    assert_eq!(lots[0]["condition"], "open_box");
    assert_eq!(lots[1]["condition"], "like_new");
    assert_eq!(lots[1]["all_in_cost"], 4.25);
    assert_eq!(lots[2]["condition"], "parts_or_missing");
    assert!(
        server
            .requests()
            .iter()
            .all(|req| !req.path.starts_with("/auctions/9"))
    );
}

#[test]
fn mac_bid_dates_are_eastern_and_hidden_maximum_bids_stay_hidden() {
    let server = MockServer::start(|req| {
        let path = req.path.split('?').next().unwrap_or("");
        match path {
            "/buildings" => MockResponse::ok_json(mac_buildings()),
            "/auctionsummary" => MockResponse::ok_json(
                json!({
                    "data": [
                        mac_auction(1, 25, "2026-12-20T21:00:00.000Z"),
                        mac_auction(2, 25, "2026-07-20T21:00:00.000Z")
                    ],
                    "pagination": { "total": 2 }
                })
                .to_string(),
            ),
            "/lot/70078058" => MockResponse::ok_json(
                json!({
                    "id": 70078058,
                    "auction": mac_auction(105647, 25, "2026-12-20T21:00:00.000Z"),
                    "lot_number": "1962Y",
                    "product_name": "Storage Shed",
                    "condition_name": "OPEN BOX",
                    "is_open": 1,
                    "lot_status": "LIVE",
                    "qty": 1,
                    "total_bids": 2,
                    "winning_bid_amount": null,
                    "retail_price": 1452,
                    "expected_close_date": "2026-12-20T21:30:57.000Z",
                    "pickup_deadline": "2026-12-23T00:00:00.000Z",
                    "images": [{ "image_url": "https://example.test/a.jpg" }]
                })
                .to_string(),
            ),
            "/auctions/lot/70078058/bid-history" => MockResponse::ok_json(
                json!({
                    "bids": [
                        { "bid_amount": 400, "displayedBid": 310, "anonId": "Bidder 14", "bid_time": "t2" },
                        { "bid_amount": 305, "displayedBid": 305, "anonId": "Bidder 11", "bid_time": "t1" }
                    ]
                })
                .to_string(),
            ),
            _ => MockResponse::json(404, "\"not found\""),
        }
    });
    let cache = TempDir::new("mac_dates");

    let auctions = run_json("mac-bid", &server, &cache, &["auctions", "--sort", "id"]);
    assert_eq!(auctions[0]["id"], 2);
    assert_eq!(auctions[0]["ends_at"], 1_784_595_600);
    assert_eq!(auctions[1]["ends_at"], 1_797_818_400);

    let output = run_against(
        "mac-bid",
        &server,
        &cache,
        &[
            "item",
            "https://www.mac.bid/auction/105647/lot/70078058",
            "--history",
            "5",
        ],
    );
    let lot = output.json();
    assert_eq!(lot["end_time"], 1_797_820_257);
    assert_eq!(lot["end_time_display"], "Sun, Dec 20, 2026 7:30 PM MST");
    assert_eq!(lot["current_bid"], 310.0);
    assert_eq!(lot["all_in_cost"], 391.94);
    assert_eq!(lot["retail_price"], 1452.0);
    assert!(!output.stdout.contains("400"), "{}", output.stdout);
}

const GRINDER: &str = "01e4ba81-7feb-4422-b7dd-c6a4e3ad76c5";
const PUMP: &str = "0e4d798b-f1a9-4939-a4c0-961ed0bf7e9d";
const REMOVED: &str = "ffffffff-ffff-4fff-bfff-ffffffffffff";

fn valley_item_page(name: &str, condition: &str, bid: &str) -> String {
    format!(
        r#"<html><body><h1>{name}</h1><p>{condition}</p><p>Auction closes<!-- -->: <time dateTime="2999-12-21T03:26:04.628Z">Dec 20, 2999, 8:26 PM<!-- --> Arizona time</time></p><p>{bid}</p><script type="application/ld+json">{{"@context":"https://schema.org","@type":"Product","name":"{name}","description":"See photos.","category":"Kitchen","sku":"JGCNMA","image":"https://valleybids.com/api/auction/images/1"}}</script></body></html>"#
    )
}

fn valley_server() -> MockServer {
    MockServer::start(|req| {
        let body = match req.path.as_str() {
            "/sitemap.xml" => "<sitemapindex><sitemap><loc>https://valleybids.com/sitemaps/items-0.xml</loc></sitemap><sitemap><loc>https://valleybids.com/sitemaps/items-1.xml</loc></sitemap></sitemapindex>".to_string(),
            "/sitemaps/items-0.xml" => {
                "<urlset><url><loc>https://valleybids.com/auctions</loc></url></urlset>".to_string()
            }
            "/sitemaps/items-1.xml" => [GRINDER, PUMP, REMOVED]
                .map(|uuid| format!("<url><loc>https://valleybids.com/items/{uuid}</loc></url>"))
                .concat(),
            path if path == format!("/items/{GRINDER}") => valley_item_page(
                "Coffee Grinder",
                "Open box",
                "Starting bid<!-- --> <strong>$10</strong> · <!-- -->0<!-- --> bids",
            ),
            path if path == format!("/items/{PUMP}") => valley_item_page(
                "Sump Pump",
                "Like new",
                "Current bid<!-- --> <strong>$1,250.50</strong> · <!-- -->1<!-- --> bid",
            ),
            _ => return MockResponse::json(404, ""),
        };
        MockResponse {
            status: 200,
            headers: vec![("Content-Type".to_string(), "text/html".to_string())],
            body,
        }
    })
}

#[test]
fn valley_bids_reads_listed_item_pages_and_skips_removed_ones() {
    let server = valley_server();
    let cache = TempDir::new("valley");

    let lots = run_json(
        "valley-bids",
        &server,
        &cache,
        &["listings", "--all", "--sort", "bid"],
    );
    assert_eq!(lots.as_array().unwrap().len(), 2);
    assert_eq!(lots[0]["title"], "Coffee Grinder");
    assert_eq!(lots[0]["condition"], "open_box");
    assert_eq!(lots[0]["current_bid"], 0.0);
    assert_eq!(lots[0]["minimum_bid"], 10.0);
    assert_eq!(lots[0]["all_in_cost"], 12.55);
    assert_eq!(lots[1]["condition"], "like_new");
    assert_eq!(lots[1]["current_bid"], 1250.5);
    assert_eq!(lots[1]["bid_count"], 1);

    let found = run_json("valley-bids", &server, &cache, &["search", "pump"]);
    assert_eq!(found.as_array().unwrap().len(), 1);

    let id = lots[0]["id"].to_string();
    let by_id = run_json("valley-bids", &server, &cache, &["item", &id]);
    let url = format!("https://valleybids.com/items/{GRINDER}");
    let by_url = run_json("valley-bids", &server, &cache, &["item", &url]);
    assert_eq!(by_id, by_url);
    assert_eq!(by_url["url"], url);
    assert!(
        server
            .requests()
            .iter()
            .all(|req| !req.path.starts_with("/api/"))
    );
}

#[test]
fn unrecognized_valley_bids_pages_are_reported_not_hidden() {
    let server = MockServer::start(|req| match req.path.as_str() {
        "/sitemap.xml" => {
            MockResponse::ok_json("<loc>https://valleybids.com/sitemaps/items-1.xml</loc>")
        }
        "/sitemaps/items-1.xml" => {
            MockResponse::ok_json(format!("<loc>https://valleybids.com/items/{PUMP}</loc>"))
        }
        _ => MockResponse::ok_json("<html>redesigned</html>"),
    });
    let cache = TempDir::new("valley_layout");
    let output = run_against("valley-bids", &server, &cache, &["listings", "--all"]);
    assert!(
        output.stderr.contains("item page layout not recognized"),
        "{}",
        output.stderr
    );
}

#[test]
fn site_must_be_chosen_and_must_match_the_url() {
    let sites = run_site_cli(None, &["-o", "json", "sites"]).json();
    let site_ids: Vec<&str> = sites
        .as_array()
        .unwrap()
        .iter()
        .map(|site| site["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        site_ids,
        [
            "auction-nation",
            "mac-bid",
            "local-auctions",
            "valley-bids",
            "bidrl"
        ]
    );

    let missing = run_site_cli(None, &["auctions"]);
    assert!(!missing.status.success());
    assert!(
        missing.stderr.contains("--site or AUCTION_SITE"),
        "{}",
        missing.stderr
    );

    let server = MockServer::start(|_| MockResponse::json(500, ""));
    let cache = TempDir::new("wrong_site");
    for args in [
        ["item", "https://www.mac.bid/auction/1/lot/2"],
        ["listings", "-ahttps://www.mac.bid/auction/1"],
    ] {
        let wrong = run_against("bidrl", &server, &cache, &args);
        assert!(!wrong.status.success());
        assert!(wrong.stderr.contains("--site mac-bid"), "{}", wrong.stderr);
    }
    assert_eq!(server.request_count(), 0);
}

#[test]
fn sites_sharing_an_auction_id_do_not_share_cache_entries() {
    let cache = TempDir::new("namespaces");
    let serve = |title: &'static str| {
        MockServer::start(move |req| match req.path.as_str() {
            "/api/getitems" => {
                let items = [bidgallery_item(1, title, "", "")];
                let mut form = req.form();
                if form["filters[perpage]"] == "all" {
                    form.insert("filters[perpage]".to_string(), "500".to_string());
                }
                bidgallery_page(&items, &form)
            }
            _ => MockResponse::json(404, "{}"),
        })
    };
    let bidrl = serve("From BidRL");
    let local = serve("From LocalAuctions");
    let args = ["--cache-ttl", "1h", "listings", "-a", "83781"];
    for _ in 0..2 {
        let from_bidrl = run_json("bidrl", &bidrl, &cache, &args);
        let from_local = run_json("local-auctions", &local, &cache, &args);
        assert_eq!(from_bidrl[0]["title"], "From BidRL");
        assert_eq!(from_local[0]["title"], "From LocalAuctions");
    }
    assert_eq!(bidrl.request_count(), 1);
    assert_eq!(local.request_count(), 1);
}

# AGENTS.md

## Verify

- Fast loop: `cargo check -p auction-core` or `cargo test -p auction-core -- <test>`
- Pre-finish gate: `cargo fmt --all -- --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`. If it can't run, report the command and error.
- Avoid `cargo build --release` except when installing or benchmarking (thin LTO + `codegen-units = 1` makes it slow).

## Boundaries

- **Read-only.** Never add or call sign-in, bidding, or watchlist endpoints.
- **Keep live checks small.** Develop against mock servers, then confirm with a few narrow requests. Stop on 403, 429, or a challenge page; never work around robots.txt, rate limits, CAPTCHAs, or logins.

## Hard Rules

- **Zero comments in `.rs` files.** Express intent via naming and types; omit `//`, `///`, `//!`, and `/* */`. In `crates/auction-cli/src/cli.rs`, write CLI docs with `#[command(about = ...)]` and `#[arg(help = ...)]` attributes, never `///`. Record non-obvious reasons in this file instead.
- **Keep `crates/auction-core` UI-free.** Never print to stdout/stderr, read CLI env vars, or exit from `auction-core`; return `AuctionError` and let `crates/auction-cli` handle I/O and formatting.
- **Keep `reqwest` on `default-tls` (`native-tls`), never `rustls`.** `www.bidrl.com` negotiates TLS 1.2 `ECDHE-RSA-AES256-SHA384` (CBC), which `rustls` rejects with `HandshakeFailure`.
- **Bump `CACHE_SCHEMA_VERSION` in `crates/auction-core/src/cache.rs`** whenever changing fields, field order, or serde layout of `Auction`, `Listing`, `Category`, `Affiliate`, or `CacheEnvelope`, or the variants of `Condition` or `AuctionStatus` (`postcard` stores fields by position and variants by index, so old entries can decode as wrong values).
- **Add shared dependencies in root `Cargo.toml` `[workspace.dependencies]`** and inherit via `.workspace = true`.

## Tests

- Prefer integration tests in `crates/*/tests` over unit tests, ideally running the `auction` binary against `MockServer` (`crates/auction-cli/tests/common/mod.rs`). For a bug fix, add a test that fails without it.
- **Tests must never reach a live site or the user's cache.** `run_cli` and `run_site_cli` set neither `--base-url` nor `--cache-dir`; pass both, or use `run_against` in `site_adapters.rs`.
- An adapter with a second host must send it to `--base-url` when overridden (see `MacBidClient::new`).
- Add any new `AUCTION_*` variable to the `env_remove` list in `run_site_cli`.

## Where to Extend

- **New site:** Add a variant to `Site` and `Site::ALL` (`crates/auction-core/src/site.rs`) and `SiteArg` (`crates/auction-cli/src/cli.rs`), implement `AuctionSource` in `src/sites/<name>.rs` on top of `HttpClient`, and register it in `SiteAdapter` and `dispatch!` (`src/sites/mod.rs`). Cover it in `crates/auction-cli/tests/site_adapters.rs`. Mistakes here give wrong or empty results without an error:
  - Open auctions need `AuctionStatus::Open` and a nonzero `item_count`, or scans skip them.
  - `state` must be the uppercase 2-letter code on both `Auction` and `Listing`.
  - Set `retail_price`, `condition`, and `tax_rate_pct` when the site states them; otherwise leave `None` / `Unknown` / `0.0`. Enrichers only infer missing retail and condition.
  - `supports_remote_search` defaults to `true`; return `false` if the site has no server search. Return `AuctionError::Unsupported` for other missing endpoints.
  - `Site::parse_item_ref` falls back to `/item/<id>` URLs; add an arm for other shapes.
- **New site on the BidRL platform:** Route the `Site` variant to `BidgalleryClient`, then check each per-site branch: `items_page_strategy` in `ClientConfig::for_site` (defaults to `perpage=all`) and the `Site::` checks in `bidgallery.rs` (past auctions, categories, sale-term stripping).
- **New `Enricher` stage:** Register in `EnrichmentPipeline::with_reseller_defaults` (`crates/auction-core/src/enrich.rs`). Return `is_dynamic() -> true` only if output depends on runtime flags (e.g. `--tax-rate`); static stages run once on fetch and persist in cache. Also update `EnrichmentPipeline::enrich_detail` manually: it does not iterate `self.stages`, and it duplicates the bid fallback and cost logic.
- **New listing filter:** Besides `ListingFilter`, `matches()`, and `ListingFilterArgs`, add it to `needs_local` in `run_search` (`crates/auction-cli/src/main.rs`) if remote search cannot satisfy it; otherwise the filter only sees the first remote page.
- **New `OutputFormat`:** The compiler flags missing `match` arms in `output.rs` and `WatchWriter::write_events` (`main.rs`), but not `WatchWriter::finish` or the `== OutputFormat::Table` checks.

## Site Quirks

- **BidRL-platform timestamps are non-standard (BidRL, Auction Nation, LocalAuctions):**
  - `/api/auctions` emits UTC wall-clock strings with a bogus offset suffix (e.g. `2026-12-20T20:00:00+0400`). `de_opt_timestamp` intentionally parses only the first 19 chars as UTC; do not switch to RFC 3339 offset parsing. It lives in the shared `de.rs` but is only correct for this platform.
  - `/api/getitems` and `/api/ItemData` emit unix timestamps shifted by `timezone`/`time_offset` (e.g. `-7200`). `adjust_item_ts` subtracts the offset (`raw - tz_offset`) to recover true UTC.
- **BidRL-platform API (`crates/auction-core/src/sites/bidgallery.rs`):**
  - `POST /api/auctions` requires literal `"true"`/`"false"` for `past_sales` (numeric `"1"`/`"0"` breaks). Closed past auctions can return `completed: true` with empty `status`.
  - All `Raw*` structs must keep the loose deserializers from `de.rs` (`de_f64`, `de_opt_u64`, `de_bool_loose`, etc.) because the API mixes strings, `$`-formatted numbers, `""`, `null`, and ints.
  - On BidRL, `filters[perpage]=all` can silently truncate or fail on large auctions; keep `ItemsPageStrategy::AllWithFallback` checking `items.len() < total`.
- **Auction Nation and LocalAuctions differ from BidRL on the same API:**
  - `filters[perpage]=all` returns HTTP 500, so they use `ItemsPageStrategy::Chunked(500)`.
  - `past_sales=true` never responds on either site, and Auction Nation `/api/categories` takes ~100 s for lots that have no category; these return `Unsupported` without a request.
  - Every lot description ends in sale terms ("This Guarantee does NOT include missing parts…") that would break condition inference and keyword filters. `lot_description` keeps only seller text and the guarantee label; `stated_tax_rate` needs the raw description, before stripping.
- **MAC.BID (`sites/mac_bid.rs`):**
  - REST dates are US Eastern wall-clock mislabelled `Z`; convert through `America/New_York`. `expected_closing_utc` in the search index is true UTC.
  - Bid history `bid_amount` exposes other bidders' hidden maximums; read only `displayedBid`.
  - Minimum next bid is a lower bound; real increments grow with price.
- **Valley Bids (`sites/valley_bids.rs`):** robots.txt disallows `/api/`; read only the sitemap and item pages. Every scan and `watch` poll makes one request per item. Item IDs are the first 48 bits of the item UUID.

## Invariants

- **Cache and HTTP:**
  - `HttpClient` initializes `reqwest::Client` lazily via `OnceLock` so warm cache hits avoid ~10 ms OpenSSL setup; do not eagerly call `http()` in constructors.
  - `FetchEngine::fetch_listings` checks `DiskCache` before acquiring the `Semaphore` permit so cache hits never consume concurrency slots.
  - `--concurrency` limits auctions, not requests: each auction can also run `page_concurrency` (6) page requests. Consider the product before raising either.
  - `DiskCache::for_site` prefixes filenames with the site ID because auction IDs collide between sites.
  - BidRL-platform lots get `affiliate_name` from the auction list. With `-a <ID>` that list is read only from cache (up to 1 h old), and never under `--refresh`, `--no-cache`, `--cache-ttl 0s`, or `watch`. Without it the name is blank and `-l <seller>` can drop every lot.
  - `--cache-ttl 0s` maps to `CachePolicy::Refresh` (still writes disk cache); only `--no-cache` disables reads and writes. `watch` hardcodes `CachePolicy::Refresh`.
- **Pricing and condition (`enrich.rs`, `model.rs`):**
  - `Listing::effective_bid()` falls back to `minimum_bid.max(starting_bid)` when `current_bid == 0.0`.
  - `compute_all_in` compounds tax on top of buyer's premium: `bid * (1 + bp/100) * (1 + tax/100) + fee`.
  - `infer_condition` checks `Damaged` and `PartsOrMissing` before `Sealed`/`New` so titles like `"NEW - Cracked"` classify as `Damaged`.

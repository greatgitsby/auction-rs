# `bidrl` — High-Performance Rust CLI & Library for BidRL Resellers

A fast, modular Rust CLI and core library for scanning, filtering, searching, and monitoring auction listings on [bidrl.com](https://www.bidrl.com/).

## Architecture (Built for Speed & Evolution)

The project is organized as a Cargo workspace with strict separation between core logic and presentation:

- **`crates/bidrl-core`** — Reusable, UI-agnostic library:
  - `client::AuctionSource` trait + `BidrlClient`: Pooled HTTP keep-alive client (`reqwest` + `native-tls` + gzip/deflate/brotli + TCP nodelay), defensive PHP-JSON deserializers, exponential backoff retry on transient errors, and `perpage=all` single-round-trip auction fetches with automatic parallel chunked fallback.
  - `fetch::FetchEngine<S>`: Concurrent fan-out across auctions via `futures::stream::buffer_unordered` + bounded `tokio::sync::Semaphore`, per-auction cache lookup before permit acquisition, partial-failure resilience, and live progress callbacks.
  - `cache::DiskCache`: Versioned `postcard` binary snapshot cache with atomic temp-file renames (`~/.cache/bidrl/`) so repeat scans/filters across all ~8,000 live listings complete in milliseconds.
  - `enrich::EnrichmentPipeline` + `Enricher` trait: Pluggable pipeline shipping with:
    - `RetailPriceEnricher`: Extracts stated retail/MSRP prices from titles & descriptions (`(Retail $129)`, `MSRP $299`, etc.).
    - `ConditionEnricher`: Infers condition tags (`sealed`, `new`, `open_box`, `powers_on`, `used`, `damaged`, `parts_missing`) with risk-first priority.
    - `CostMetricsEnricher`: Computes landed `all_in_cost` (`bid * (1 + BP%) * (1 + tax%) + fee`), `next_bid_all_in`, `retail_discount_pct`, and `est_gross_spread`.
  - `query`: Fast in-memory filter & sort engine (multi-term search, case-insensitive regex, exclusions, location/state/category/price/spread/discount/bid-count/ending-soon filters).
- **`crates/bidrl-cli`** — Thin CLI binary (`bidrl`) with `table`, `json`, `jsonl` (streaming NDJSON), and `csv` output formats.

### Extending / Evolving

- **External comps (eBay / Amazon / Keepa)**: Implement `bidrl_core::Enricher` and `.push(...)` it into `EnrichmentPipeline`.
- **Custom storage / alerting / web UI / TUI**: Depend directly on `bidrl-core` without touching CLI code.
- **Additional AuctionMethod sites or tests**: Implement `bidrl_core::AuctionSource` or configure `ClientConfig::base_url`.

## Quick Start

```bash
cargo build --release
./target/release/bidrl --help
```

### Common Reseller Workflows

```bash
# 1. See active warehouse locations & live item volume
bidrl locations

# 2. List open auctions closing soon in California or a specific warehouse
bidrl auctions --state CA --sort ending
bidrl auctions -l Turlock --min-items 20

# 3. Read all listings in one or more specific auctions (ID or pasted URL)
bidrl listings -a 193519 --sort spread
bidrl listings -a 193519,193524 --max-all-in 50 --no-bids

# 4. Scan ALL open auctions site-wide concurrently (takes ~2-4s live, <50ms cached!)
bidrl listings --all --tax-rate 8.25 -o jsonl > all_listings.jsonl

# 5. Find high-spread, non-damaged deals with >= 70% off stated retail
bidrl deals --tax-rate 8.25 --min-discount 70 --min-spread 40 --max-bids 10

# 6. Fast search across live listings (remote API) or full regex/retail scan (--local)
bidrl search "dewalt"
bidrl search "dewalt|milwaukee|makita" --local --regex -x "charger,bag,battery" --sort spread

# 7. Check past sold prices for reseller comps
bidrl search "dyson" --past --max-auctions 40 --sort bid-desc

# 8. Deep-dive a single lot (real local tax rate, removal terms, images, bid history)
bidrl item 26173996 -a 193519

# 9. Watch an auction or keyword live and stream bid changes
bidrl watch -a 193519 --interval 15s --max-all-in 75

# 10. Export to CSV for spreadsheets / Airtable
bidrl deals -l Turlock --min-spread 30 -o csv > turlock_deals.csv
```

### Tuning Performance & Caching

- `--concurrency / -j <N>` (default `24`, env `BIDRL_CONCURRENCY`): Max concurrent HTTP requests when scanning multiple auctions.
- `--cache-ttl <DURATION>` (default `60s`, env `BIDRL_CACHE_TTL`): Reuse local binary snapshots within TTL for sub-50ms repeat queries.
- `--refresh`: Bypass cache reads and refresh snapshots on disk.
- `--no-cache`: Disable disk cache completely.
- `bidrl cache status` / `bidrl cache clear`: Inspect or clear cached snapshots.

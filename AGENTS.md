# AGENTS.md

## Verify

- Fast loop: `cargo check -p bidrl-core` or `cargo test -p bidrl-core -- <test>`
- Pre-finish gate: `cargo fmt --all -- --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`
- Avoid `cargo build --release` during edit loops (thin LTO + `codegen-units = 1` makes it slow); build release only when installing or benchmarking.

## Hard Rules

- **Zero comments in `.rs` files.** Express intent via naming and types; omit `//`, `///`, `//!`, and `/* */`. In `crates/bidrl-cli/src/cli.rs`, write CLI docs with `#[command(about = ...)]` and `#[arg(help = ...)]` attributes, never `///`.
- **Keep `crates/bidrl-core` UI-free.** Never print to stdout/stderr, read CLI env vars, or exit from `bidrl-core`; return `BidrlError` and let `crates/bidrl-cli` handle I/O and formatting.
- **Keep `reqwest` on `default-tls` (`native-tls`), never `rustls`.** `www.bidrl.com` negotiates TLS 1.2 `ECDHE-RSA-AES256-SHA384` (CBC), which `rustls` rejects with `HandshakeFailure`.
- **Bump `CACHE_SCHEMA_VERSION` in `crates/bidrl-core/src/cache.rs`** whenever changing fields or serde layout of `Auction`, `Listing`, `Category`, `Affiliate`, or `CacheEnvelope` (`postcard` is non-self-describing; mismatched versions invalidate cleanly).
- **Add shared dependencies in root `Cargo.toml` `[workspace.dependencies]`** and inherit via `.workspace = true`.

## Where to Extend

- **New `Enricher` stage:** Implement `bidrl_core::enrich::Enricher` (`Send + Sync`) and register in `EnrichmentPipeline::with_reseller_defaults` (`crates/bidrl-core/src/enrich.rs`). Return `is_dynamic() -> true` only if output depends on runtime flags (e.g. `--tax-rate`); static stages run once on fetch and persist in cache. Also update `EnrichmentPipeline::enrich_detail` manually—it does not iterate `self.stages`.
- **New `AuctionSource` / site:** Implement `bidrl_core::client::AuctionSource` (`crates/bidrl-core/src/client.rs`). Before wiring a second source into `bidrl-cli`, generalize concrete `&FetchEngine<BidrlClient>` helpers in `crates/bidrl-cli/src/main.rs` to `<S: AuctionSource>`, replace hardcoded `https://www.bidrl.com/...` fallback URLs in `client.rs`, and namespace `DiskCache` filenames in `cache.rs` by source.
- **New listing filter:** Add field to `ListingFilter` -> `CompiledListingFilter` -> `matches()` (`crates/bidrl-core/src/query.rs`), add flag + `to_filter()` mapping in `ListingFilterArgs` (`crates/bidrl-cli/src/cli.rs`), and add it to `needs_local` in `run_search` (`crates/bidrl-cli/src/main.rs`) if `/api/getitems` remote search cannot satisfy it.
- **New sort order:** Add variant to `ListingSort`/`AuctionSort` + comparator in `crates/bidrl-core/src/query.rs`, then mirror in `ListingSortArg`/`AuctionSortArg` + `From` impl (`crates/bidrl-cli/src/cli.rs`).
- **New CLI subcommand:** Add variant + `Args` struct in `crates/bidrl-cli/src/cli.rs`, handler in `crates/bidrl-cli/src/main.rs`, and formatter in `crates/bidrl-cli/src/output.rs`.
- **New `OutputFormat`:** Add variant in `crates/bidrl-cli/src/cli.rs`, handle it in all 6 `write_*` functions in `crates/bidrl-cli/src/output.rs`, and update the streaming match in `run_watch` (`crates/bidrl-cli/src/main.rs`).

## Footguns

- **BidRL timestamps are non-standard:**
  - `/api/auctions` emits UTC wall-clock strings with a bogus offset suffix (e.g. `2026-12-20T20:00:00+0400`). `de_opt_timestamp` intentionally parses only the first 19 chars as UTC; do not switch to RFC 3339 offset parsing.
  - `/api/getitems` and `/api/ItemData` emit unix timestamps shifted by `timezone`/`time_offset` (e.g. `-7200`). `adjust_item_ts` subtracts the offset (`raw - tz_offset`) to recover true UTC.
- **BidRL PHP API quirks (`crates/bidrl-core/src/client.rs`):**
  - `POST /api/auctions` requires literal `"true"`/`"false"` for `past_sales` (numeric `"1"`/`"0"` breaks). Closed past auctions can return `completed: true` with empty `status`.
  - All `Raw*` structs must keep custom loose deserializers (`de_f64`, `de_opt_u64`, `de_bool_loose`, etc.) because BidRL mixes strings, `$`-formatted numbers, `""`, `null`, and ints.
  - `filters[perpage]=all` can silently truncate or fail on large auctions; keep `ItemsPageStrategy::AllWithFallback` checking `items.len() < total`.
  - `/api/categories` includes a placeholder `"PLEASE DON'T ADD OR REMOVE..."` entry and `/api/affiliatedirectory` includes `_Site Owner`; both are filtered in `client.rs`.
- **Cache & lazy HTTP invariants:**
  - `BidrlClient` initializes `reqwest::Client` lazily via `OnceLock` so warm cache hits avoid ~10 ms OpenSSL setup—do not eagerly call `http()` in constructors.
  - `FetchEngine::fetch_listings` checks `DiskCache` before acquiring the `Semaphore` permit so cache hits never consume concurrency slots.
  - Calling `listings -a <ID>` when `<ID>` is absent from cached `auctions_*` stamps empty `affiliate_name` into that auction's cached items (until refreshed via `--all`/location scan).
  - `--cache-ttl 0s` maps to `CachePolicy::Refresh` (still writes disk cache); only `--no-cache` disables reads and writes. `watch` hardcodes `CachePolicy::Refresh`.
- **Pricing & condition invariants (`enrich.rs`, `model.rs`):**
  - `Listing::effective_bid()` falls back to `minimum_bid.max(starting_bid)` when `current_bid == 0.0`.
  - `compute_all_in` compounds tax on top of buyer's premium: `bid * (1 + bp/100) * (1 + tax/100) + fee`.
  - `infer_condition` checks `Damaged` and `PartsOrMissing` before `Sealed`/`New` so titles like `"NEW - Cracked"` classify as `Damaged`.

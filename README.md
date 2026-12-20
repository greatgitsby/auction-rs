# auction-rs

Rust CLI (`auction`) and library (`auction-core`) for reading, filtering, searching, and monitoring online auction listings. Each marketplace is an adapter chosen with `--site`. Read-only: it never signs in or places bids.

## Install

```bash
cargo install --path crates/auction-cli
```

## Sites

| `--site` | Marketplace | Fees used for all-in cost | Limits |
|---|---|---|---|
| `auction-nation` | [Auction Nation](https://auctionnation.com) | Premium and sales tax stated on each lot | No past-auction list, no categories |
| `mac-bid` | [MAC.BID](https://www.mac.bid) | 15% + $3 per lot + the warehouse's sales tax | Nationwide: use `--state AZ` for Phoenix and Mesa. No past-auction list or category index (`listings -c <TEXT>` works) |
| `local-auctions` | [LocalAuctions](https://localauctions.com) | Premium and sales tax stated on each lot | Sellers include Hanns (`-l hanns`) and Fara (`-l fara`). No past-auction list |
| `valley-bids` | [Valley Bids](https://valleybids.com) | 15% + 9.1% sales tax | One request per item, no retail prices, no past-auction, category or location lists |
| `bidrl` | [BidRL](https://www.bidrl.com) | Premium and fees per lot; sales tax only in `item`, otherwise pass `--tax-rate` | |

Where the past-auction list is missing on Auction Nation and LocalAuctions, one closed auction can still be read with `listings -a <ID> --past`.

Nellis Auction is not supported.

## Usage

```bash
auction sites
export AUCTION_SITE=auction-nation
auction auctions --sort ending
auction deals --min-discount 70 --min-spread 40 --max-bids 15 --urls
auction listings --all -o jsonl > listings.jsonl
auction search "dewalt|milwaukee" --local --regex -x "bag,charger"

auction -s mac-bid deals --state AZ --ending-within 6h
auction -s mac-bid item https://www.mac.bid/auction/105647/lot/70078058 --history 5
auction -s local-auctions listings -l fara --sort spread
auction -s valley-bids listings --all --sort ending
auction -s bidrl --tax-rate 8.25 listings -a 193519 --sort spread
auction -s bidrl watch -a 193519 --interval 15s --max-all-in 75
auction cache status
```

Auctions and items can be given as an ID or a URL from the site. Run `auction --help` or `auction <subcommand> --help` for all flags.

## Global Options

| Flag | Default | Env | Purpose |
|---|---|---|---|
| `-s, --site <site>` | required | `AUCTION_SITE` | Marketplace to read (not needed for `sites` and `cache`) |
| `-o, --output <fmt>` | `table` | — | Output format: `table`, `json`, `jsonl`, `csv` |
| `-j, --concurrency <n>` | `24` for `bidrl`, `8` for others | `AUCTION_CONCURRENCY` | Max auctions fetched at once |
| `--cache-ttl <dur>` | `60s` | `AUCTION_CACHE_TTL` | Disk cache TTL |
| `--refresh` | `false` | — | Bypass cache reads and refresh snapshots |
| `--no-cache` | `false` | — | Disable cache reads and writes |
| `--tax-rate <pct>` | Rate the site states, else 0 | `AUCTION_TAX_RATE` | Override sales tax % for landed cost (`0` for tax-exempt buyers) |
| `--base-url <url>` | The site's own URL | `AUCTION_BASE_URL` | Override the site base URL (for tests/mirrors) |
| `--cache-dir <dir>` | `~/.cache/auction-rs/` | `AUCTION_CACHE_DIR` | Override local disk cache directory |
| `-q, --quiet` | `false` | — | Suppress progress bars and stderr summaries |

## Workspace

- `crates/auction-core` — site adapters, concurrent fetch engine, binary disk cache, enrichment pipeline, and query/sort engine.
- `crates/auction-cli` — `auction` binary and `table` / `json` / `jsonl` / `csv` formatters.

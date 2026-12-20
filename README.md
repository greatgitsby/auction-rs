# auction-rs

Rust CLI (`bidrl`) and library (`bidrl-core`) for reading, filtering, searching, and monitoring [bidrl.com](https://www.bidrl.com/) auction listings.

## Install

```bash
cargo install --path crates/bidrl-cli
```

## Usage

```bash
bidrl locations
bidrl auctions --state CA --sort ending
bidrl listings -a 193519 --sort spread
bidrl listings --all --tax-rate 8.25 -o jsonl > listings.jsonl
bidrl deals --tax-rate 8.25 --min-discount 70 --min-spread 40 --max-bids 15 --urls
bidrl search "dewalt|milwaukee" --local --regex -x "bag,charger"
bidrl search "dyson" --past --max-auctions 40 --sort bid-desc
bidrl item 26173996 -a 193519
bidrl watch -a 193519 --interval 15s --max-all-in 75
bidrl categories
bidrl cache status
```

Run `bidrl --help` or `bidrl <subcommand> --help` for all flags.

## Global Options

| Flag | Default | Env | Purpose |
|---|---|---|---|
| `-o, --output <fmt>` | `table` | — | Output format: `table`, `json`, `jsonl`, `csv` |
| `-j, --concurrency <n>` | `24` | `BIDRL_CONCURRENCY` | Max concurrent HTTP requests |
| `--cache-ttl <dur>` | `60s` | `BIDRL_CACHE_TTL` | Disk cache TTL (`~/.cache/bidrl/`) |
| `--refresh` | `false` | — | Bypass cache reads and refresh snapshots |
| `--no-cache` | `false` | — | Disable cache reads and writes |
| `--tax-rate <pct>` | API tax for `item`, 0 otherwise | `BIDRL_TAX_RATE` | Sales tax % for landed cost calculations (`0` overrides API tax) |
| `--base-url <url>` | `https://www.bidrl.com` | `BIDRL_BASE_URL` | Override BidRL API base URL (for tests/mirrors) |
| `--cache-dir <dir>` | `~/.cache/bidrl/` | `BIDRL_CACHE_DIR` | Override local disk cache directory |
| `-q, --quiet` | `false` | — | Suppress progress bars and stderr summaries |

## Workspace

- `crates/bidrl-core` — API client, concurrent fetch engine, binary disk cache, enrichment pipeline, and query/sort engine.
- `crates/bidrl-cli` — `bidrl` binary and `table` / `json` / `jsonl` / `csv` formatters.

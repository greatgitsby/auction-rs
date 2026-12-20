use bidrl_core::{AuctionSort, AuctionStatus, Condition, ListingFilter, ListingSort};
use clap::{Args, Parser, Subcommand, ValueEnum};
use std::time::Duration;

#[derive(Debug, Parser)]
#[command(
    name = "bidrl",
    version,
    about = "Fast Rust CLI for reading, searching, and analyzing BidRL auction listings",
    long_about = "High-performance CLI for BidRL resellers. Fetches auctions and listings concurrently \
                  with local binary caching, automatic retail/MSRP extraction, landed all-in cost \
                  calculations (bid + buyer's premium + tax), and streaming JSONL/CSV/table output."
)]
pub struct Cli {
    #[arg(
        short = 'o',
        long,
        global = true,
        value_enum,
        default_value_t = OutputFormat::Table,
        help = "Output format"
    )]
    pub output: OutputFormat,

    #[arg(
        short = 'j',
        long,
        global = true,
        default_value_t = 24,
        env = "BIDRL_CONCURRENCY",
        help = "Max concurrent HTTP requests when scanning multiple auctions"
    )]
    pub concurrency: usize,

    #[arg(
        long,
        global = true,
        default_value = "60s",
        value_parser = parse_duration,
        env = "BIDRL_CACHE_TTL",
        help = "Local disk cache TTL (e.g. 60s, 5m, 0s to disable reads)"
    )]
    pub cache_ttl: Duration,

    #[arg(
        long,
        global = true,
        help = "Bypass cache reads and refresh cached snapshots from BidRL"
    )]
    pub refresh: bool,

    #[arg(
        long,
        global = true,
        help = "Disable disk cache completely (no reads or writes)"
    )]
    pub no_cache: bool,

    #[arg(
        long,
        global = true,
        env = "BIDRL_TAX_RATE",
        help = "Override BidRL's API sales tax % for landed all-in calculations (e.g. 8.25; use 0 for tax-exempt buyers; omit to use the API's real tax rate for item details and 0% for listing scans)"
    )]
    pub tax_rate: Option<f64>,

    #[arg(
        long,
        global = true,
        env = "BIDRL_BASE_URL",
        help = "Override BidRL API base URL (e.g. http://127.0.0.1:8080 for testing)"
    )]
    pub base_url: Option<String>,

    #[arg(
        long,
        global = true,
        env = "BIDRL_CACHE_DIR",
        help = "Override local disk cache directory"
    )]
    pub cache_dir: Option<std::path::PathBuf>,

    #[arg(
        long,
        global = true,
        default_value = "30s",
        value_parser = parse_duration,
        help = "HTTP request timeout per call (e.g. 30s)"
    )]
    pub timeout: Duration,

    #[arg(
        short = 'q',
        long,
        global = true,
        help = "Suppress progress bars and summary footers on stderr"
    )]
    pub quiet: bool,

    #[arg(
        short = 'v',
        long,
        global = true,
        help = "Enable verbose diagnostic logging on stderr"
    )]
    pub verbose: bool,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum OutputFormat {
    Table,
    Json,
    Jsonl,
    Csv,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    #[command(alias = "a", about = "List and filter BidRL auctions")]
    Auctions(AuctionsArgs),

    #[command(
        aliases = ["ls", "items"],
        about = "Read listings from specific auction(s) or concurrently across all matching auctions"
    )]
    Listings(ListingsArgs),

    #[command(
        alias = "s",
        about = "Search listings by keyword or regex (remote API or full local multi-auction scan)"
    )]
    Search(SearchArgs),

    #[command(
        alias = "d",
        about = "Reseller deal scanner: find high-discount / high-spread lots across auctions"
    )]
    Deals(DealsArgs),

    #[command(
        alias = "i",
        about = "Fetch full item details, real tax rate, pickup terms, images, and bid history"
    )]
    Item(ItemArgs),

    #[command(
        alias = "w",
        about = "Live-watch auctions or filters and stream price/bid changes as they happen"
    )]
    Watch(WatchArgs),

    #[command(
        alias = "affiliates",
        about = "List BidRL affiliate warehouse locations with live auction counts"
    )]
    Locations(LocationsArgs),

    #[command(alias = "cats", about = "List BidRL item categories")]
    Categories,

    #[command(about = "Inspect or clear the local binary disk cache")]
    Cache(CacheArgs),
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum StatusArg {
    Open,
    Upcoming,
    Closed,
    All,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum AuctionSortArg {
    Ending,
    Ended,
    Items,
    Title,
    Id,
}

impl From<AuctionSortArg> for AuctionSort {
    fn from(v: AuctionSortArg) -> Self {
        match v {
            AuctionSortArg::Ending => AuctionSort::EndingSoon,
            AuctionSortArg::Ended => AuctionSort::EndedRecently,
            AuctionSortArg::Items => AuctionSort::ItemsDesc,
            AuctionSortArg::Title => AuctionSort::TitleAsc,
            AuctionSortArg::Id => AuctionSort::IdDesc,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum ListingSortArg {
    Ending,
    Bid,
    BidDesc,
    AllIn,
    AllInDesc,
    Bids,
    BidsDesc,
    Discount,
    Spread,
    Retail,
    Lot,
    Title,
}

impl From<ListingSortArg> for ListingSort {
    fn from(v: ListingSortArg) -> Self {
        match v {
            ListingSortArg::Ending => ListingSort::EndingSoon,
            ListingSortArg::Bid => ListingSort::BidAsc,
            ListingSortArg::BidDesc => ListingSort::BidDesc,
            ListingSortArg::AllIn => ListingSort::AllInAsc,
            ListingSortArg::AllInDesc => ListingSort::AllInDesc,
            ListingSortArg::Bids => ListingSort::BidsAsc,
            ListingSortArg::BidsDesc => ListingSort::BidsDesc,
            ListingSortArg::Discount => ListingSort::DiscountDesc,
            ListingSortArg::Spread => ListingSort::SpreadDesc,
            ListingSortArg::Retail => ListingSort::RetailDesc,
            ListingSortArg::Lot => ListingSort::LotAsc,
            ListingSortArg::Title => ListingSort::TitleAsc,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum ConditionArg {
    Sealed,
    New,
    OpenBox,
    PowersOn,
    Used,
    Damaged,
    PartsMissing,
    Unknown,
}

impl From<ConditionArg> for Condition {
    fn from(v: ConditionArg) -> Self {
        match v {
            ConditionArg::Sealed => Condition::Sealed,
            ConditionArg::New => Condition::New,
            ConditionArg::OpenBox => Condition::OpenBox,
            ConditionArg::PowersOn => Condition::PowersOn,
            ConditionArg::Used => Condition::Used,
            ConditionArg::Damaged => Condition::Damaged,
            ConditionArg::PartsMissing => Condition::PartsOrMissing,
            ConditionArg::Unknown => Condition::Unknown,
        }
    }
}

#[derive(Debug, Args)]
pub struct AuctionsArgs {
    #[arg(
        long,
        help = "Fetch closed past-sales auctions instead of active/upcoming auctions"
    )]
    pub past: bool,

    #[arg(
        long,
        value_enum,
        help = "Filter by auction status (defaults to open unless --past is set)"
    )]
    pub status: Option<StatusArg>,

    #[arg(
        short = 'l',
        long,
        alias = "location",
        help = "Filter by affiliate / warehouse name or city (substring match, e.g. Turlock, Natomas)"
    )]
    pub affiliate: Option<String>,

    #[arg(long, help = "Filter by 2-letter state code (e.g. CA, TX, IN)")]
    pub state: Option<String>,

    #[arg(long, help = "Filter by city substring")]
    pub city: Option<String>,

    #[arg(
        short = 'k',
        long,
        help = "Filter auctions whose title/location contains this keyword"
    )]
    pub keyword: Option<String>,

    #[arg(long, help = "Minimum number of items in the auction")]
    pub min_items: Option<u32>,

    #[arg(
        long,
        value_parser = parse_duration,
        help = "Only auctions closing within this duration (e.g. 2h, 24h, 3d)"
    )]
    pub ending_within: Option<Duration>,

    #[arg(long, help = "Include 0-item announcement/placeholder auctions")]
    pub include_empty: bool,

    #[arg(long, value_enum, default_value_t = AuctionSortArg::Ending, help = "Sort order")]
    pub sort: AuctionSortArg,

    #[arg(short = 'n', long, help = "Maximum number of auctions to display")]
    pub limit: Option<usize>,
}

#[derive(Debug, Args, Clone, Default)]
pub struct ListingFilterArgs {
    #[arg(
        short = 'k',
        long,
        help = "Keyword or regex filter against title, description, and lot number"
    )]
    pub query: Option<String>,

    #[arg(
        short = 'r',
        long,
        help = "Interpret --query as a case-insensitive regular expression"
    )]
    pub regex: bool,

    #[arg(
        short = 'x',
        long,
        value_delimiter = ',',
        help = "Exclude listings containing any of these terms (repeatable or comma-separated)"
    )]
    pub exclude: Vec<String>,

    #[arg(short = 'c', long, help = "Filter by category name substring")]
    pub category: Option<String>,

    #[arg(
        short = 'l',
        long,
        alias = "location",
        help = "Filter by affiliate/warehouse location substring (e.g. Turlock, Sacramento)"
    )]
    pub affiliate: Option<String>,

    #[arg(long, help = "Filter by 2-letter state code (e.g. CA)")]
    pub state: Option<String>,

    #[arg(long, help = "Filter by city substring")]
    pub city: Option<String>,

    #[arg(long, help = "Minimum current/effective bid ($)")]
    pub min_bid: Option<f64>,

    #[arg(long, help = "Maximum current/effective bid ($)")]
    pub max_bid: Option<f64>,

    #[arg(
        long,
        help = "Maximum landed all-in cost ($) including buyer's premium & tax"
    )]
    pub max_all_in: Option<f64>,

    #[arg(long, help = "Minimum stated retail/MSRP ($)")]
    pub min_retail: Option<f64>,

    #[arg(
        long,
        help = "Minimum discount % off stated retail (e.g. 70 for >=70% off)"
    )]
    pub min_discount: Option<f64>,

    #[arg(
        long,
        help = "Minimum estimated gross spread (retail - all_in_cost, $)"
    )]
    pub min_spread: Option<f64>,

    #[arg(long, help = "Minimum bid count")]
    pub min_bids: Option<u32>,

    #[arg(
        long,
        help = "Maximum bid count (great for finding low-competition lots)"
    )]
    pub max_bids: Option<u32>,

    #[arg(long, help = "Only items with 0 bids so far")]
    pub no_bids: bool,

    #[arg(long, help = "Only items with a parsed Retail/MSRP price")]
    pub has_retail: bool,

    #[arg(long, help = "Exclude items with an unmet reserve price")]
    pub no_reserve: bool,

    #[arg(
        long,
        help = "Exclude items flagged as damaged / broken / missing parts"
    )]
    pub exclude_damaged: bool,

    #[arg(long, value_enum, help = "Require a specific inferred condition")]
    pub condition: Option<ConditionArg>,

    #[arg(
        long,
        value_parser = parse_duration,
        help = "Only items closing within this duration (e.g. 30m, 2h, 1d)"
    )]
    pub ending_within: Option<Duration>,
}

impl ListingFilterArgs {
    pub fn to_filter(&self, only_open_time: bool) -> ListingFilter {
        ListingFilter {
            query: self.query.clone(),
            regex: self.regex,
            exclude: self.exclude.clone(),
            category: self.category.clone(),
            affiliate: self.affiliate.clone(),
            state: self.state.clone(),
            city: self.city.clone(),
            min_bid: self.min_bid,
            max_bid: self.max_bid,
            max_all_in: self.max_all_in,
            min_retail: self.min_retail,
            min_discount_pct: self.min_discount,
            min_spread: self.min_spread,
            min_bids: self.min_bids,
            max_bids: self.max_bids,
            no_bids: self.no_bids,
            has_retail: self.has_retail,
            no_reserve: self.no_reserve,
            exclude_damaged: self.exclude_damaged,
            condition: self.condition.map(Into::into),
            ending_within: self.ending_within,
            only_open_time,
        }
    }
}

#[derive(Debug, Args)]
pub struct ListingsArgs {
    #[arg(
        short = 'a',
        long = "auction",
        value_delimiter = ',',
        help = "Specific auction ID(s) or BidRL auction URL(s) (repeatable or comma-separated)"
    )]
    pub auctions: Vec<String>,

    #[arg(
        long,
        help = "Scan ALL matching auctions site-wide (implied if --affiliate/--state/--city/--past is given without --auction)"
    )]
    pub all: bool,

    #[arg(
        long,
        help = "Read closed/sold listings from past auctions (great for reseller price comps!)"
    )]
    pub past: bool,

    #[arg(
        long,
        help = "Limit how many auctions to fetch when scanning multiple auctions"
    )]
    pub max_auctions: Option<usize>,

    #[command(flatten)]
    pub filter: ListingFilterArgs,

    #[arg(long, value_enum, default_value_t = ListingSortArg::Ending, help = "Sort order")]
    pub sort: ListingSortArg,

    #[arg(short = 'n', long, help = "Maximum number of listings to output")]
    pub limit: Option<usize>,

    #[arg(long, help = "Include full listing URL column in table output")]
    pub urls: bool,
}

#[derive(Debug, Args)]
pub struct SearchArgs {
    #[arg(
        value_name = "QUERY",
        help = "Search query (keywords, or regex when used with --local --regex)"
    )]
    pub search_query: String,

    #[arg(
        long,
        help = "Perform full local scan across all open auctions instead of server-side search"
    )]
    pub local: bool,

    #[arg(
        long,
        help = "Search closed past-sales auctions for sold price comps (implies --local)"
    )]
    pub past: bool,

    #[arg(
        long,
        help = "Limit how many auctions to scan when using --local or --past"
    )]
    pub max_auctions: Option<usize>,

    #[command(flatten)]
    pub filter: ListingFilterArgs,

    #[arg(long, value_enum, default_value_t = ListingSortArg::Ending, help = "Sort order")]
    pub sort: ListingSortArg,

    #[arg(
        short = 'n',
        long,
        default_value_t = 50,
        help = "Maximum number of results to return"
    )]
    pub limit: usize,

    #[arg(long, help = "Include full listing URL column in table output")]
    pub urls: bool,
}

#[derive(Debug, Args)]
pub struct DealsArgs {
    #[arg(
        short = 'a',
        long = "auction",
        value_delimiter = ',',
        help = "Restrict deal scan to specific auction ID(s) or URL(s)"
    )]
    pub auctions: Vec<String>,

    #[arg(long, help = "Limit how many auctions to scan")]
    pub max_auctions: Option<usize>,

    #[arg(
        long,
        help = "Include items without a parsed retail price (disables default --has-retail)"
    )]
    pub include_no_retail: bool,

    #[arg(
        long,
        help = "Include damaged / missing-parts items (disabled by default in deals mode)"
    )]
    pub include_damaged: bool,

    #[command(flatten)]
    pub filter: ListingFilterArgs,

    #[arg(
        long,
        value_enum,
        default_value_t = ListingSortArg::Spread,
        help = "Sort order (defaults to highest gross spread)"
    )]
    pub sort: ListingSortArg,

    #[arg(
        short = 'n',
        long,
        default_value_t = 40,
        help = "Maximum number of deals to output"
    )]
    pub limit: usize,

    #[arg(long, help = "Include full listing URL column in table output")]
    pub urls: bool,
}

#[derive(Debug, Args)]
pub struct ItemArgs {
    #[arg(
        help = "Item ID or full BidRL item URL (e.g. 26173996 or https://www.bidrl.com/auction/193519/item/...-26173996/)"
    )]
    pub item: String,

    #[arg(
        short = 'a',
        long,
        help = "Optional auction ID (auto-extracted if a full URL is provided)"
    )]
    pub auction: Option<u64>,

    #[arg(
        long,
        default_value_t = 10,
        help = "Number of recent bid history entries to display in table mode"
    )]
    pub history: usize,
}

#[derive(Debug, Args)]
pub struct WatchArgs {
    #[arg(
        short = 'a',
        long = "auction",
        value_delimiter = ',',
        help = "Specific auction ID(s) or URL(s) to watch"
    )]
    pub auctions: Vec<String>,

    #[arg(
        long,
        default_value = "20s",
        value_parser = parse_duration,
        help = "Polling interval (e.g. 15s, 30s, 1m)"
    )]
    pub interval: Duration,

    #[arg(
        long,
        default_value_t = 10,
        help = "Limit how many matching auctions to watch when --auction is omitted"
    )]
    pub max_auctions: usize,

    #[arg(
        long,
        default_value_t = 0,
        help = "Stop after N poll iterations (0 = run until Ctrl-C)"
    )]
    pub iterations: usize,

    #[command(flatten)]
    pub filter: ListingFilterArgs,
}

#[derive(Debug, Args)]
pub struct LocationsArgs {
    #[arg(long, help = "Filter locations by state code (e.g. CA, TX, IN)")]
    pub state: Option<String>,

    #[arg(short = 'k', long, help = "Filter locations by name/city substring")]
    pub keyword: Option<String>,
}

#[derive(Debug, Args)]
pub struct CacheArgs {
    #[command(subcommand)]
    pub action: CacheAction,
}

#[derive(Debug, Subcommand)]
pub enum CacheAction {
    #[command(about = "Show cache directory, entry count, disk usage, and freshness")]
    Status,
    #[command(about = "Delete all cached snapshots")]
    Clear,
}

pub fn parse_duration(s: &str) -> Result<Duration, String> {
    humantime::parse_duration(s).map_err(|e| format!("invalid duration '{s}': {e}"))
}

pub fn status_arg_to_filter(arg: Option<StatusArg>, past: bool) -> Option<AuctionStatus> {
    match arg {
        Some(StatusArg::Open) => Some(AuctionStatus::Open),
        Some(StatusArg::Upcoming) => Some(AuctionStatus::Upcoming),
        Some(StatusArg::Closed) => Some(AuctionStatus::Closed),
        Some(StatusArg::All) => None,
        None => {
            if past {
                None
            } else {
                Some(AuctionStatus::Open)
            }
        }
    }
}

pub fn parse_auction_id(input: &str) -> anyhow::Result<u64> {
    let trimmed = input.trim();
    if let Ok(id) = trimmed.parse::<u64>() {
        return Ok(id);
    }
    if let Some(after) = trimmed.split("/auction/").nth(1) {
        let seg = after.split('/').next().unwrap_or("");
        if let Ok(id) = seg.parse::<u64>() {
            return Ok(id);
        }
        if let Some(tail) = seg.rsplit('-').next()
            && let Ok(id) = tail.parse::<u64>()
        {
            return Ok(id);
        }
    }
    anyhow::bail!("could not parse auction ID from '{input}'")
}

pub fn parse_item_ref(input: &str) -> anyhow::Result<(u64, Option<u64>)> {
    let trimmed = input.trim();
    if let Ok(id) = trimmed.parse::<u64>() {
        return Ok((id, None));
    }

    let auction_id = parse_auction_id(trimmed).ok();
    if let Some(after) = trimmed.split("/item/").nth(1) {
        let seg = after.split('/').next().unwrap_or("");
        if let Ok(id) = seg.parse::<u64>() {
            return Ok((id, auction_id));
        }
        if let Some(tail) = seg.rsplit('-').next()
            && let Ok(id) = tail.parse::<u64>()
        {
            return Ok((id, auction_id));
        }
    }

    anyhow::bail!("could not parse item ID from '{input}'")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_auction_and_item_urls() {
        assert_eq!(parse_auction_id("193519").unwrap(), 193519);
        assert_eq!(
            parse_auction_id("https://www.bidrl.com/auction/mystery-box-193478/bidgallery/")
                .unwrap(),
            193478
        );
        assert_eq!(
            parse_item_ref("https://www.bidrl.com/auction/193478/item/mystery-box-26169648/")
                .unwrap(),
            (26169648, Some(193478))
        );
        assert_eq!(parse_item_ref("26169648").unwrap(), (26169648, None));
    }
}

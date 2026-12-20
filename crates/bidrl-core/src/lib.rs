pub mod cache;
pub mod client;
pub mod enrich;
pub mod error;
pub mod fetch;
pub mod model;
pub mod query;
pub mod text;

pub use cache::{CachePolicy, CacheStats, DiskCache};
pub use client::{AuctionSource, BidrlClient, ClientConfig, ItemsPageStrategy, RemoteSearchResult};
pub use enrich::{
    ConditionEnricher, CostMetricsEnricher, Enricher, EnrichmentPipeline, RetailPriceEnricher,
    compute_all_in, extract_retail_price, infer_condition,
};
pub use error::{BidrlError, Result};
pub use fetch::{
    AuctionFetchError, AuctionTarget, FetchEngine, FetchOptions, FetchProgress, FetchReport,
    FetchStats,
};
pub use model::{
    Affiliate, Auction, AuctionStatus, BidHistoryEntry, Category, Condition, Listing,
    ListingDetail, ShowClosed,
};
pub use query::{
    AuctionFilter, AuctionSort, CompiledListingFilter, ListingFilter, ListingSort, sort_auctions,
    sort_listings,
};
pub use text::{clean_text, decode_html_entities};

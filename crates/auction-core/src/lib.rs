pub mod cache;
mod de;
pub mod enrich;
pub mod error;
pub mod fetch;
pub mod http;
pub mod model;
pub mod query;
pub mod site;
pub mod sites;
pub mod source;
pub mod text;

pub use cache::{CachePolicy, CacheStats, DiskCache};
pub use enrich::{
    ConditionEnricher, CostMetricsEnricher, Enricher, EnrichmentPipeline, RetailPriceEnricher,
    compute_all_in, extract_retail_price, infer_condition,
};
pub use error::{AuctionError, Result};
pub use fetch::{
    AuctionFetchError, AuctionTarget, FetchEngine, FetchOptions, FetchProgress, FetchReport,
    FetchStats,
};
pub use http::{ClientConfig, ItemsPageStrategy};
pub use model::{
    Affiliate, Auction, AuctionStatus, BidHistoryEntry, Category, Condition, Listing,
    ListingDetail, ShowClosed,
};
pub use query::{
    AuctionFilter, AuctionSort, CompiledListingFilter, ListingFilter, ListingSort, sort_auctions,
    sort_listings,
};
pub use site::Site;
pub use sites::{
    SiteAdapter, bidgallery::BidgalleryClient, mac_bid::MacBidClient, valley_bids::ValleyBidsClient,
};
pub use source::{AuctionSource, RemoteSearchResult};
pub use text::{clean_text, decode_html_entities};

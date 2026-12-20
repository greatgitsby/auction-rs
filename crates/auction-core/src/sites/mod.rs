pub mod bidgallery;
pub mod mac_bid;
pub mod valley_bids;

use crate::error::Result;
use crate::http::ClientConfig;
use crate::model::{Affiliate, Auction, Category, Listing, ListingDetail, ShowClosed};
use crate::site::Site;
use crate::source::{AuctionSource, RemoteSearchResult};
use bidgallery::BidgalleryClient;
use mac_bid::MacBidClient;
use valley_bids::ValleyBidsClient;

#[derive(Debug, Clone)]
pub enum SiteAdapter {
    Bidgallery(BidgalleryClient),
    MacBid(MacBidClient),
    ValleyBids(ValleyBidsClient),
}

impl SiteAdapter {
    pub fn new(site: Site, config: ClientConfig) -> Self {
        match site {
            Site::Bidrl | Site::AuctionNation | Site::LocalAuctions => {
                Self::Bidgallery(BidgalleryClient::new(site, config))
            }
            Site::MacBid => Self::MacBid(MacBidClient::new(config)),
            Site::ValleyBids => Self::ValleyBids(ValleyBidsClient::new(config)),
        }
    }
}

macro_rules! dispatch {
    ($self:ident, $client:ident => $call:expr) => {
        match $self {
            SiteAdapter::Bidgallery($client) => $call,
            SiteAdapter::MacBid($client) => $call,
            SiteAdapter::ValleyBids($client) => $call,
        }
    };
}

impl AuctionSource for SiteAdapter {
    fn supports_remote_search(&self) -> bool {
        dispatch!(self, client => client.supports_remote_search())
    }

    async fn list_auctions(&self, past_sales: bool) -> Result<Vec<Auction>> {
        dispatch!(self, client => client.list_auctions(past_sales).await)
    }

    async fn list_auction_items(
        &self,
        auction_id: u64,
        show_closed: ShowClosed,
    ) -> Result<Vec<Listing>> {
        dispatch!(self, client => client.list_auction_items(auction_id, show_closed).await)
    }

    async fn search_items_remote(
        &self,
        keyword: &str,
        page: u32,
        per_page: u32,
    ) -> Result<RemoteSearchResult> {
        dispatch!(self, client => client.search_items_remote(keyword, page, per_page).await)
    }

    async fn get_item_detail(&self, item_id: u64, auction_id: u64) -> Result<ListingDetail> {
        dispatch!(self, client => client.get_item_detail(item_id, auction_id).await)
    }

    async fn list_categories(&self) -> Result<Vec<Category>> {
        dispatch!(self, client => client.list_categories().await)
    }

    async fn list_affiliates(&self) -> Result<Vec<Affiliate>> {
        dispatch!(self, client => client.list_affiliates().await)
    }
}

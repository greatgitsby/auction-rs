use crate::error::Result;
use crate::model::{Affiliate, Auction, Category, Listing, ListingDetail, ShowClosed};
use std::future::Future;

#[derive(Debug, Clone)]
pub struct RemoteSearchResult {
    pub total: u32,
    pub page: u32,
    pub total_pages: u32,
    pub items: Vec<Listing>,
}

pub trait AuctionSource: Send + Sync {
    fn supports_remote_search(&self) -> bool {
        true
    }

    fn list_auctions(&self, past_sales: bool) -> impl Future<Output = Result<Vec<Auction>>> + Send;

    fn list_auction_items(
        &self,
        auction_id: u64,
        show_closed: ShowClosed,
    ) -> impl Future<Output = Result<Vec<Listing>>> + Send;

    fn search_items_remote(
        &self,
        keyword: &str,
        page: u32,
        per_page: u32,
    ) -> impl Future<Output = Result<RemoteSearchResult>> + Send;

    fn get_item_detail(
        &self,
        item_id: u64,
        auction_id: u64,
    ) -> impl Future<Output = Result<ListingDetail>> + Send;

    fn list_categories(&self) -> impl Future<Output = Result<Vec<Category>>> + Send;

    fn list_affiliates(&self) -> impl Future<Output = Result<Vec<Affiliate>>> + Send;
}

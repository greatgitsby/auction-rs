use crate::de::{
    de_bool_loose, de_f64, de_opt_i64, de_opt_timestamp, de_opt_u64, de_string, de_u32,
};
use crate::error::{AuctionError, Result};
use crate::http::{ClientConfig, HttpClient, ItemsPageStrategy};
use crate::model::{
    Affiliate, Auction, AuctionStatus, BidHistoryEntry, Category, Condition, Listing,
    ListingDetail, ShowClosed,
};
use crate::site::Site;
use crate::source::{AuctionSource, RemoteSearchResult};
use crate::text::clean_text;
use futures::stream::{self, StreamExt};
use regex::Regex;
use serde::Deserialize;
use std::sync::OnceLock;
use tracing::debug;

#[derive(Debug, Clone)]
pub struct BidgalleryClient {
    site: Site,
    http: HttpClient,
}

impl BidgalleryClient {
    pub fn new(site: Site, config: ClientConfig) -> Self {
        Self {
            site,
            http: HttpClient::new(config),
        }
    }

    async fn fetch_auctions_page(
        &self,
        past_sales: bool,
        page: u32,
        per_page: u32,
    ) -> Result<RawAuctionsResponse> {
        let form = [
            ("filters[perpage]", per_page.to_string()),
            ("filters[page]", page.to_string()),
            (
                "past_sales",
                if past_sales { "true" } else { "false" }.to_string(),
            ),
        ];
        self.http.post_form_json("/api/auctions", &form).await
    }

    async fn fetch_items_page(
        &self,
        auction_id: u64,
        show_closed: ShowClosed,
        page: u32,
        per_page: &str,
    ) -> Result<RawItemsResponse> {
        let form = [
            ("auction_id", auction_id.to_string()),
            ("filters[perpage]", per_page.to_string()),
            ("filters[page]", page.to_string()),
            ("item_type", "itemlist".to_string()),
            ("show_closed", show_closed.as_api_param().to_string()),
        ];
        self.http.post_form_json("/api/getitems", &form).await
    }

    async fn fetch_items_chunked(
        &self,
        auction_id: u64,
        show_closed: ShowClosed,
        chunk_size: u32,
    ) -> Result<Vec<Listing>> {
        let per_page_str = chunk_size.to_string();
        let first = self
            .fetch_items_page(auction_id, show_closed, 1, &per_page_str)
            .await?;

        let total_pages = first.total_pages.max(1);
        let mut all_items: Vec<Listing> = first
            .items
            .into_iter()
            .filter_map(|raw| raw.into_listing(self.site))
            .collect();

        if total_pages <= 1 {
            return Ok(all_items);
        }

        let per_page_owned = per_page_str;
        let mut pages = stream::iter(2..=total_pages)
            .map(|page| {
                let per_page = per_page_owned.clone();
                async move {
                    let resp = self
                        .fetch_items_page(auction_id, show_closed, page, &per_page)
                        .await?;
                    Ok::<(u32, Vec<Listing>), AuctionError>((
                        page,
                        resp.items
                            .into_iter()
                            .filter_map(|raw| raw.into_listing(self.site))
                            .collect(),
                    ))
                }
            })
            .buffer_unordered(self.http.config().page_concurrency);

        let mut remaining: Vec<(u32, Vec<Listing>)> =
            Vec::with_capacity((total_pages - 1) as usize);
        while let Some(res) = pages.next().await {
            remaining.push(res?);
        }
        remaining.sort_by_key(|(p, _)| *p);
        for (_, mut batch) in remaining {
            all_items.append(&mut batch);
        }

        Ok(all_items)
    }
}

impl AuctionSource for BidgalleryClient {
    async fn list_auctions(&self, past_sales: bool) -> Result<Vec<Auction>> {
        if past_sales && self.site != Site::Bidrl {
            return Err(AuctionError::Unsupported {
                site: self.site.name(),
                reason: "its past-auction list does not respond; pass a closed auction directly, e.g. listings -a <ID> --past",
            });
        }
        let per_page = self.http.config().auctions_per_page;
        let first = self.fetch_auctions_page(past_sales, 1, per_page).await?;
        let total_pages = first.total_pages.max(1);

        let mut auctions: Vec<Auction> = first
            .data
            .into_iter()
            .filter_map(|raw| raw.into_auction(self.site))
            .collect();

        if total_pages > 1 {
            let mut pages = stream::iter(2..=total_pages)
                .map(|page| async move {
                    let resp = self.fetch_auctions_page(past_sales, page, per_page).await?;
                    let batch: Vec<Auction> = resp
                        .data
                        .into_iter()
                        .filter_map(|raw| raw.into_auction(self.site))
                        .collect();
                    Ok::<(u32, Vec<Auction>), AuctionError>((page, batch))
                })
                .buffer_unordered(self.http.config().page_concurrency);

            let mut rest = Vec::with_capacity((total_pages - 1) as usize);
            while let Some(res) = pages.next().await {
                rest.push(res?);
            }
            rest.sort_by_key(|(p, _)| *p);
            for (_, mut batch) in rest {
                auctions.append(&mut batch);
            }
        }

        debug!(
            past_sales,
            count = auctions.len(),
            total_pages,
            "fetched auctions list"
        );
        Ok(auctions)
    }

    async fn list_auction_items(
        &self,
        auction_id: u64,
        show_closed: ShowClosed,
    ) -> Result<Vec<Listing>> {
        match self.http.config().items_page_strategy {
            ItemsPageStrategy::AllWithFallback(fallback_chunk) => {
                match self
                    .fetch_items_page(auction_id, show_closed, 1, "all")
                    .await
                {
                    Ok(resp) => {
                        let expected = resp.total;
                        let returned = resp.items.len() as u32;
                        if expected > 0 && returned < expected {
                            debug!(
                                auction_id,
                                expected,
                                returned,
                                "perpage=all returned partial results; falling back to chunked pagination"
                            );
                            self.fetch_items_chunked(auction_id, show_closed, fallback_chunk)
                                .await
                        } else {
                            Ok(resp
                                .items
                                .into_iter()
                                .filter_map(|raw| raw.into_listing(self.site))
                                .collect())
                        }
                    }
                    Err(err) => {
                        debug!(
                            auction_id,
                            error = %err,
                            "perpage=all failed; falling back to chunked pagination"
                        );
                        self.fetch_items_chunked(auction_id, show_closed, fallback_chunk)
                            .await
                    }
                }
            }
            ItemsPageStrategy::Chunked(chunk_size) => {
                self.fetch_items_chunked(auction_id, show_closed, chunk_size)
                    .await
            }
        }
    }

    async fn search_items_remote(
        &self,
        keyword: &str,
        page: u32,
        per_page: u32,
    ) -> Result<RemoteSearchResult> {
        let form = [
            ("filters[keyword]", keyword.to_string()),
            ("filters[page]", page.max(1).to_string()),
            ("filters[perpage]", per_page.max(1).to_string()),
        ];
        let resp: RawItemsResponse = self.http.post_form_json("/api/getitems", &form).await?;
        Ok(RemoteSearchResult {
            total: resp.total,
            page: resp.page.max(1),
            total_pages: resp.total_pages.max(1),
            items: resp
                .items
                .into_iter()
                .filter_map(|raw| raw.into_listing(self.site))
                .collect(),
        })
    }

    async fn get_item_detail(&self, item_id: u64, auction_id: u64) -> Result<ListingDetail> {
        let url = self.http.url("/api/ItemData");
        let form = [
            ("item_id", item_id.to_string()),
            ("auction_id", auction_id.to_string()),
        ];
        let raw: RawItemDetail = self.http.post_form_json("/api/ItemData", &form).await?;
        raw.into_detail(self.site, &url)
    }

    async fn list_categories(&self) -> Result<Vec<Category>> {
        if self.site == Site::AuctionNation {
            return Err(AuctionError::Unsupported {
                site: self.site.name(),
                reason: "lots are not assigned to categories",
            });
        }
        let raw: Vec<RawCategory> = self.http.get_json("/api/categories").await?;
        Ok(raw
            .into_iter()
            .filter_map(|c| {
                let id = c.id?;
                let name = clean_text(&c.name);
                if name.is_empty() || name.contains("PLEASE DON'T ADD OR REMOVE") {
                    return None;
                }
                Some(Category {
                    id,
                    name,
                    parent_id: c.parent_id.filter(|&p| p > 0),
                })
            })
            .collect())
    }

    async fn list_affiliates(&self) -> Result<Vec<Affiliate>> {
        let form = [("filters[perpage]", "500".to_string())];
        let raw: RawAffiliatesResponse = self
            .http
            .post_form_json("/api/affiliatedirectory", &form)
            .await?;
        Ok(raw
            .data
            .into_iter()
            .filter_map(|a| {
                let company_name = clean_text(&a.company_name);
                if company_name.is_empty() || a.fullname == "_Site Owner" {
                    return None;
                }
                Some(Affiliate {
                    company_name,
                    slug: a.landing_page_slug,
                    city: clean_text(&a.aff_city),
                    state: clean_text(&a.aff_state),
                    zip: clean_text(&a.aff_zip),
                    address: clean_text(&a.aff_address),
                    phone: clean_text(&a.aff_phone),
                    email: clean_text(&a.aff_email),
                })
            })
            .collect())
    }
}

#[derive(Debug, Deserialize)]
struct RawAuctionsResponse {
    #[serde(default)]
    data: Vec<RawAuction>,
    #[serde(default, deserialize_with = "de_u32")]
    total_pages: u32,
}

#[derive(Debug, Deserialize)]
struct RawAuction {
    #[serde(default, deserialize_with = "de_opt_u64")]
    id: Option<u64>,
    #[serde(default, deserialize_with = "de_string")]
    title: String,
    #[serde(default, deserialize_with = "de_string")]
    status: String,
    #[serde(default, deserialize_with = "de_u32")]
    item_count: u32,
    #[serde(default, deserialize_with = "de_opt_timestamp")]
    starts: Option<i64>,
    #[serde(default, deserialize_with = "de_opt_timestamp")]
    ends: Option<i64>,
    #[serde(default, deserialize_with = "de_opt_timestamp")]
    last_item_closes: Option<i64>,
    #[serde(default, deserialize_with = "de_string")]
    address: String,
    #[serde(default, deserialize_with = "de_string")]
    city: String,
    #[serde(default, deserialize_with = "de_string")]
    state_abbreviation: String,
    #[serde(default, deserialize_with = "de_string")]
    zip: String,
    #[serde(default, deserialize_with = "de_opt_u64")]
    affiliate_id: Option<u64>,
    #[serde(default, deserialize_with = "de_string")]
    aff_company_name: String,
    #[serde(default, deserialize_with = "de_string")]
    url: String,
    #[serde(default, deserialize_with = "de_string")]
    auction_id_slug: String,
    #[serde(default, deserialize_with = "de_string")]
    main_thumb_url: String,
    #[serde(default, deserialize_with = "de_bool_loose")]
    completed: bool,
}

impl RawAuction {
    fn into_auction(self, site: Site) -> Option<Auction> {
        let id = self.id?;
        let status = if self.completed && self.status.trim().is_empty() {
            AuctionStatus::Closed
        } else {
            AuctionStatus::from_raw(&self.status)
        };
        let url = if self.url.is_empty() {
            format!("{}/auction/{id}/bidgallery/", site.base_url())
        } else {
            self.url
        };
        Some(Auction {
            id,
            title: clean_text(&self.title),
            status,
            item_count: self.item_count,
            starts_at: self.starts.filter(|&t| t > 0),
            ends_at: self.ends.filter(|&t| t > 0),
            last_item_closes_at: self.last_item_closes.filter(|&t| t > 0),
            address: clean_text(&self.address),
            city: clean_text(&self.city),
            state: clean_text(&self.state_abbreviation).to_ascii_uppercase(),
            zip: clean_text(&self.zip),
            affiliate_id: self.affiliate_id,
            affiliate_name: clean_text(&self.aff_company_name),
            url,
            slug: self.auction_id_slug,
            thumb_url: (!self.main_thumb_url.trim().is_empty()).then_some(self.main_thumb_url),
            completed: self.completed,
        })
    }
}

#[derive(Debug, Deserialize)]
struct RawItemsResponse {
    #[serde(default, deserialize_with = "de_u32")]
    total: u32,
    #[serde(default, deserialize_with = "de_u32")]
    page: u32,
    #[serde(default, deserialize_with = "de_u32")]
    total_pages: u32,
    #[serde(default)]
    items: Vec<RawItem>,
}

#[derive(Debug, Deserialize)]
struct RawImage {
    #[serde(default, deserialize_with = "de_string")]
    image_url: String,
    #[serde(default, deserialize_with = "de_string")]
    thumb_url: String,
}

#[derive(Debug, Deserialize)]
struct RawItem {
    #[serde(default, deserialize_with = "de_opt_u64")]
    id: Option<u64>,
    #[serde(default, deserialize_with = "de_opt_u64")]
    auction_id: Option<u64>,
    #[serde(default, deserialize_with = "de_string")]
    lot_number: String,
    #[serde(default, deserialize_with = "de_string")]
    title: String,
    #[serde(default, deserialize_with = "de_string")]
    description: String,
    #[serde(default, deserialize_with = "de_string")]
    extra_info: String,
    #[serde(default, deserialize_with = "de_u32")]
    quantity: u32,
    #[serde(default, deserialize_with = "de_opt_u64")]
    category_id: Option<u64>,
    #[serde(default, deserialize_with = "de_string")]
    category_name: String,
    #[serde(default, deserialize_with = "de_f64")]
    current_bid: f64,
    #[serde(default, deserialize_with = "de_f64")]
    minimum_bid: f64,
    #[serde(default, deserialize_with = "de_f64")]
    starting_bid: f64,
    #[serde(default, deserialize_with = "de_f64")]
    buy_now: f64,
    #[serde(default, deserialize_with = "de_u32")]
    bid_count: u32,
    #[serde(default, deserialize_with = "de_f64")]
    buyer_premium: f64,
    #[serde(default, deserialize_with = "de_f64")]
    convenience_fee: f64,
    #[serde(default, deserialize_with = "de_bool_loose")]
    has_reserve: bool,
    #[serde(default, deserialize_with = "de_bool_loose")]
    reserve_met: bool,
    #[serde(default, deserialize_with = "de_bool_loose")]
    bidding_extended: bool,
    #[serde(default, deserialize_with = "de_opt_i64")]
    start_time: Option<i64>,
    #[serde(default, deserialize_with = "de_opt_i64")]
    end_time: Option<i64>,
    #[serde(default, deserialize_with = "de_opt_i64")]
    timezone: Option<i64>,
    #[serde(default, deserialize_with = "de_opt_i64")]
    time_offset: Option<i64>,
    #[serde(default, deserialize_with = "de_string")]
    display_end_time: String,
    #[serde(default, deserialize_with = "de_string")]
    auction_title: String,
    #[serde(default, deserialize_with = "de_string")]
    item_address: String,
    #[serde(default, deserialize_with = "de_string")]
    mapping_city: String,
    #[serde(default, deserialize_with = "de_string")]
    state: String,
    #[serde(default, deserialize_with = "de_string")]
    mapping_zip: String,
    #[serde(default, deserialize_with = "de_string")]
    item_url: String,
    #[serde(default, deserialize_with = "de_string")]
    thumb_url: String,
    #[serde(default)]
    images: Vec<RawImage>,
}

impl RawItem {
    fn into_listing(self, site: Site) -> Option<Listing> {
        let id = self.id.filter(|&id| id > 0)?;
        let auction_id = self.auction_id.unwrap_or(0);
        let url = if self.item_url.is_empty() {
            format!("{}/auction/{auction_id}/item/{id}/", site.base_url())
        } else {
            self.item_url
        };
        let images: Vec<String> = self
            .images
            .into_iter()
            .filter_map(|img| {
                if !img.image_url.trim().is_empty() {
                    Some(img.image_url)
                } else if !img.thumb_url.trim().is_empty() {
                    Some(img.thumb_url)
                } else {
                    None
                }
            })
            .collect();

        Some(Listing {
            id,
            auction_id,
            lot_number: clean_text(&self.lot_number),
            title: clean_text(&self.title),
            description: lot_description(site, &self.description, &self.extra_info),
            quantity: self.quantity.max(1),
            category_id: self.category_id.filter(|&c| c > 0),
            category_name: clean_text(&self.category_name),
            current_bid: self.current_bid,
            minimum_bid: self.minimum_bid,
            starting_bid: self.starting_bid,
            buy_now: (self.buy_now > 0.0).then_some(self.buy_now),
            bid_count: self.bid_count,
            buyer_premium_pct: self.buyer_premium,
            tax_rate_pct: stated_tax_rate(&self.description).unwrap_or(0.0),
            convenience_fee: self.convenience_fee,
            has_reserve: self.has_reserve,
            reserve_met: self.reserve_met,
            bidding_extended: self.bidding_extended,
            start_time: adjust_item_ts(self.start_time, self.timezone.or(self.time_offset)),
            end_time: adjust_item_ts(self.end_time, self.timezone.or(self.time_offset)),
            display_end_time: clean_text(&self.display_end_time),
            auction_title: clean_text(&self.auction_title),
            affiliate_name: String::new(),
            address: clean_text(&self.item_address),
            city: clean_text(&self.mapping_city),
            state: clean_text(&self.state).to_ascii_uppercase(),
            zip: clean_text(&self.mapping_zip),
            url,
            thumb_url: (!self.thumb_url.trim().is_empty()).then_some(self.thumb_url),
            images,
            retail_price: None,
            condition: Condition::Unknown,
            all_in_cost: 0.0,
            next_bid_all_in: 0.0,
            retail_discount_pct: None,
            est_gross_spread: None,
        })
    }
}

#[derive(Debug, Deserialize)]
struct RawBidHistoryEntry {
    #[serde(default, deserialize_with = "de_string")]
    user_name: String,
    #[serde(default, deserialize_with = "de_f64")]
    bid: f64,
    #[serde(default, deserialize_with = "de_string")]
    bid_time: String,
}

#[derive(Debug, Deserialize)]
struct RawItemDetail {
    #[serde(default, deserialize_with = "de_opt_u64")]
    id: Option<u64>,
    #[serde(default, deserialize_with = "de_opt_u64")]
    auction_id: Option<u64>,
    #[serde(default, deserialize_with = "de_string")]
    lot_number: String,
    #[serde(default, deserialize_with = "de_string")]
    title: String,
    #[serde(default, deserialize_with = "de_string")]
    item_description: String,
    #[serde(default, deserialize_with = "de_string")]
    extra_info: String,
    #[serde(default, deserialize_with = "de_string")]
    auction_title: String,
    #[serde(default, deserialize_with = "de_string")]
    category_name: String,
    #[serde(default, deserialize_with = "de_f64")]
    current_bid: f64,
    #[serde(default, deserialize_with = "de_f64")]
    minimum_bid: f64,
    #[serde(default, deserialize_with = "de_f64")]
    starting_bid: f64,
    #[serde(default, deserialize_with = "de_f64")]
    buy_now: f64,
    #[serde(default, deserialize_with = "de_u32")]
    bid_count: u32,
    #[serde(default, deserialize_with = "de_f64")]
    buyer_premium: f64,
    #[serde(default, deserialize_with = "de_f64")]
    tax_rate: f64,
    #[serde(default, deserialize_with = "de_f64")]
    tax: f64,
    #[serde(default, deserialize_with = "de_f64")]
    convenience_fee: f64,
    #[serde(default, deserialize_with = "de_u32")]
    quantity: u32,
    #[serde(default, deserialize_with = "de_u32")]
    viewed: u32,
    #[serde(default, deserialize_with = "de_string")]
    highbidder_username: String,
    #[serde(default, deserialize_with = "de_bool_loose")]
    has_reserve: bool,
    #[serde(default, deserialize_with = "de_bool_loose")]
    reserve_met: bool,
    #[serde(default, deserialize_with = "de_string")]
    bidding_status: String,
    #[serde(default, deserialize_with = "de_opt_i64")]
    end_time_unix: Option<i64>,
    #[serde(default, deserialize_with = "de_opt_i64")]
    end_time: Option<i64>,
    #[serde(default, deserialize_with = "de_opt_i64")]
    timezone: Option<i64>,
    #[serde(default, deserialize_with = "de_opt_i64")]
    time_offset: Option<i64>,
    #[serde(default, deserialize_with = "de_string")]
    end_time_display: String,
    #[serde(default, deserialize_with = "de_string")]
    mapping_address: String,
    #[serde(default, deserialize_with = "de_string")]
    mapping_city: String,
    #[serde(default, deserialize_with = "de_string")]
    state_abbreviation: String,
    #[serde(default, deserialize_with = "de_string")]
    mapping_zip: String,
    #[serde(default, deserialize_with = "de_string")]
    shipping_from_zip: String,
    #[serde(default, deserialize_with = "de_string")]
    payment_happens: String,
    #[serde(default, deserialize_with = "de_string")]
    removal_happens: String,
    #[serde(default, deserialize_with = "de_string")]
    disclaimers: String,
    #[serde(default, deserialize_with = "de_string")]
    url: String,
    #[serde(default)]
    images: Vec<RawImage>,
    #[serde(default)]
    bid_history: Vec<RawBidHistoryEntry>,
}

impl RawItemDetail {
    fn into_detail(self, site: Site, request_url: &str) -> Result<ListingDetail> {
        let Some(id) = self.id.filter(|&id| id > 0) else {
            return Err(AuctionError::InvalidResponse {
                url: request_url.to_string(),
                message: "missing or invalid item id".to_string(),
            });
        };
        let auction_id = self.auction_id.unwrap_or(0);
        let tax_rate_pct = if self.tax_rate > 0.0 {
            self.tax_rate
        } else {
            self.tax
        };
        let url = if self.url.is_empty() {
            format!("{}/auction/{auction_id}/item/{id}/", site.base_url())
        } else {
            self.url
        };
        let images = self
            .images
            .into_iter()
            .filter_map(|i| {
                if !i.image_url.trim().is_empty() {
                    Some(i.image_url)
                } else if !i.thumb_url.trim().is_empty() {
                    Some(i.thumb_url)
                } else {
                    None
                }
            })
            .collect();
        let bid_history = self
            .bid_history
            .into_iter()
            .map(|b| BidHistoryEntry {
                bidder: clean_text(&b.user_name),
                amount: b.bid,
                time: clean_text(&b.bid_time),
            })
            .collect();

        Ok(ListingDetail {
            id,
            auction_id,
            lot_number: clean_text(&self.lot_number),
            title: clean_text(&self.title),
            description: lot_description(site, &self.item_description, &self.extra_info),
            auction_title: clean_text(&self.auction_title),
            category_name: clean_text(&self.category_name),
            current_bid: self.current_bid,
            minimum_bid: self.minimum_bid,
            starting_bid: self.starting_bid,
            buy_now: (self.buy_now > 0.0).then_some(self.buy_now),
            bid_count: self.bid_count,
            buyer_premium_pct: self.buyer_premium,
            tax_rate_pct,
            convenience_fee: self.convenience_fee,
            quantity: self.quantity.max(1),
            viewed: self.viewed,
            high_bidder: clean_text(&self.highbidder_username),
            has_reserve: self.has_reserve,
            reserve_met: self.reserve_met,
            bidding_status: clean_text(&self.bidding_status),
            end_time: adjust_item_ts(
                self.end_time_unix.or(self.end_time),
                self.time_offset.or(self.timezone),
            ),
            end_time_display: clean_text(&self.end_time_display),
            address: clean_text(&self.mapping_address),
            city: clean_text(&self.mapping_city),
            state: clean_text(&self.state_abbreviation).to_ascii_uppercase(),
            zip: clean_text(&self.mapping_zip),
            shipping_from_zip: clean_text(&self.shipping_from_zip),
            payment_info: clean_text(&self.payment_happens),
            removal_info: clean_text(&self.removal_happens),
            disclaimers: clean_text(&self.disclaimers),
            url,
            images,
            bid_history,
            retail_price: None,
            condition: Condition::Unknown,
            all_in_cost: 0.0,
            next_bid_all_in: 0.0,
            retail_discount_pct: None,
            est_gross_spread: None,
        })
    }
}

#[derive(Debug, Deserialize)]
struct RawCategory {
    #[serde(default, deserialize_with = "de_opt_u64")]
    id: Option<u64>,
    #[serde(default, deserialize_with = "de_string")]
    name: String,
    #[serde(default, deserialize_with = "de_opt_u64")]
    parent_id: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct RawAffiliatesResponse {
    #[serde(default)]
    data: Vec<RawAffiliate>,
}

#[derive(Debug, Deserialize)]
struct RawAffiliate {
    #[serde(default, deserialize_with = "de_string")]
    fullname: String,
    #[serde(default, deserialize_with = "de_string")]
    company_name: String,
    #[serde(default, deserialize_with = "de_string")]
    landing_page_slug: String,
    #[serde(default, deserialize_with = "de_string")]
    aff_city: String,
    #[serde(default, deserialize_with = "de_string")]
    aff_state: String,
    #[serde(default, deserialize_with = "de_string")]
    aff_zip: String,
    #[serde(default, deserialize_with = "de_string")]
    aff_address: String,
    #[serde(default, deserialize_with = "de_string")]
    aff_phone: String,
    #[serde(default, deserialize_with = "de_string")]
    aff_email: String,
}

fn adjust_item_ts(ts: Option<i64>, tz_offset: Option<i64>) -> Option<i64> {
    let raw = ts.filter(|&t| t > 0)?;

    Some(raw - tz_offset.unwrap_or(0))
}

fn stated_tax_rate(raw_description: &str) -> Option<f64> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"(?i)([0-9]+(?:\.[0-9]+)?)\s*(?:</span>)?\s*%\s*Sales Tax")
            .expect("valid sales tax regex")
    });
    re.captures_iter(raw_description)
        .last()
        .and_then(|caps| caps[1].parse().ok())
}

fn lot_description(site: Site, raw_description: &str, raw_extra_info: &str) -> String {
    let description = clean_text(raw_description);
    if site == Site::Bidrl {
        return description;
    }

    static SALE_TERMS: OnceLock<Regex> = OnceLock::new();
    let sale_terms = SALE_TERMS.get_or_init(|| {
        Regex::new(
            r"(?i)\b(?:Item Condition(?: Details)?|Buyer['’]s Premium|Shipping|Notes|Sales Tax)\s*:|\bNotice of Reserves\b",
        )
        .expect("valid sale terms regex")
    });
    let (seller_text, terms) = match sale_terms.find(&description) {
        Some(found) => description.split_at(found.start()),
        None => (description.as_str(), ""),
    };

    let guarantee_source = format!("{} {terms}", clean_text(raw_extra_info));
    [
        guarantee_label(&guarantee_source).unwrap_or(""),
        seller_text.trim(),
    ]
    .into_iter()
    .filter(|part| !part.is_empty())
    .collect::<Vec<_>>()
    .join(". ")
}

fn guarantee_label(text: &str) -> Option<&'static str> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?P<as_is>\bas[- ]is\b)|(?P<day>\b24[- ]hour guarante)|(?P<two_day>\b2[- ]day guarantee)|(?P<premise>\bon premise guarantee)",
        )
        .expect("valid guarantee regex")
    });
    let caps = re.captures(text)?;
    [
        ("as_is", "AS-IS"),
        ("day", "24 Hour Guarantee"),
        ("two_day", "2 Day Guarantee"),
        ("premise", "On Premise Guarantee"),
    ]
    .into_iter()
    .find_map(|(group, label)| caps.name(group).map(|_| label))
}

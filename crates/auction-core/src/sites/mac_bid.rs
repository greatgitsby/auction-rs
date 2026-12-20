use crate::de::{de_bool_loose, de_f64, de_opt_i64, de_opt_u64, de_string, de_u32};
use crate::error::{AuctionError, Result};
use crate::http::{ClientConfig, HttpClient};
use crate::model::{
    Affiliate, Auction, AuctionStatus, BidHistoryEntry, Category, Condition, Listing,
    ListingDetail, ShowClosed,
};
use crate::site::Site;
use crate::source::{AuctionSource, RemoteSearchResult};
use crate::text::clean_text;
use chrono::{NaiveDateTime, TimeZone};
use chrono_tz::America::{New_York, Phoenix};
use chrono_tz::Tz;
use futures::stream::{self, StreamExt, TryStreamExt};
use serde::Deserialize;
use std::collections::HashSet;
use std::sync::Arc;
use tokio::sync::OnceCell;

const SEARCH_BASE_URL: &str = "https://search.mac.bid";
const SEARCH_PATH: &str = "/collections/prod_macdiscount_alias/documents/search";
const SEARCH_PAGE_SIZE: u32 = 250;
const AUCTIONS_PAGE_SIZE: u32 = 1000;
const BUYER_PREMIUM_PCT: f64 = 15.0;
const LOT_FEE: f64 = 3.0;
const OPENING_BID: f64 = 1.0;

#[derive(Debug, Clone)]
pub struct MacBidClient {
    api: HttpClient,
    search: HttpClient,
    buildings: Arc<OnceCell<Vec<RawBuilding>>>,
}

impl MacBidClient {
    pub fn new(config: ClientConfig) -> Self {
        let mut search_config = config.clone();
        if config.base_url == Site::MacBid.base_url() {
            search_config.base_url = SEARCH_BASE_URL.to_string();
        }
        Self {
            api: HttpClient::new(config),
            search: HttpClient::new(search_config),
            buildings: Arc::new(OnceCell::new()),
        }
    }

    async fn buildings(&self) -> Result<&[RawBuilding]> {
        self.buildings
            .get_or_try_init(|| self.api.get_json("/buildings"))
            .await
            .map(Vec::as_slice)
    }

    async fn auctions_page(&self, page: u32) -> Result<RawAuctionsPage> {
        self.api
            .get_json_query(
                "/auctionsummary",
                &[
                    ("pg", page.to_string()),
                    ("ppg", AUCTIONS_PAGE_SIZE.to_string()),
                ],
            )
            .await
    }

    async fn search_page(
        &self,
        query: &str,
        filter: String,
        page: u32,
        per_page: u32,
    ) -> Result<RawSearchPage> {
        let mut params = vec![
            ("q", query.to_string()),
            ("query_by", "product_name,description".to_string()),
            ("filter_by", filter),
            ("exclude_fields", "embedding".to_string()),
            ("page", page.to_string()),
            ("per_page", per_page.to_string()),
        ];
        if query == "*" {
            params.push(("sort_by", "lot_id:asc".to_string()));
        }
        self.search.get_json_query(SEARCH_PATH, &params).await
    }
}

impl AuctionSource for MacBidClient {
    async fn list_auctions(&self, past_sales: bool) -> Result<Vec<Auction>> {
        if past_sales {
            return Err(closed_lots_unsupported());
        }
        let buildings = self.buildings().await?;
        let first = self.auctions_page(1).await?;
        let total_pages = first.pagination.total.div_ceil(AUCTIONS_PAGE_SIZE).max(1);
        let rest: Vec<RawAuctionsPage> = stream::iter(2..=total_pages)
            .map(|page| self.auctions_page(page))
            .buffered(self.api.config().page_concurrency)
            .try_collect()
            .await?;
        Ok(std::iter::once(first)
            .chain(rest)
            .flat_map(|page| page.data)
            .filter_map(|raw| raw.into_auction(buildings))
            .collect())
    }

    async fn list_auction_items(
        &self,
        auction_id: u64,
        show_closed: ShowClosed,
    ) -> Result<Vec<Listing>> {
        if show_closed == ShowClosed::Closed {
            return Err(closed_lots_unsupported());
        }
        let buildings = self.buildings().await?;
        let auction: RawAuction = self
            .api
            .get_json_query(
                &format!("/auctions/{auction_id}"),
                &[("pg", "1".to_string()), ("ppg", "1".to_string())],
            )
            .await?;
        let filter = format!("auction_id:={auction_id} && is_open:=1");
        let first = self
            .search_page("*", filter.clone(), 1, SEARCH_PAGE_SIZE)
            .await?;
        let total_pages = first.found.div_ceil(SEARCH_PAGE_SIZE).max(1);
        let rest: Vec<RawSearchPage> = stream::iter(2..=total_pages)
            .map(|page| self.search_page("*", filter.clone(), page, SEARCH_PAGE_SIZE))
            .buffered(self.search.config().page_concurrency)
            .try_collect()
            .await?;
        let mut seen = HashSet::new();
        Ok(std::iter::once(first)
            .chain(rest)
            .flat_map(|page| page.hits)
            .filter_map(|hit| hit.document.into_listing(buildings, auction.fees()))
            .filter(|listing| seen.insert(listing.id))
            .collect())
    }

    async fn search_items_remote(
        &self,
        keyword: &str,
        page: u32,
        per_page: u32,
    ) -> Result<RemoteSearchResult> {
        let buildings = self.buildings().await?;
        let per_page = per_page.clamp(1, SEARCH_PAGE_SIZE);
        let resp = self
            .search_page(keyword, "is_open:=1".to_string(), page.max(1), per_page)
            .await?;
        Ok(RemoteSearchResult {
            total: resp.found,
            page: page.max(1),
            total_pages: resp.found.div_ceil(per_page).max(1),
            items: resp
                .hits
                .into_iter()
                .filter_map(|hit| hit.document.into_listing(buildings, Fees::default()))
                .collect(),
        })
    }

    async fn get_item_detail(&self, item_id: u64, _auction_id: u64) -> Result<ListingDetail> {
        let lot_path = format!("/lot/{item_id}");
        let history_path = format!("/auctions/lot/{item_id}/bid-history");
        let (buildings, lot, history) = futures::try_join!(
            self.buildings(),
            self.api.get_json::<RawLot>(&lot_path),
            self.api.get_json::<RawBidHistory>(&history_path),
        )?;
        lot.into_detail(buildings, history.bids)
            .ok_or_else(|| AuctionError::InvalidResponse {
                url: self.api.url(&lot_path),
                message: "missing or invalid lot id".to_string(),
            })
    }

    async fn list_categories(&self) -> Result<Vec<Category>> {
        Err(AuctionError::Unsupported {
            site: Site::MacBid.name(),
            reason: "no category index; filter by name with listings -c <TEXT>",
        })
    }

    async fn list_affiliates(&self) -> Result<Vec<Affiliate>> {
        Ok(self
            .buildings()
            .await?
            .iter()
            .map(|building| Affiliate {
                company_name: clean_text(&building.name),
                slug: building.code.clone(),
                city: building.city(),
                state: building.state_abbr.clone(),
                zip: building.zip_code.clone(),
                address: clean_text(&building.address),
                phone: String::new(),
                email: String::new(),
            })
            .collect())
    }
}

fn closed_lots_unsupported() -> AuctionError {
    AuctionError::Unsupported {
        site: Site::MacBid.name(),
        reason: "closed auctions cannot be scanned; use item <LOT_ID> for a single closed lot",
    }
}

#[derive(Debug, Clone, Copy)]
struct Fees {
    premium_pct: f64,
    lot_fee: f64,
}

impl Default for Fees {
    fn default() -> Self {
        Self {
            premium_pct: BUYER_PREMIUM_PCT,
            lot_fee: LOT_FEE,
        }
    }
}

#[derive(Debug, Deserialize)]
struct RawBuilding {
    #[serde(default, deserialize_with = "de_opt_u64")]
    id: Option<u64>,
    #[serde(default, deserialize_with = "de_string")]
    name: String,
    #[serde(default, deserialize_with = "de_string")]
    code: String,
    #[serde(default, deserialize_with = "de_string")]
    address: String,
    #[serde(default, deserialize_with = "de_string")]
    city_state: String,
    #[serde(default, deserialize_with = "de_string")]
    state_abbr: String,
    #[serde(default, deserialize_with = "de_string")]
    zip_code: String,
    #[serde(default, deserialize_with = "de_f64")]
    sales_tax: f64,
}

impl RawBuilding {
    fn city(&self) -> String {
        clean_text(self.city_state.split(',').next().unwrap_or(""))
    }

    fn tax_rate_pct(&self) -> f64 {
        (self.sales_tax * 100_000.0).round() / 1000.0
    }
}

#[derive(Debug, Deserialize)]
struct RawPagination {
    #[serde(default, deserialize_with = "de_u32")]
    total: u32,
}

#[derive(Debug, Deserialize)]
struct RawAuctionsPage {
    data: Vec<RawAuction>,
    pagination: RawPagination,
}

#[derive(Debug, Deserialize)]
struct RawAuction {
    #[serde(default, deserialize_with = "de_opt_u64")]
    id: Option<u64>,
    #[serde(default, deserialize_with = "de_string")]
    auction_number: String,
    #[serde(default, deserialize_with = "de_string")]
    title: String,
    #[serde(default, deserialize_with = "de_string")]
    opening_date: String,
    #[serde(default, deserialize_with = "de_string")]
    closing_date: String,
    #[serde(default, deserialize_with = "de_bool_loose")]
    is_open: bool,
    #[serde(default, deserialize_with = "de_u32")]
    total_lots: u32,
    #[serde(default)]
    lot_fee_override: Option<f64>,
    #[serde(default)]
    buyers_premium_override: Option<f64>,
    #[serde(default, deserialize_with = "de_string")]
    location_name: String,
    #[serde(default, deserialize_with = "de_opt_u64")]
    building_id: Option<u64>,
}

impl RawAuction {
    fn fees(&self) -> Fees {
        let defaults = Fees::default();
        Fees {
            premium_pct: self
                .buyers_premium_override
                .map_or(defaults.premium_pct, |rate| {
                    if rate < 1.0 { rate * 100.0 } else { rate }
                }),
            lot_fee: self.lot_fee_override.unwrap_or(defaults.lot_fee),
        }
    }

    fn into_auction(self, buildings: &[RawBuilding]) -> Option<Auction> {
        let id = self.id?;
        let building = buildings
            .iter()
            .find(|b| b.id.is_some() && b.id == self.building_id);
        let title = match clean_text(&self.title) {
            title if title.is_empty() => format!("{} {}", self.location_name, self.auction_number),
            title => title,
        };
        Some(Auction {
            id,
            title,
            status: if self.is_open {
                AuctionStatus::Open
            } else {
                AuctionStatus::Closed
            },
            item_count: self.total_lots,
            starts_at: eastern_wall_clock_ts(&self.opening_date),
            ends_at: eastern_wall_clock_ts(&self.closing_date),
            last_item_closes_at: None,
            address: building.map(|b| clean_text(&b.address)).unwrap_or_default(),
            city: building.map(RawBuilding::city).unwrap_or_default(),
            state: building.map(|b| b.state_abbr.clone()).unwrap_or_default(),
            zip: building.map(|b| b.zip_code.clone()).unwrap_or_default(),
            affiliate_id: self.building_id,
            affiliate_name: building.map_or(self.location_name, |b| clean_text(&b.name)),
            url: format!("https://www.mac.bid/auction/{id}"),
            slug: self.auction_number,
            thumb_url: None,
            completed: !self.is_open,
        })
    }
}

#[derive(Debug, Deserialize)]
struct RawSearchPage {
    found: u32,
    hits: Vec<RawHit>,
}

#[derive(Debug, Deserialize)]
struct RawHit {
    document: RawLotDocument,
}

#[derive(Debug, Deserialize)]
struct RawLotDocument {
    #[serde(default, deserialize_with = "de_opt_u64")]
    lot_id: Option<u64>,
    #[serde(default, deserialize_with = "de_opt_u64")]
    auction_id: Option<u64>,
    #[serde(default, deserialize_with = "de_string")]
    auction_location: String,
    #[serde(default, deserialize_with = "de_string")]
    auction_number: String,
    #[serde(default, deserialize_with = "de_string")]
    lot_number: String,
    #[serde(default, deserialize_with = "de_string")]
    product_name: String,
    #[serde(default, deserialize_with = "de_string")]
    description: String,
    #[serde(default, deserialize_with = "de_string")]
    category: String,
    #[serde(default, deserialize_with = "de_string")]
    condition: String,
    #[serde(default, deserialize_with = "de_bool_loose")]
    is_partial: bool,
    #[serde(default, deserialize_with = "de_f64")]
    current_bid: f64,
    #[serde(default, deserialize_with = "de_u32")]
    total_bids: u32,
    #[serde(default, deserialize_with = "de_f64")]
    instant_win_price: f64,
    #[serde(default, deserialize_with = "de_f64")]
    retail_price: f64,
    #[serde(default, deserialize_with = "de_opt_i64")]
    expected_closing_utc: Option<i64>,
    #[serde(default, deserialize_with = "de_string")]
    us_state: String,
    #[serde(default, deserialize_with = "de_string")]
    image_url: String,
    #[serde(default)]
    images: Vec<String>,
}

impl RawLotDocument {
    fn into_listing(self, buildings: &[RawBuilding], fees: Fees) -> Option<Listing> {
        let id = self.lot_id?;
        let auction_id = self.auction_id?;
        let building = buildings.iter().find(|b| b.name == self.auction_location);
        Some(Listing {
            id,
            auction_id,
            lot_number: self.lot_number,
            title: clean_text(&self.product_name),
            description: clean_text(&self.description),
            quantity: 1,
            category_id: None,
            category_name: clean_text(&self.category),
            current_bid: self.current_bid,
            minimum_bid: minimum_next_bid(self.current_bid),
            starting_bid: OPENING_BID,
            buy_now: (self.instant_win_price > 0.0).then_some(self.instant_win_price),
            bid_count: self.total_bids,
            buyer_premium_pct: fees.premium_pct,
            tax_rate_pct: building.map_or(0.0, RawBuilding::tax_rate_pct),
            convenience_fee: fees.lot_fee,
            has_reserve: false,
            reserve_met: false,
            bidding_extended: false,
            start_time: None,
            end_time: self.expected_closing_utc.filter(|&t| t > 0),
            display_end_time: String::new(),
            auction_title: format!("{} {}", self.auction_location, self.auction_number),
            affiliate_name: self.auction_location,
            address: building.map(|b| clean_text(&b.address)).unwrap_or_default(),
            city: building.map(RawBuilding::city).unwrap_or_default(),
            state: self.us_state,
            zip: building.map(|b| b.zip_code.clone()).unwrap_or_default(),
            url: lot_url(auction_id, id),
            thumb_url: (!self.image_url.is_empty()).then_some(self.image_url),
            images: self.images,
            retail_price: (self.retail_price > 0.0).then_some(self.retail_price),
            condition: stated_condition(&self.condition, self.is_partial),
            all_in_cost: 0.0,
            next_bid_all_in: 0.0,
            retail_discount_pct: None,
            est_gross_spread: None,
        })
    }
}

#[derive(Debug, Deserialize)]
struct RawLotImage {
    #[serde(default, deserialize_with = "de_string")]
    image_url: String,
}

#[derive(Debug, Deserialize)]
struct RawLot {
    #[serde(default, deserialize_with = "de_opt_u64")]
    id: Option<u64>,
    auction: RawAuction,
    #[serde(default, deserialize_with = "de_string")]
    lot_number: String,
    #[serde(default, deserialize_with = "de_string")]
    product_name: String,
    #[serde(default, deserialize_with = "de_string")]
    description: String,
    #[serde(default, deserialize_with = "de_string")]
    category_name: String,
    #[serde(default, deserialize_with = "de_string")]
    condition_name: String,
    #[serde(default, deserialize_with = "de_bool_loose")]
    is_partial: bool,
    #[serde(default, deserialize_with = "de_bool_loose")]
    is_open: bool,
    #[serde(default, deserialize_with = "de_string")]
    lot_status: String,
    #[serde(default, deserialize_with = "de_u32")]
    qty: u32,
    #[serde(default, deserialize_with = "de_u32")]
    total_bids: u32,
    #[serde(default, deserialize_with = "de_f64")]
    winning_bid_amount: f64,
    #[serde(default, deserialize_with = "de_f64")]
    instant_win_price: f64,
    #[serde(default, deserialize_with = "de_f64")]
    retail_price: f64,
    #[serde(default, deserialize_with = "de_string")]
    expected_close_date: String,
    #[serde(default, deserialize_with = "de_string")]
    pickup_deadline: String,
    #[serde(default)]
    images: Vec<RawLotImage>,
}

#[derive(Debug, Deserialize)]
struct RawBidHistory {
    #[serde(default)]
    bids: Vec<RawBid>,
}

#[derive(Debug, Deserialize)]
struct RawBid {
    #[serde(default, rename = "anonId", deserialize_with = "de_string")]
    bidder: String,
    #[serde(default, rename = "displayedBid", deserialize_with = "de_f64")]
    displayed_bid: f64,
    #[serde(default, deserialize_with = "de_string")]
    bid_time: String,
}

impl RawLot {
    fn into_detail(self, buildings: &[RawBuilding], bids: Vec<RawBid>) -> Option<ListingDetail> {
        let id = self.id.filter(|&id| id > 0)?;
        let auction_id = self.auction.id?;
        let fees = self.auction.fees();
        let building = buildings
            .iter()
            .find(|b| b.id.is_some() && b.id == self.auction.building_id);
        let displayed_bid = bids.iter().map(|b| b.displayed_bid).fold(0.0, f64::max);
        let current_bid = if self.is_open || self.winning_bid_amount <= 0.0 {
            displayed_bid
        } else {
            self.winning_bid_amount
        };
        let end_time = eastern_wall_clock_ts(&self.expected_close_date);
        Some(ListingDetail {
            id,
            auction_id,
            lot_number: self.lot_number,
            title: clean_text(&self.product_name),
            description: clean_text(&self.description),
            auction_title: format!(
                "{} {}",
                self.auction.location_name, self.auction.auction_number
            ),
            category_name: clean_text(&self.category_name),
            current_bid,
            minimum_bid: if self.is_open {
                minimum_next_bid(current_bid)
            } else {
                0.0
            },
            starting_bid: OPENING_BID,
            buy_now: (self.instant_win_price > 0.0).then_some(self.instant_win_price),
            bid_count: self.total_bids,
            buyer_premium_pct: fees.premium_pct,
            tax_rate_pct: building.map_or(0.0, RawBuilding::tax_rate_pct),
            convenience_fee: fees.lot_fee,
            quantity: self.qty.max(1),
            viewed: 0,
            high_bidder: bids.first().map(|b| b.bidder.clone()).unwrap_or_default(),
            has_reserve: false,
            reserve_met: false,
            bidding_status: self.lot_status,
            end_time,
            end_time_display: end_time
                .and_then(|ts| display_zone(building).timestamp_opt(ts, 0).single())
                .map(|dt| dt.format("%a, %b %-d, %Y %-I:%M %p %Z").to_string())
                .unwrap_or_default(),
            address: building.map(|b| clean_text(&b.address)).unwrap_or_default(),
            city: building.map(RawBuilding::city).unwrap_or_default(),
            state: building.map(|b| b.state_abbr.clone()).unwrap_or_default(),
            zip: building.map(|b| b.zip_code.clone()).unwrap_or_default(),
            shipping_from_zip: String::new(),
            payment_info: String::new(),
            removal_info: match self.pickup_deadline.get(..10) {
                Some(date) => format!("Pick up by {date}"),
                None => String::new(),
            },
            disclaimers: String::new(),
            url: lot_url(auction_id, id),
            images: self.images.into_iter().map(|i| i.image_url).collect(),
            bid_history: bids
                .into_iter()
                .map(|b| BidHistoryEntry {
                    bidder: b.bidder,
                    amount: b.displayed_bid,
                    time: b.bid_time,
                })
                .collect(),
            retail_price: (self.retail_price > 0.0).then_some(self.retail_price),
            condition: stated_condition(&self.condition_name, self.is_partial),
            all_in_cost: 0.0,
            next_bid_all_in: 0.0,
            retail_discount_pct: None,
            est_gross_spread: None,
        })
    }
}

fn lot_url(auction_id: u64, lot_id: u64) -> String {
    format!("https://www.mac.bid/auction/{auction_id}/lot/{lot_id}")
}

fn display_zone(building: Option<&RawBuilding>) -> Tz {
    match building.map(|b| b.state_abbr.as_str()) {
        Some("AZ") => Phoenix,
        _ => New_York,
    }
}

fn minimum_next_bid(current_bid: f64) -> f64 {
    current_bid.max(0.0) + 1.0
}

fn stated_condition(raw: &str, is_partial: bool) -> Condition {
    match raw.trim().to_ascii_uppercase().as_str() {
        "DAMAGED" => Condition::Damaged,
        _ if is_partial => Condition::PartsOrMissing,
        "NEW" => Condition::New,
        "LIKE NEW" => Condition::LikeNew,
        "OPEN BOX" => Condition::OpenBox,
        _ => Condition::Unknown,
    }
}

fn eastern_wall_clock_ts(raw: &str) -> Option<i64> {
    let wall_clock = NaiveDateTime::parse_from_str(raw.get(..19)?, "%Y-%m-%dT%H:%M:%S").ok()?;
    New_York
        .from_local_datetime(&wall_clock)
        .earliest()
        .map(|dt| dt.timestamp())
}

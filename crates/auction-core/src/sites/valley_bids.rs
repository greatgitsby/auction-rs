use crate::de::de_string;
use crate::error::{AuctionError, Result};
use crate::http::{ClientConfig, HttpClient};
use crate::model::{
    Affiliate, Auction, AuctionStatus, Category, Condition, Listing, ListingDetail, ShowClosed,
};
use crate::site::{Site, uuid_prefix_id};
use crate::source::{AuctionSource, RemoteSearchResult};
use crate::text::clean_text;
use chrono::DateTime;
use futures::stream::{self, StreamExt, TryStreamExt};
use regex::Regex;
use serde::Deserialize;
use std::collections::BTreeSet;
use std::sync::OnceLock;

const AUCTION_ID: u64 = 1;
const AUCTION_TITLE: &str = "Valley Bids Phoenix";
const BUYER_PREMIUM_PCT: f64 = 15.0;
const PHOENIX_TAX_PCT: f64 = 9.1;
const ADDRESS: &str = "7150 W Roosevelt St, Suite D-135";

#[derive(Debug, Clone)]
pub struct ValleyBidsClient {
    http: HttpClient,
}

impl ValleyBidsClient {
    pub fn new(config: ClientConfig) -> Self {
        Self {
            http: HttpClient::new(config),
        }
    }

    async fn item_uuids(&self) -> Result<Vec<String>> {
        let index = self.http.get_text("/sitemap.xml").await?;
        let sitemap_paths = capture_all(sitemap_path_regex(), &index);
        if sitemap_paths.is_empty() {
            return Err(AuctionError::InvalidResponse {
                url: self.http.url("/sitemap.xml"),
                message: "no sitemaps listed".to_string(),
            });
        }
        let sitemaps: Vec<String> = stream::iter(sitemap_paths)
            .map(|path| async move { self.http.get_text(&path).await })
            .buffered(self.http.config().page_concurrency)
            .try_collect()
            .await?;
        let uuids: BTreeSet<String> = sitemaps
            .iter()
            .flat_map(|xml| capture_all(item_uuid_regex(), xml))
            .collect();
        Ok(uuids.into_iter().collect())
    }

    async fn item_page(&self, uuid: &str) -> Result<ItemPage> {
        let path = format!("/items/{uuid}");
        let html = self.http.get_text(&path).await?;
        ItemPage::parse(uuid, &html).ok_or_else(|| AuctionError::InvalidResponse {
            url: self.http.url(&path),
            message: "item page layout not recognized".to_string(),
        })
    }
}

impl AuctionSource for ValleyBidsClient {
    fn supports_remote_search(&self) -> bool {
        false
    }

    async fn list_auctions(&self, past_sales: bool) -> Result<Vec<Auction>> {
        if past_sales {
            return Err(unsupported("closed items are not published"));
        }
        let item_count = self.item_uuids().await?.len() as u32;
        Ok(vec![Auction {
            id: AUCTION_ID,
            title: AUCTION_TITLE.to_string(),
            status: AuctionStatus::Open,
            item_count,
            starts_at: None,
            ends_at: None,
            last_item_closes_at: None,
            address: ADDRESS.to_string(),
            city: "Phoenix".to_string(),
            state: "AZ".to_string(),
            zip: "85043".to_string(),
            affiliate_id: None,
            affiliate_name: Site::ValleyBids.name().to_string(),
            url: format!("{}/auctions", Site::ValleyBids.base_url()),
            slug: String::new(),
            thumb_url: None,
            completed: false,
        }])
    }

    async fn list_auction_items(
        &self,
        auction_id: u64,
        show_closed: ShowClosed,
    ) -> Result<Vec<Listing>> {
        if show_closed == ShowClosed::Closed {
            return Err(unsupported("closed items are not published"));
        }
        if auction_id != AUCTION_ID {
            return Err(unsupported("all items are in auction 1"));
        }
        let uuids = self.item_uuids().await?;
        let pages: Vec<Option<ItemPage>> = stream::iter(uuids)
            .map(|uuid| async move {
                match self.item_page(&uuid).await {
                    Ok(page) => Ok(Some(page)),
                    Err(AuctionError::HttpStatus { status: 404, .. }) => Ok(None),
                    Err(err) => Err(err),
                }
            })
            .buffered(self.http.config().page_concurrency)
            .try_collect()
            .await?;
        Ok(pages
            .into_iter()
            .flatten()
            .map(ItemPage::into_listing)
            .collect())
    }

    async fn search_items_remote(
        &self,
        _keyword: &str,
        _page: u32,
        _per_page: u32,
    ) -> Result<RemoteSearchResult> {
        Err(unsupported("no server-side search; use search --local"))
    }

    async fn get_item_detail(&self, item_id: u64, _auction_id: u64) -> Result<ListingDetail> {
        let uuid = self
            .item_uuids()
            .await?
            .into_iter()
            .find(|uuid| uuid_prefix_id(uuid) == Some(item_id))
            .ok_or_else(|| {
                AuctionError::InvalidReference(format!(
                    "item {item_id} is not listed on {}",
                    Site::ValleyBids.name()
                ))
            })?;
        Ok(self.item_page(&uuid).await?.into_detail())
    }

    async fn list_categories(&self) -> Result<Vec<Category>> {
        Err(unsupported(
            "no category index; filter by name with listings -c <TEXT>",
        ))
    }

    async fn list_affiliates(&self) -> Result<Vec<Affiliate>> {
        Err(unsupported("the site has a single warehouse"))
    }
}

fn unsupported(reason: &'static str) -> AuctionError {
    AuctionError::Unsupported {
        site: Site::ValleyBids.name(),
        reason,
    }
}

#[derive(Debug, Deserialize)]
struct RawProduct {
    #[serde(default, deserialize_with = "de_string")]
    name: String,
    #[serde(default, deserialize_with = "de_string")]
    description: String,
    #[serde(default, deserialize_with = "de_string")]
    category: String,
    #[serde(default, deserialize_with = "de_string")]
    sku: String,
    #[serde(default, deserialize_with = "de_string")]
    image: String,
}

#[derive(Debug)]
struct ItemPage {
    id: u64,
    url: String,
    product: RawProduct,
    condition: Condition,
    end_time: i64,
    end_time_display: String,
    bid_amount: f64,
    bid_count: u32,
}

impl ItemPage {
    fn parse(uuid: &str, html: &str) -> Option<Self> {
        let html = html.replace("<!-- -->", "");
        let product =
            serde_json::from_str(product_regex().captures(&html)?.get(1)?.as_str()).ok()?;
        let close = close_time_regex().captures(&html)?;
        let bid = bid_regex().captures(&html)?;
        let condition = condition_regex()
            .captures(&html)
            .map(|caps| stated_condition(&clean_text(&caps[1])))
            .unwrap_or_default();
        Some(Self {
            id: uuid_prefix_id(uuid)?,
            url: format!("{}/items/{uuid}", Site::ValleyBids.base_url()),
            product,
            condition,
            end_time: DateTime::parse_from_rfc3339(&close[1]).ok()?.timestamp(),
            end_time_display: clean_text(&close[2]),
            bid_amount: bid[1].replace(',', "").parse().ok()?,
            bid_count: bid[2].replace(',', "").parse().ok()?,
        })
    }

    fn current_bid(&self) -> f64 {
        if self.bid_count > 0 {
            self.bid_amount
        } else {
            0.0
        }
    }

    fn minimum_bid(&self) -> f64 {
        if self.bid_count > 0 {
            self.bid_amount + 1.0
        } else {
            self.bid_amount
        }
    }

    fn images(&self) -> Vec<String> {
        Some(self.product.image.clone())
            .filter(|image| !image.is_empty())
            .into_iter()
            .collect()
    }

    fn into_listing(self) -> Listing {
        Listing {
            id: self.id,
            auction_id: AUCTION_ID,
            lot_number: clean_text(&self.product.sku),
            title: clean_text(&self.product.name),
            description: clean_text(&self.product.description),
            quantity: 1,
            category_id: None,
            category_name: clean_text(&self.product.category),
            current_bid: self.current_bid(),
            minimum_bid: self.minimum_bid(),
            starting_bid: 0.0,
            buy_now: None,
            bid_count: self.bid_count,
            buyer_premium_pct: BUYER_PREMIUM_PCT,
            tax_rate_pct: PHOENIX_TAX_PCT,
            convenience_fee: 0.0,
            has_reserve: false,
            reserve_met: false,
            bidding_extended: false,
            start_time: None,
            end_time: Some(self.end_time),
            images: self.images(),
            thumb_url: self.images().pop(),
            display_end_time: self.end_time_display,
            auction_title: AUCTION_TITLE.to_string(),
            affiliate_name: Site::ValleyBids.name().to_string(),
            address: ADDRESS.to_string(),
            city: "Phoenix".to_string(),
            state: "AZ".to_string(),
            zip: "85043".to_string(),
            url: self.url,
            retail_price: None,
            condition: self.condition,
            all_in_cost: 0.0,
            next_bid_all_in: 0.0,
            retail_discount_pct: None,
            est_gross_spread: None,
        }
    }

    fn into_detail(self) -> ListingDetail {
        let listing = self.into_listing();
        ListingDetail {
            id: listing.id,
            auction_id: listing.auction_id,
            lot_number: listing.lot_number,
            title: listing.title,
            description: listing.description,
            auction_title: listing.auction_title,
            category_name: listing.category_name,
            current_bid: listing.current_bid,
            minimum_bid: listing.minimum_bid,
            starting_bid: listing.starting_bid,
            buy_now: None,
            bid_count: listing.bid_count,
            buyer_premium_pct: listing.buyer_premium_pct,
            tax_rate_pct: listing.tax_rate_pct,
            convenience_fee: listing.convenience_fee,
            quantity: listing.quantity,
            viewed: 0,
            high_bidder: String::new(),
            has_reserve: false,
            reserve_met: false,
            bidding_status: String::new(),
            end_time: listing.end_time,
            end_time_display: listing.display_end_time,
            address: listing.address,
            city: listing.city,
            state: listing.state,
            zip: listing.zip,
            shipping_from_zip: String::new(),
            payment_info: String::new(),
            removal_info: String::new(),
            disclaimers: String::new(),
            url: listing.url,
            images: listing.images,
            bid_history: Vec::new(),
            retail_price: None,
            condition: listing.condition,
            all_in_cost: 0.0,
            next_bid_all_in: 0.0,
            retail_discount_pct: None,
            est_gross_spread: None,
        }
    }
}

fn stated_condition(raw: &str) -> Condition {
    match raw.to_ascii_lowercase().as_str() {
        "new" => Condition::New,
        "like new" => Condition::LikeNew,
        "open box" => Condition::OpenBox,
        "used" => Condition::Used,
        _ => Condition::Unknown,
    }
}

fn capture_all(re: &Regex, text: &str) -> Vec<String> {
    re.captures_iter(text)
        .map(|caps| caps[1].to_string())
        .collect()
}

fn sitemap_path_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"<loc>\s*https?://[^/<]+(/[^<]+\.xml)\s*</loc>").expect("valid sitemap regex")
    })
}

fn item_uuid_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"/items/([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})")
            .expect("valid item uuid regex")
    })
}

fn product_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r#"(?s)<script type="application/ld\+json">(\{[^<]*"@type":"Product".*?)</script>"#,
        )
        .expect("valid product regex")
    })
}

fn condition_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"</h1><p>([^<]*)</p>").expect("valid condition regex"))
}

fn close_time_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?i)<time datetime="([^"]+)">([^<]*)</time>"#)
            .expect("valid close time regex")
    })
}

fn bid_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"bid\s*<strong>\$([0-9,]+(?:\.[0-9]+)?)</strong>\s*·\s*([0-9,]+)\s*bids?")
            .expect("valid bid regex")
    })
}

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuctionStatus {
    Open,
    Upcoming,
    Closed,
    Unknown(String),
}

impl AuctionStatus {
    pub fn from_raw(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "open" | "live" | "active" => Self::Open,
            "upcoming" | "scheduled" => Self::Upcoming,
            "closed" | "completed" | "past" => Self::Closed,
            other => Self::Unknown(other.to_string()),
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Open => "open",
            Self::Upcoming => "upcoming",
            Self::Closed => "closed",
            Self::Unknown(s) => s.as_str(),
        }
    }
}

impl fmt::Display for AuctionStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Auction {
    pub id: u64,
    pub title: String,
    pub status: AuctionStatus,
    pub item_count: u32,
    pub starts_at: Option<i64>,
    pub ends_at: Option<i64>,
    pub last_item_closes_at: Option<i64>,
    pub address: String,
    pub city: String,
    pub state: String,
    pub zip: String,
    pub affiliate_id: Option<u64>,
    pub affiliate_name: String,
    pub url: String,
    pub slug: String,
    pub thumb_url: Option<String>,
    pub completed: bool,
}

impl Auction {
    pub fn effective_end_ts(&self) -> Option<i64> {
        self.last_item_closes_at
            .filter(|&t| t > 0)
            .or_else(|| self.ends_at.filter(|&t| t > 0))
    }

    pub fn first_close_ts(&self) -> Option<i64> {
        [self.ends_at, self.last_item_closes_at]
            .into_iter()
            .flatten()
            .filter(|&t| t > 0)
            .min()
    }

    pub fn seconds_remaining(&self, now_ts: i64) -> Option<i64> {
        self.effective_end_ts().map(|end| end - now_ts)
    }

    pub fn location_label(&self) -> String {
        match (self.city.is_empty(), self.state.is_empty()) {
            (false, false) => format!("{}, {}", self.city, self.state),
            (false, true) => self.city.clone(),
            (true, false) => self.state.clone(),
            (true, true) => self.affiliate_name.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Condition {
    Sealed,
    New,
    LikeNew,
    OpenBox,
    PowersOn,
    Used,
    Damaged,
    PartsOrMissing,
    #[default]
    Unknown,
}

impl Condition {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sealed => "sealed",
            Self::New => "new",
            Self::LikeNew => "like_new",
            Self::OpenBox => "open_box",
            Self::PowersOn => "powers_on",
            Self::Used => "used",
            Self::Damaged => "damaged",
            Self::PartsOrMissing => "parts_missing",
            Self::Unknown => "unknown",
        }
    }
}

impl fmt::Display for Condition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Listing {
    pub id: u64,
    pub auction_id: u64,
    pub lot_number: String,
    pub title: String,
    pub description: String,
    pub quantity: u32,
    pub category_id: Option<u64>,
    pub category_name: String,

    pub current_bid: f64,
    pub minimum_bid: f64,
    pub starting_bid: f64,
    pub buy_now: Option<f64>,
    pub bid_count: u32,
    pub buyer_premium_pct: f64,
    pub tax_rate_pct: f64,
    pub convenience_fee: f64,
    pub has_reserve: bool,
    pub reserve_met: bool,
    pub bidding_extended: bool,

    pub start_time: Option<i64>,
    pub end_time: Option<i64>,
    pub display_end_time: String,

    pub auction_title: String,
    pub affiliate_name: String,
    pub address: String,
    pub city: String,
    pub state: String,
    pub zip: String,

    pub url: String,
    pub thumb_url: Option<String>,
    pub images: Vec<String>,

    pub retail_price: Option<f64>,
    pub condition: Condition,
    pub all_in_cost: f64,
    pub next_bid_all_in: f64,
    pub retail_discount_pct: Option<f64>,
    pub est_gross_spread: Option<f64>,
}

impl Listing {
    pub fn effective_bid(&self) -> f64 {
        if self.current_bid > 0.0 {
            self.current_bid
        } else {
            self.minimum_bid.max(self.starting_bid)
        }
    }

    pub fn seconds_remaining(&self, now_ts: i64) -> Option<i64> {
        self.end_time.filter(|&t| t > 0).map(|end| end - now_ts)
    }

    pub fn end_datetime(&self) -> Option<DateTime<Utc>> {
        self.end_time
            .filter(|&t| t > 0)
            .and_then(|t| DateTime::from_timestamp(t, 0))
    }

    pub fn location_label(&self) -> String {
        if !self.affiliate_name.is_empty() {
            self.affiliate_name.clone()
        } else if !self.city.is_empty() && !self.state.is_empty() {
            format!("{}, {}", self.city, self.state)
        } else if !self.city.is_empty() {
            self.city.clone()
        } else {
            self.state.clone()
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListingDetail {
    pub id: u64,
    pub auction_id: u64,
    pub lot_number: String,
    pub title: String,
    pub description: String,
    pub auction_title: String,
    pub category_name: String,
    pub current_bid: f64,
    pub minimum_bid: f64,
    pub starting_bid: f64,
    pub buy_now: Option<f64>,
    pub bid_count: u32,
    pub buyer_premium_pct: f64,
    pub tax_rate_pct: f64,
    pub convenience_fee: f64,
    pub quantity: u32,
    pub viewed: u32,
    pub high_bidder: String,
    pub has_reserve: bool,
    pub reserve_met: bool,
    pub bidding_status: String,
    pub end_time: Option<i64>,
    pub end_time_display: String,
    pub address: String,
    pub city: String,
    pub state: String,
    pub zip: String,
    pub shipping_from_zip: String,
    pub payment_info: String,
    pub removal_info: String,
    pub disclaimers: String,
    pub url: String,
    pub images: Vec<String>,
    pub bid_history: Vec<BidHistoryEntry>,

    pub retail_price: Option<f64>,
    pub condition: Condition,
    pub all_in_cost: f64,
    pub next_bid_all_in: f64,
    pub retail_discount_pct: Option<f64>,
    pub est_gross_spread: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BidHistoryEntry {
    pub bidder: String,
    pub amount: f64,
    pub time: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Category {
    pub id: u64,
    pub name: String,
    pub parent_id: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Affiliate {
    pub company_name: String,
    pub slug: String,
    pub city: String,
    pub state: String,
    pub zip: String,
    pub address: String,
    pub phone: String,
    pub email: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ShowClosed {
    #[default]
    Open,
    Closed,
}

impl ShowClosed {
    pub fn as_api_param(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Closed => "closed",
        }
    }
}

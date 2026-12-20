use crate::error::{AuctionError, Result};
use crate::model::{Auction, AuctionStatus, Condition, Listing};
use regex::{Regex, RegexBuilder};
use std::cmp::Ordering;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AuctionSort {
    #[default]
    EndingSoon,
    EndedRecently,
    ItemsDesc,
    TitleAsc,
    IdDesc,
}

#[derive(Debug, Clone, Default)]
pub struct AuctionFilter {
    pub status: Option<AuctionStatus>,
    pub affiliate: Option<String>,
    pub state: Option<String>,
    pub city: Option<String>,
    pub keyword: Option<String>,
    pub min_items: Option<u32>,
    pub ending_within: Option<Duration>,
    pub lots_may_end_within: Option<Duration>,
    pub include_empty: bool,
}

impl AuctionFilter {
    pub fn apply(&self, auctions: Vec<Auction>, now_ts: i64, sort: AuctionSort) -> Vec<Auction> {
        let aff_lc = self.affiliate.as_deref().map(str::to_ascii_lowercase);
        let state_uc = self.state.as_deref().map(|s| s.trim().to_ascii_uppercase());
        let city_lc = self.city.as_deref().map(str::to_ascii_lowercase);
        let kw_lc = self.keyword.as_deref().map(str::to_ascii_lowercase);
        let max_rem_secs = self.ending_within.map(|d| d.as_secs() as i64);
        let first_close_limit = self
            .lots_may_end_within
            .map(|d| now_ts.saturating_add(d.as_secs() as i64));

        let mut filtered: Vec<Auction> = auctions
            .into_iter()
            .filter(|a| {
                if !self.include_empty && a.item_count == 0 {
                    return false;
                }
                if let Some(min) = self.min_items
                    && a.item_count < min
                {
                    return false;
                }
                if let Some(ref st) = self.status
                    && &a.status != st
                {
                    return false;
                }
                if let Some(ref aff) = aff_lc {
                    let hay_aff = a.affiliate_name.to_ascii_lowercase();
                    let hay_city = a.city.to_ascii_lowercase();
                    if !hay_aff.contains(aff) && !hay_city.contains(aff) {
                        return false;
                    }
                }
                if let Some(ref state) = state_uc
                    && a.state != *state
                {
                    return false;
                }
                if let Some(ref city) = city_lc
                    && !a.city.to_ascii_lowercase().contains(city)
                {
                    return false;
                }
                if let Some(ref kw) = kw_lc {
                    let in_title = a.title.to_ascii_lowercase().contains(kw);
                    let in_aff = a.affiliate_name.to_ascii_lowercase().contains(kw);
                    let in_city = a.city.to_ascii_lowercase().contains(kw);
                    if !in_title && !in_aff && !in_city {
                        return false;
                    }
                }
                if let Some(limit_secs) = max_rem_secs {
                    match a.seconds_remaining(now_ts) {
                        Some(rem) if rem >= 0 && rem <= limit_secs => {}
                        _ => return false,
                    }
                }
                if let Some(limit) = first_close_limit
                    && a.first_close_ts().is_some_and(|close| close > limit)
                {
                    return false;
                }
                true
            })
            .collect();

        sort_auctions(&mut filtered, sort);
        filtered
    }
}

pub fn sort_auctions(auctions: &mut [Auction], sort: AuctionSort) {
    match sort {
        AuctionSort::EndingSoon => auctions.sort_by(|a, b| {
            let ea = a.effective_end_ts().unwrap_or(i64::MAX);
            let eb = b.effective_end_ts().unwrap_or(i64::MAX);
            ea.cmp(&eb).then_with(|| b.item_count.cmp(&a.item_count))
        }),
        AuctionSort::EndedRecently => {
            auctions.sort_by(|a, b| match (a.effective_end_ts(), b.effective_end_ts()) {
                (Some(ea), Some(eb)) => eb.cmp(&ea).then_with(|| b.id.cmp(&a.id)),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => b.id.cmp(&a.id),
            })
        }
        AuctionSort::ItemsDesc => auctions.sort_by(|a, b| {
            b.item_count
                .cmp(&a.item_count)
                .then_with(|| a.id.cmp(&b.id))
        }),
        AuctionSort::TitleAsc => auctions.sort_by(|a, b| cmp_ascii_ci(&a.title, &b.title)),
        AuctionSort::IdDesc => auctions.sort_by_key(|a| std::cmp::Reverse(a.id)),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ListingSort {
    #[default]
    EndingSoon,
    BidAsc,
    BidDesc,
    AllInAsc,
    AllInDesc,
    BidsAsc,
    BidsDesc,
    DiscountDesc,
    SpreadDesc,
    RetailDesc,
    LotAsc,
    TitleAsc,
}

#[derive(Debug, Clone, Default)]
pub struct ListingFilter {
    pub query: Option<String>,
    pub regex: bool,
    pub exclude: Vec<String>,
    pub category: Option<String>,
    pub affiliate: Option<String>,
    pub state: Option<String>,
    pub city: Option<String>,
    pub min_bid: Option<f64>,
    pub max_bid: Option<f64>,
    pub max_all_in: Option<f64>,
    pub min_retail: Option<f64>,
    pub min_discount_pct: Option<f64>,
    pub min_spread: Option<f64>,
    pub min_bids: Option<u32>,
    pub max_bids: Option<u32>,
    pub no_bids: bool,
    pub has_retail: bool,
    pub no_reserve: bool,
    pub exclude_damaged: bool,
    pub condition: Option<Condition>,
    pub ending_within: Option<Duration>,
    pub only_open_time: bool,
}

impl ListingFilter {
    pub fn compile(&self) -> Result<CompiledListingFilter> {
        let include_re = match (&self.query, self.regex) {
            (Some(q), true) => Some(compile_ci_regex(q)?),
            _ => None,
        };

        let include_terms: Vec<String> = match (&self.query, self.regex) {
            (Some(q), false) => q
                .split_whitespace()
                .filter(|s| !s.is_empty())
                .map(str::to_ascii_lowercase)
                .collect(),
            _ => Vec::new(),
        };

        let exclude_terms: Vec<String> = self
            .exclude
            .iter()
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.trim().to_ascii_lowercase())
            .collect();

        Ok(CompiledListingFilter {
            include_re,
            include_terms,
            exclude_terms,
            category_lc: self.category.as_deref().map(str::to_ascii_lowercase),
            affiliate_lc: self.affiliate.as_deref().map(str::to_ascii_lowercase),
            state_uc: self.state.as_deref().map(|s| s.trim().to_ascii_uppercase()),
            city_lc: self.city.as_deref().map(str::to_ascii_lowercase),
            min_bid: self.min_bid,
            max_bid: self.max_bid,
            max_all_in: self.max_all_in,
            min_retail: self.min_retail,
            min_discount_pct: self.min_discount_pct,
            min_spread: self.min_spread,
            min_bids: self.min_bids,
            max_bids: self.max_bids,
            no_bids: self.no_bids,
            has_retail: self.has_retail,
            no_reserve: self.no_reserve,
            exclude_damaged: self.exclude_damaged,
            condition: self.condition,
            ending_within_secs: self.ending_within.map(|d| d.as_secs() as i64),
            only_open_time: self.only_open_time,
        })
    }
}

pub struct CompiledListingFilter {
    include_re: Option<Regex>,
    include_terms: Vec<String>,
    exclude_terms: Vec<String>,
    category_lc: Option<String>,
    affiliate_lc: Option<String>,
    state_uc: Option<String>,
    city_lc: Option<String>,
    min_bid: Option<f64>,
    max_bid: Option<f64>,
    max_all_in: Option<f64>,
    min_retail: Option<f64>,
    min_discount_pct: Option<f64>,
    min_spread: Option<f64>,
    min_bids: Option<u32>,
    max_bids: Option<u32>,
    no_bids: bool,
    has_retail: bool,
    no_reserve: bool,
    exclude_damaged: bool,
    condition: Option<Condition>,
    ending_within_secs: Option<i64>,
    only_open_time: bool,
}

impl CompiledListingFilter {
    pub fn matches(&self, item: &Listing, now_ts: i64) -> bool {
        if self.no_bids && item.bid_count > 0 {
            return false;
        }
        if self.has_retail && item.retail_price.is_none() {
            return false;
        }
        if self.no_reserve && item.has_reserve && !item.reserve_met {
            return false;
        }
        if self.exclude_damaged
            && matches!(
                item.condition,
                Condition::Damaged | Condition::PartsOrMissing
            )
        {
            return false;
        }
        if let Some(cond) = self.condition
            && item.condition != cond
        {
            return false;
        }

        let bid = item.effective_bid();
        if let Some(min) = self.min_bid
            && bid < min
        {
            return false;
        }
        if let Some(max) = self.max_bid
            && bid > max
        {
            return false;
        }
        if let Some(max_ai) = self.max_all_in
            && item.all_in_cost > max_ai
        {
            return false;
        }
        if let Some(min_r) = self.min_retail
            && item.retail_price.unwrap_or(0.0) < min_r
        {
            return false;
        }
        if let Some(min_d) = self.min_discount_pct
            && item.retail_discount_pct.unwrap_or(f64::NEG_INFINITY) < min_d
        {
            return false;
        }
        if let Some(min_s) = self.min_spread
            && item.est_gross_spread.unwrap_or(f64::NEG_INFINITY) < min_s
        {
            return false;
        }
        if let Some(min_b) = self.min_bids
            && item.bid_count < min_b
        {
            return false;
        }
        if let Some(max_b) = self.max_bids
            && item.bid_count > max_b
        {
            return false;
        }

        if let Some(limit_secs) = self.ending_within_secs {
            match item.seconds_remaining(now_ts) {
                Some(rem) if rem >= 0 && rem <= limit_secs => {}
                _ => return false,
            }
        } else if self.only_open_time
            && let Some(rem) = item.seconds_remaining(now_ts)
            && rem < 0
        {
            return false;
        }

        if let Some(ref st) = self.state_uc
            && item.state != *st
        {
            return false;
        }
        if let Some(ref cat) = self.category_lc
            && !item.category_name.to_ascii_lowercase().contains(cat)
        {
            return false;
        }
        if let Some(ref aff) = self.affiliate_lc {
            let matches_aff = item.affiliate_name.to_ascii_lowercase().contains(aff)
                || item.city.to_ascii_lowercase().contains(aff)
                || item.auction_title.to_ascii_lowercase().contains(aff);
            if !matches_aff {
                return false;
            }
        }
        if let Some(ref city) = self.city_lc
            && !item.city.to_ascii_lowercase().contains(city)
        {
            return false;
        }

        if let Some(ref re) = self.include_re
            && !re.is_match(&item.title)
            && !re.is_match(&item.description)
            && !re.is_match(&item.lot_number)
        {
            return false;
        }

        if !self.include_terms.is_empty() || !self.exclude_terms.is_empty() {
            let mut hay = String::with_capacity(
                item.title.len() + item.description.len() + item.lot_number.len() + 2,
            );
            hay.push_str(&item.title);
            hay.push(' ');
            hay.push_str(&item.description);
            hay.push(' ');
            hay.push_str(&item.lot_number);
            hay.make_ascii_lowercase();

            for term in &self.include_terms {
                if !hay.contains(term) {
                    return false;
                }
            }
            for ex in &self.exclude_terms {
                if hay.contains(ex) {
                    return false;
                }
            }
        }

        true
    }

    pub fn apply(
        &self,
        listings: Vec<Listing>,
        now_ts: i64,
        sort: ListingSort,
        limit: Option<usize>,
    ) -> Vec<Listing> {
        let mut out: Vec<Listing> = listings
            .into_iter()
            .filter(|it| self.matches(it, now_ts))
            .collect();
        sort_listings(&mut out, sort);
        if let Some(n) = limit {
            out.truncate(n);
        }
        out
    }
}

pub fn sort_listings(listings: &mut [Listing], sort: ListingSort) {
    match sort {
        ListingSort::EndingSoon => listings.sort_by(|a, b| {
            let ea = a.end_time.unwrap_or(i64::MAX);
            let eb = b.end_time.unwrap_or(i64::MAX);
            ea.cmp(&eb).then_with(|| a.lot_number.cmp(&b.lot_number))
        }),
        ListingSort::BidAsc => {
            listings.sort_by(|a, b| cmp_f64(a.effective_bid(), b.effective_bid()))
        }
        ListingSort::BidDesc => {
            listings.sort_by(|a, b| cmp_f64(b.effective_bid(), a.effective_bid()))
        }
        ListingSort::AllInAsc => listings.sort_by(|a, b| cmp_f64(a.all_in_cost, b.all_in_cost)),
        ListingSort::AllInDesc => listings.sort_by(|a, b| cmp_f64(b.all_in_cost, a.all_in_cost)),
        ListingSort::BidsAsc => listings.sort_by_key(|a| a.bid_count),
        ListingSort::BidsDesc => listings.sort_by_key(|a| std::cmp::Reverse(a.bid_count)),
        ListingSort::DiscountDesc => listings.sort_by(|a, b| {
            cmp_opt_f64_desc(a.retail_discount_pct, b.retail_discount_pct)
                .then_with(|| cmp_opt_f64_desc(a.est_gross_spread, b.est_gross_spread))
        }),
        ListingSort::SpreadDesc => listings.sort_by(|a, b| {
            cmp_opt_f64_desc(a.est_gross_spread, b.est_gross_spread)
                .then_with(|| cmp_opt_f64_desc(a.retail_discount_pct, b.retail_discount_pct))
        }),
        ListingSort::RetailDesc => {
            listings.sort_by(|a, b| cmp_opt_f64_desc(a.retail_price, b.retail_price))
        }
        ListingSort::LotAsc => listings.sort_by(|a, b| {
            a.auction_id
                .cmp(&b.auction_id)
                .then_with(|| cmp_natural(&a.lot_number, &b.lot_number))
        }),
        ListingSort::TitleAsc => listings.sort_by(|a, b| cmp_ascii_ci(&a.title, &b.title)),
    }
}

fn compile_ci_regex(pattern: &str) -> Result<Regex> {
    RegexBuilder::new(pattern)
        .case_insensitive(true)
        .build()
        .map_err(|source| AuctionError::InvalidRegex {
            pattern: pattern.to_string(),
            source,
        })
}

#[inline]
fn cmp_f64(a: f64, b: f64) -> Ordering {
    a.total_cmp(&b)
}

fn cmp_ascii_ci(a: &str, b: &str) -> Ordering {
    let mut ai = a.bytes();
    let mut bi = b.bytes();
    loop {
        match (ai.next(), bi.next()) {
            (Some(x), Some(y)) => {
                let ord = x.to_ascii_lowercase().cmp(&y.to_ascii_lowercase());
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
        }
    }
}

fn cmp_natural(a: &str, b: &str) -> Ordering {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let mut ai = 0usize;
    let mut bi = 0usize;
    while ai < ab.len() && bi < bb.len() {
        if ab[ai].is_ascii_digit() && bb[bi].is_ascii_digit() {
            let a_start = ai;
            while ai < ab.len() && ab[ai].is_ascii_digit() {
                ai += 1;
            }
            let b_start = bi;
            while bi < bb.len() && bb[bi].is_ascii_digit() {
                bi += 1;
            }
            let a_num = &ab[a_start..ai];
            let b_num = &bb[b_start..bi];
            let a_trim = trim_leading_zeros(a_num);
            let b_trim = trim_leading_zeros(b_num);
            let ord = a_trim
                .len()
                .cmp(&b_trim.len())
                .then_with(|| a_trim.cmp(b_trim));
            if ord != Ordering::Equal {
                return ord;
            }
            let ord = a_num.len().cmp(&b_num.len());
            if ord != Ordering::Equal {
                return ord;
            }
        } else {
            let ord = ab[ai].cmp(&bb[bi]);
            if ord != Ordering::Equal {
                return ord;
            }
            ai += 1;
            bi += 1;
        }
    }
    (ab.len() - ai).cmp(&(bb.len() - bi))
}

fn trim_leading_zeros(bytes: &[u8]) -> &[u8] {
    let mut i = 0;
    while i + 1 < bytes.len() && bytes[i] == b'0' {
        i += 1;
    }
    &bytes[i..]
}

#[inline]
fn cmp_opt_f64_desc(a: Option<f64>, b: Option<f64>) -> Ordering {
    match (a, b) {
        (Some(x), Some(y)) => cmp_f64(y, x),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

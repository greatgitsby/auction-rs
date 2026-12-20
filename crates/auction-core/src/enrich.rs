use crate::model::{Condition, Listing, ListingDetail};
use regex::Regex;
use std::sync::OnceLock;

pub trait Enricher: Send + Sync {
    fn name(&self) -> &'static str;

    fn is_dynamic(&self) -> bool {
        false
    }

    fn enrich(&self, listing: &mut Listing);
}

pub struct EnrichmentPipeline {
    stages: Vec<Box<dyn Enricher>>,
}

impl EnrichmentPipeline {
    pub fn new() -> Self {
        Self { stages: Vec::new() }
    }

    pub fn with_reseller_defaults(tax_rate_override: Option<f64>) -> Self {
        Self::new()
            .push(RetailPriceEnricher)
            .push(ConditionEnricher)
            .push(CostMetricsEnricher::new(tax_rate_override))
    }

    pub fn push<E: Enricher + 'static>(mut self, enricher: E) -> Self {
        self.stages.push(Box::new(enricher));
        self
    }

    pub fn enrich_one(&self, listing: &mut Listing) {
        for stage in &self.stages {
            stage.enrich(listing);
        }
    }

    pub fn enrich_all(&self, listings: &mut [Listing]) {
        for listing in listings {
            self.enrich_one(listing);
        }
    }

    pub fn enrich_static_all(&self, listings: &mut [Listing]) {
        for stage in &self.stages {
            if !stage.is_dynamic() {
                for listing in listings.iter_mut() {
                    stage.enrich(listing);
                }
            }
        }
    }

    pub fn enrich_dynamic_all(&self, listings: &mut [Listing]) {
        for stage in &self.stages {
            if stage.is_dynamic() {
                for listing in listings.iter_mut() {
                    stage.enrich(listing);
                }
            }
        }
    }

    pub fn enrich_detail(&self, detail: &mut ListingDetail, override_tax_pct: Option<f64>) {
        detail.retail_price = detail
            .retail_price
            .or_else(|| extract_retail_price(&detail.title))
            .or_else(|| extract_retail_price(&detail.description));
        if detail.condition == Condition::Unknown {
            detail.condition = infer_condition(&detail.title, &detail.description);
        }

        let tax_pct = match override_tax_pct {
            Some(rate) => {
                let clamped = rate.max(0.0);
                detail.tax_rate_pct = clamped;
                clamped
            }
            None => detail.tax_rate_pct,
        };
        let eff_bid = if detail.current_bid > 0.0 {
            detail.current_bid
        } else {
            detail.minimum_bid.max(detail.starting_bid)
        };
        let next_bid = if detail.minimum_bid > 0.0 {
            detail.minimum_bid
        } else {
            eff_bid
        };

        detail.all_in_cost = compute_all_in(
            eff_bid,
            detail.buyer_premium_pct,
            tax_pct,
            detail.convenience_fee,
        );
        detail.next_bid_all_in = compute_all_in(
            next_bid,
            detail.buyer_premium_pct,
            tax_pct,
            detail.convenience_fee,
        );

        if let Some(retail) = detail.retail_price.filter(|&r| r > 0.0) {
            detail.est_gross_spread = Some(round2(retail - detail.all_in_cost));
            detail.retail_discount_pct =
                Some(round2(((retail - detail.all_in_cost) / retail) * 100.0));
        } else {
            detail.est_gross_spread = None;
            detail.retail_discount_pct = None;
        }
    }
}

impl Default for EnrichmentPipeline {
    fn default() -> Self {
        Self::with_reseller_defaults(None)
    }
}

#[derive(Debug, Default)]
pub struct RetailPriceEnricher;

impl Enricher for RetailPriceEnricher {
    fn name(&self) -> &'static str {
        "retail_price"
    }

    fn enrich(&self, listing: &mut Listing) {
        if listing.retail_price.is_none() {
            listing.retail_price = extract_retail_price(&listing.title)
                .or_else(|| extract_retail_price(&listing.description));
        }
    }
}

#[derive(Debug, Default)]
pub struct ConditionEnricher;

impl Enricher for ConditionEnricher {
    fn name(&self) -> &'static str {
        "condition"
    }

    fn enrich(&self, listing: &mut Listing) {
        if listing.condition == Condition::Unknown {
            listing.condition = infer_condition(&listing.title, &listing.description);
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct CostMetricsEnricher {
    pub tax_rate_override: Option<f64>,
}

impl CostMetricsEnricher {
    pub fn new(tax_rate_override: Option<f64>) -> Self {
        Self {
            tax_rate_override: tax_rate_override.map(|rate| rate.max(0.0)),
        }
    }
}

impl Enricher for CostMetricsEnricher {
    fn name(&self) -> &'static str {
        "cost_metrics"
    }

    fn is_dynamic(&self) -> bool {
        true
    }

    fn enrich(&self, listing: &mut Listing) {
        let tax_rate_pct = self.tax_rate_override.unwrap_or(listing.tax_rate_pct);
        let eff_bid = listing.effective_bid();
        let next_bid = if listing.minimum_bid > 0.0 {
            listing.minimum_bid
        } else {
            eff_bid
        };

        listing.all_in_cost = compute_all_in(
            eff_bid,
            listing.buyer_premium_pct,
            tax_rate_pct,
            listing.convenience_fee,
        );
        listing.next_bid_all_in = compute_all_in(
            next_bid,
            listing.buyer_premium_pct,
            tax_rate_pct,
            listing.convenience_fee,
        );

        if let Some(retail) = listing.retail_price.filter(|&r| r > 0.0) {
            listing.est_gross_spread = Some(round2(retail - listing.all_in_cost));
            listing.retail_discount_pct =
                Some(round2(((retail - listing.all_in_cost) / retail) * 100.0));
        } else {
            listing.est_gross_spread = None;
            listing.retail_discount_pct = None;
        }
    }
}

pub fn compute_all_in(
    bid: f64,
    buyer_premium_pct: f64,
    tax_rate_pct: f64,
    convenience_fee: f64,
) -> f64 {
    let with_bp = bid * (1.0 + buyer_premium_pct.max(0.0) / 100.0);
    let with_tax = with_bp * (1.0 + tax_rate_pct.max(0.0) / 100.0);
    round2(with_tax + convenience_fee.max(0.0))
}

#[inline]
fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn retail_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:\b(?:est\.?\s*)?(?:retail(?:s)?(?:\s+(?:for|price|value))?|msrp|list\s+price|orig(?:inal)?\s+price)\s*[:=\-]?\s*\$\s*([0-9]{1,3}(?:,[0-9]{3})*(?:\.[0-9]{1,2})?|[0-9]+(?:\.[0-9]{1,2})?)|\$\s*([0-9]{1,3}(?:,[0-9]{3})*(?:\.[0-9]{1,2})?|[0-9]+(?:\.[0-9]{1,2})?)\s*(?:retail|msrp)\b)",
        )
        .expect("valid retail regex")
    })
}

pub fn extract_retail_price(text: &str) -> Option<f64> {
    if !text.contains('$') {
        return None;
    }
    let caps = retail_regex().captures(text)?;
    let raw = caps.get(1).or_else(|| caps.get(2))?.as_str();
    let parsed = raw.replace(',', "").parse::<f64>().ok()?;
    (parsed > 0.0 && parsed.is_finite()).then_some(parsed)
}

pub fn infer_condition(title: &str, description: &str) -> Condition {
    let combined = if description.is_empty() {
        title.to_ascii_lowercase()
    } else {
        let mut s = String::with_capacity(title.len() + 1 + description.len());
        s.push_str(title);
        s.push(' ');
        s.push_str(description);
        s.make_ascii_lowercase();
        s
    };

    const NEGATED_DAMAGE_PHRASES: [&str; 3] = ["no damage", "not damaged", "undamaged"];
    const BOX_DAMAGE_PHRASES: [&str; 4] = [
        "box damaged",
        "damaged box",
        "box damage",
        "damaged packaging",
    ];
    const ITEM_DAMAGE_TERMS: [&str; 10] = [
        "broken",
        "cracked",
        "shattered",
        "for parts",
        "parts only",
        "does not work",
        "doesn't work",
        "not working",
        "as-is broken",
        "salvage",
    ];

    let damage_text = strip_phrases(&combined, &NEGATED_DAMAGE_PHRASES);
    let without_box_damage = strip_phrases(&damage_text, &BOX_DAMAGE_PHRASES);
    if contains_any(&without_box_damage, &ITEM_DAMAGE_TERMS)
        || has_standalone_word(&without_box_damage, "damaged")
    {
        return Condition::Damaged;
    }

    if contains_any(
        &without_box_damage,
        &[
            "missing parts",
            "missing pieces",
            "incomplete",
            "needs repair",
            "untested",
        ],
    ) {
        return Condition::PartsOrMissing;
    }

    if contains_any(
        &without_box_damage,
        &[
            "factory sealed",
            "sealed in box",
            "(sealed)",
            "brand new sealed",
        ],
    ) {
        return Condition::Sealed;
    }

    if contains_any(&without_box_damage, &["open box", "opened box"])
        || contains_any(&damage_text, &BOX_DAMAGE_PHRASES)
    {
        return Condition::OpenBox;
    }

    if contains_any(
        &without_box_damage,
        &["powers on", "tested working", "turns on"],
    ) {
        return Condition::PowersOn;
    }

    const NEW_EXCLUSIONS: [&str; 9] = [
        "new york",
        "new balance",
        "new england",
        "new mexico",
        "new jersey",
        "new orleans",
        "new zealand",
        "new testament",
        "new year",
    ];
    let new_text = strip_phrases(&without_box_damage, &NEW_EXCLUSIONS);

    if contains_any(
        &without_box_damage,
        &[
            "brand new",
            "new in box",
            "new with tags",
            "(new)",
            " nib",
            " bnib",
            " nwt",
        ],
    ) || has_standalone_word(&new_text, "new")
    {
        return Condition::New;
    }

    const USED_EXCLUSIONS: [&str; 11] = [
        "never used",
        "not used",
        "unused",
        "can be used",
        "be used",
        "used for",
        "used to",
        "used in",
        "used as",
        "used with",
        "widely used",
    ];
    let used_text = strip_phrases(&without_box_damage, &USED_EXCLUSIONS);

    if contains_any(
        &without_box_damage,
        &["pre-owned", "preowned", "gently used", "(used)"],
    ) || has_standalone_word(&used_text, "used")
    {
        return Condition::Used;
    }

    Condition::Unknown
}

fn strip_phrases(input: &str, phrases: &[&str]) -> String {
    let mut out = input.to_string();
    for phrase in phrases {
        if out.contains(phrase) {
            out = out.replace(phrase, " ");
        }
    }
    out
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| haystack.contains(n))
}

fn has_standalone_word(haystack: &str, word: &str) -> bool {
    let bytes = haystack.as_bytes();
    let wlen = word.len();
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(word) {
        let abs = start + pos;
        let left_ok = abs == 0 || !bytes[abs - 1].is_ascii_alphanumeric();
        let right_idx = abs + wlen;
        let right_ok = right_idx >= bytes.len() || !bytes[right_idx].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        start = abs + wlen;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_retail_prices() {
        assert_eq!(
            extract_retail_price("Lutec - 13\" Outdoor Wall Light, Pack Of 2 (Retail $129)"),
            Some(129.0)
        );
        assert_eq!(
            extract_retail_price("DeWalt Hammer Drill MSRP: $1,249.99"),
            Some(1249.99)
        );
        assert_eq!(
            extract_retail_price("Retails for $89.50 - Open Box"),
            Some(89.50)
        );
        assert_eq!(extract_retail_price("$350 Retail Value"), Some(350.0));
        assert_eq!(extract_retail_price("Mystery Box"), None);
    }

    #[test]
    fn infers_conditions_with_risk_priority() {
        assert_eq!(
            infer_condition("NEW Blender (Cracked Pitcher)", ""),
            Condition::Damaged
        );
        assert_eq!(
            infer_condition("Jndro Heater (Retail $89) (Powers On)", ""),
            Condition::PowersOn
        );
        assert_eq!(
            infer_condition("Stainless Steel Cups NEW", ""),
            Condition::New
        );
        assert_eq!(
            infer_condition("Apple Watch Factory Sealed", ""),
            Condition::Sealed
        );
    }

    #[test]
    fn computes_all_in_cost() {
        assert_eq!(compute_all_in(100.0, 15.0, 8.0, 0.0), 124.20);

        assert_eq!(compute_all_in(10.50, 15.0, 0.0, 0.0), 12.08);
    }
}
